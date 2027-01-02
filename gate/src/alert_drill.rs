//! `gate alert-drill`: drives each selected Grafana alert rule to firing on a throwaway
//! VictoriaMetrics and Grafana, and requires its notification at the route's address
//! (README.md "Alert drills"). `spira/grafana-load.sh` starts it and picks the client.

use crate::test_review::git::Git;
use serde_yaml::{Mapping, Value};
use spira_config::bounded::{bounded_for, BoundedChild};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::Permissions;
use std::io::{BufRead, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const DRILLS: &str = "spira/metrics/alert-drills";
use alert_routes::Bounds;
const ROUTES: &str = alert_routes::ROUTES;
const ALERTING: &str = "spira/metrics/grafana/provisioning/alerting";
/// A change to one of these can move how any rule is drilled.
const EVERY_RULE: [&str; 5] = [
    "spira/grafana-load.sh",
    "gate/src/alert_drill.rs",
    "gate/src/stand_in.rs",
    "gate/build.rs",
    "gate/src/run_guard.rs",
];
const EVALUATION_SECS: u64 = 1;
/// How often a drill asks whether its Grafana is still there.
const ALIVE: Duration = Duration::from_secs(5);
const RECEIVER_PORT: u16 = 9999;
const AT_ONCE: usize = 6;
/// What the stand-in writes, ahead of anything else, when it could not take a post whole.
const FAULT: &str = "stand-in:";
const PROBES: u32 = 30;
/// A loaded host can be slow to tear a container down, and a leaked one is worse.
const REMOVE_SECS: u64 = 90;
/// Reading the log of a stack that ran its whole cutoff, on a host busy with other work.
const LOG_SECS: u64 = 120;
const REMOVE_ATTEMPTS: u32 = 3;
const LIST_SECS: u64 = 30;
/// Past its stack's cutoff each container ends and removes itself, for a kill that runs no cleanup.
/// The store holds Grafana's network namespace, so it is the one that lasts longer.
const GRAFANA_OUTLIVES_SECS: u64 = 150;
const STORE_OUTLIVES_SECS: u64 = 300;
const SELF_ENDING: [&str; 3] = ["--rm", "--entrypoint", "timeout"];
const REWRITE: Duration = Duration::from_secs(30);
const STORE: &str = "http://127.0.0.1:8428/api/v1/import/prometheus";
/// `src/stand_in.rs`, statically linked.
pub const RECEIVER: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/stand-in"));
/// The same program for the machine `gate` runs on, which on a Mac is not the container's.
#[cfg(target_os = "macos")]
pub const RECEIVER_HERE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/stand-in-here"));
#[cfg(not(target_os = "macos"))]
pub const RECEIVER_HERE: &[u8] = RECEIVER;

static INTERRUPTED: AtomicBool = AtomicBool::new(false);

extern "C" fn interrupt(_: libc::c_int) {
    INTERRUPTED.store(true, Ordering::SeqCst);
}

#[derive(Debug, PartialEq, Eq)]
pub struct Rule {
    pub uid: String,
    pub file: String,
    /// The env var of the address of the contact point the rule reaches.
    pub route: String,
    /// The words of the rule's queries, the metrics it reads among them; `None` when a query
    /// can read a series without naming its metric.
    pub reads: Option<BTreeSet<String>>,
}

/// A Grafana duration: `30s`, `5m`, `1h30m`.
fn duration(text: &str) -> Option<Duration> {
    let mut secs = 0u64;
    let mut number = String::new();
    for c in text.chars() {
        let unit = match c {
            '0'..='9' => {
                number.push(c);
                continue;
            }
            's' => 1,
            'm' => 60,
            'h' => 3600,
            'd' => 86400,
            _ => return None,
        };
        secs += number.parse::<u64>().ok()? * unit;
        number.clear();
    }
    number.is_empty().then(|| Duration::from_secs(secs))
}

#[derive(Debug)]
pub struct Provisioning {
    pub rules: Vec<Rule>,
    /// Every contact point's address variable.
    pub addresses: BTreeSet<String>,
}

#[derive(Clone, Debug, PartialEq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sample {
    pub series: String,
    pub value: f64,
    /// Seconds before the write.
    pub age: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Drill {
    Samples(Vec<Sample>),
    StoreUnreachable,
}

fn list<'a>(v: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    v.get(key)
        .and_then(Value::as_sequence)
        .into_iter()
        .flatten()
}

fn text<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == ':'))
        .filter(|w| !w.is_empty())
}

fn reads(rule: &Value) -> Option<BTreeSet<String>> {
    let mut read = BTreeSet::new();
    for query in list(rule, "data") {
        let Some(expr) = query.get("model").and_then(|m| text(m, "expr")) else {
            continue;
        };
        let nameless = expr.match_indices('{').any(|(at, _)| {
            !expr[..at]
                .trim_end()
                .ends_with(|c: char| c.is_ascii_alphanumeric() || c == '_' || c == ':')
        });
        if nameless || expr.contains("__name__") {
            return None;
        }
        read.extend(words(expr).map(str::to_string));
    }
    Some(read)
}

/// Rules drilled on one store and one Grafana.
#[derive(Debug)]
pub struct Stack<'a> {
    /// When a rule of the stack that has not fired is red. A rule's `for` adds nothing to it:
    /// `hasten` shortens the hold.
    pub cutoff: Duration,
    pub rules: Vec<(&'a Rule, &'a Drill)>,
}

/// Whether neither drill's samples can reach the other rule's queries.
fn apart(a: (&Rule, &Drill), b: (&Rule, &Drill)) -> bool {
    let unreached =
        |(rule, _): (&Rule, &Drill), (_, drill): (&Rule, &Drill)| match (&rule.reads, drill) {
            (Some(read), Drill::Samples(samples)) => samples
                .iter()
                .all(|s| words(&s.series).next().is_none_or(|m| !read.contains(m))),
            _ => false,
        };
    unreached(a, b) && unreached(b, a)
}

/// The fewest stacks a first fit finds in which no rule can fire on another's samples. An
/// unreachable-store drill is alone: it must hear no other rule.
pub fn stacks<'a>(drills: &'a [(&'a Rule, Drill)], cutoff: Duration) -> Vec<Stack<'a>> {
    let mut stacks: Vec<Stack> = Vec::new();
    for (rule, drill) in drills {
        let member = (*rule, drill);
        match stacks
            .iter_mut()
            .find(|s| s.rules.iter().all(|other| apart(member, *other)))
        {
            Some(stack) => stack.rules.push(member),
            None => stacks.push(Stack {
                cutoff,
                rules: vec![member],
            }),
        }
    }
    stacks
}

/// Reads `(file, content)` pairs of the alerting directory.
pub fn read_provisioning(files: &[(String, String)]) -> Result<Provisioning, String> {
    let mut points = BTreeMap::new();
    let mut bus = None;
    let mut rules = Vec::new();
    let docs = files
        .iter()
        .map(|(f, c)| {
            serde_yaml::from_str::<Value>(c)
                .map(|d| (f, d))
                .map_err(|e| format!("{f}: {e}"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    for (file, doc) in &docs {
        for point in list(doc, "contactPoints") {
            let name = text(point, "name").ok_or(format!("{file}: a contact point has no name"))?;
            for receiver in list(point, "receivers") {
                let var = receiver
                    .get("settings")
                    .and_then(|s| text(s, "url"))
                    .and_then(|u| u.strip_prefix("$__env{")?.strip_suffix('}'))
                    .ok_or(format!(
                        "{file}: contact point {name} has no $__env address the drill can point at its stand-in"
                    ))?;
                points.insert(name.to_string(), var.to_string());
            }
        }
        for policy in list(doc, "policies") {
            bus = text(policy, "receiver").map(str::to_string);
        }
    }
    for (file, doc) in &docs {
        for rule in list(doc, "groups").flat_map(|g| list(g, "rules")) {
            let uid = text(rule, "uid").ok_or(format!("{file}: a rule has no uid"))?;
            let receiver = rule
                .get("notification_settings")
                .and_then(|n| text(n, "receiver"))
                .or(bus.as_deref())
                .ok_or(format!(
                    "{file}: rule {uid} has no receiver and no root policy"
                ))?;
            let route = points.get(receiver).ok_or(format!(
                "{file}: rule {uid} routes to {receiver}, which is no contact point"
            ))?;
            rules.push(Rule {
                reads: reads(rule),
                uid: uid.to_string(),
                file: (*file).clone(),
                route: route.clone(),
            });
        }
    }
    Ok(Provisioning {
        rules,
        addresses: points.into_values().collect(),
    })
}

/// What Grafana would do with a rule's notification: for each policy that may take it, the
/// settings in force there and the contact point they reach.
type NotificationPath = Vec<(Mapping, Value)>;

#[derive(Clone, Copy, PartialEq)]
enum Match {
    Yes,
    Maybe,
    No,
}

/// A label the rule does not set itself can come from its query, so it may match.
fn matches(policy: &Value, labels: &BTreeMap<&str, &str>) -> Match {
    let other = ["matchers", "match", "match_re"];
    let mut all = if other.iter().any(|k| policy.get(k).is_some()) {
        Match::Maybe
    } else {
        Match::Yes
    };
    for matcher in list(policy, "object_matchers") {
        let part = |i| matcher.get(i).and_then(Value::as_str);
        let value = part(0)
            .and_then(|l| labels.get(l))
            .filter(|v| !v.contains("{{"));
        match (value, part(1), part(2)) {
            (Some(v), Some("="), Some(want)) if *v != want => return Match::No,
            (Some(v), Some("!="), Some(want)) if *v == want => return Match::No,
            (Some(_), Some("=" | "!="), Some(_)) => {}
            _ => all = Match::Maybe,
        }
    }
    all
}

/// The settings a policy takes from the one above it, overlaid with its own.
fn overlay(above: &Mapping, policy: &Value) -> Mapping {
    let structural = [
        "orgId",
        "routes",
        "continue",
        "object_matchers",
        "matchers",
        "match",
        "match_re",
    ];
    let mut settings = above.clone();
    for (key, value) in policy.as_mapping().into_iter().flatten() {
        if !structural.iter().any(|s| key.as_str() == Some(s)) {
            settings.insert(key.clone(), value.clone());
        }
    }
    settings
}

fn reached(
    policy: &Value,
    above: &Mapping,
    labels: &BTreeMap<&str, &str>,
    into: &mut Vec<Mapping>,
) {
    let settings = overlay(above, policy);
    let mut taken = false;
    for route in list(policy, "routes") {
        let found = matches(route, labels);
        if found == Match::No {
            continue;
        }
        reached(route, &settings, labels, into);
        if found == Match::Yes {
            taken = true;
            if route.get("continue").and_then(Value::as_bool) != Some(true) {
                break;
            }
        }
    }
    if !taken {
        into.push(settings);
    }
}

/// Every rule of `files` whose path can be resolved there.
fn notification_paths(files: &[(String, String)]) -> BTreeMap<String, NotificationPath> {
    let docs: Vec<Value> = files
        .iter()
        .filter_map(|(_, c)| serde_yaml::from_str(c).ok())
        .collect();
    let points: BTreeMap<&str, &Value> = docs
        .iter()
        .flat_map(|d| list(d, "contactPoints"))
        .filter_map(|p| Some((text(p, "name")?, p)))
        .collect();
    let root = docs.iter().flat_map(|d| list(d, "policies")).last();
    let mut paths = BTreeMap::new();
    for group in docs.iter().flat_map(|d| list(d, "groups")) {
        for rule in list(group, "rules") {
            let Some(uid) = text(rule, "uid") else {
                continue;
            };
            let mut labels: BTreeMap<&str, &str> = rule
                .get("labels")
                .and_then(Value::as_mapping)
                .into_iter()
                .flatten()
                .filter_map(|(k, v)| Some((k.as_str()?, v.as_str()?)))
                .collect();
            labels.extend(text(rule, "title").map(|t| ("alertname", t)));
            labels.extend(text(group, "folder").map(|f| ("grafana_folder", f)));
            let settings = match rule.get("notification_settings") {
                Some(own) => vec![overlay(
                    &root.map_or_else(Mapping::new, |r| overlay(&Mapping::new(), r)),
                    own,
                )],
                None => {
                    let mut into = Vec::new();
                    if let Some(root) = root {
                        reached(root, &Mapping::new(), &labels, &mut into);
                    }
                    into
                }
            };
            let path: Option<NotificationPath> = settings
                .into_iter()
                .map(|s| {
                    let point = points.get(s.get("receiver")?.as_str()?)?;
                    Some((s, (*point).clone()))
                })
                .collect();
            if let Some(path) = path.filter(|p| !p.is_empty()) {
                paths.insert(uid.to_string(), path);
            }
        }
    }
    paths
}

/// The rules a branch's changed paths call for: its own rule or drill file, or a notification
/// path that is not the base's. `base` and `head` are the alerting directory at each.
pub fn select<'a>(
    rules: &'a [Rule],
    changed: &[String],
    base: &[(String, String)],
    head: &[(String, String)],
) -> Vec<&'a Rule> {
    let every = changed.iter().any(|c| EVERY_RULE.contains(&c.as_str()));
    let (before, after) = (notification_paths(base), notification_paths(head));
    rules
        .iter()
        .filter(|r| {
            every
                || changed.iter().any(|c| {
                    *c == format!("{ALERTING}/{}", r.file)
                        || *c == format!("{DRILLS}/{}.toml", r.uid)
                        || *c == format!("{ROUTES}/{}.yaml", r.uid)
                })
                || before
                    .get(&r.uid)
                    .is_none_or(|p| Some(p) != after.get(&r.uid))
        })
        .collect()
}

/// `store = "unreachable"`, or `samples = [{ series, value, age }]`.
pub fn read_drill(content: &str) -> Result<Drill, String> {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct File {
        store: Option<String>,
        samples: Option<Vec<Sample>>,
    }
    let f: File = toml::from_str(content).map_err(|e| e.to_string())?;
    match (f.store.as_deref(), f.samples) {
        (Some("unreachable"), None) => Ok(Drill::StoreUnreachable),
        (None, Some(s)) => Ok(Drill::Samples(s)),
        _ => Err("a drill holds `samples` or `store = \"unreachable\"`".into()),
    }
}

/// Shortens each `group_wait` under a minute, which only batches a notification with its neighbours.
/// A longer one is the route's point and is kept.
fn hasten_waits(v: &mut Value) {
    match v {
        Value::Mapping(m) => {
            for (key, value) in m.iter_mut() {
                let batching = key.as_str() == Some("group_wait")
                    && value
                        .as_str()
                        .and_then(duration)
                        .is_some_and(|d| d < Duration::from_secs(60));
                if batching {
                    *value = format!("{EVALUATION_SECS}s").into();
                } else {
                    hasten_waits(value);
                }
            }
        }
        Value::Sequence(items) => items.iter_mut().for_each(hasten_waits),
        _ => {}
    }
}

/// The staged copy evaluates every group each `EVALUATION_SECS`, holds each rule for as many
/// of those evaluations as its `for` spans of the tree's, and batches no notification longer.
pub fn hasten(content: &str) -> Result<String, String> {
    let mut doc: Value = serde_yaml::from_str(content).map_err(|e| e.to_string())?;
    hasten_waits(&mut doc);
    if let Some(groups) = doc.get_mut("groups").and_then(Value::as_sequence_mut) {
        for g in groups.iter_mut().filter_map(Value::as_mapping_mut) {
            let every = g
                .get("interval")
                .and_then(Value::as_str)
                .and_then(duration)
                .filter(|d| !d.is_zero());
            let rules = g.get_mut("rules").and_then(Value::as_sequence_mut);
            for rule in rules.into_iter().flatten() {
                let Some(held) = text(rule, "for") else {
                    continue;
                };
                let uid = text(rule, "uid").unwrap_or("?");
                let held = duration(held).ok_or(format!(
                    "rule {uid} has a `for` the drill cannot read: {held}"
                ))?;
                if held.is_zero() {
                    continue;
                }
                let every = every.ok_or(format!(
                    "rule {uid} has a `for` and its group no interval the drill can read"
                ))?;
                let evaluations = held.as_secs().div_ceil(every.as_secs());
                rule["for"] = format!("{}s", evaluations * EVALUATION_SECS).into();
            }
            g.insert("interval".into(), format!("{EVALUATION_SECS}s").into());
        }
    }
    serde_yaml::to_string(&doc).map_err(|e| e.to_string())
}

/// The exposition text of `samples` as of `now` (seconds).
pub fn exposition<'a>(samples: impl IntoIterator<Item = &'a Sample>, now: u64) -> String {
    samples
        .into_iter()
        .map(|s| {
            format!(
                "{} {} {}\n",
                s.series,
                s.value,
                now.saturating_sub(s.age) * 1000
            )
        })
        .collect()
}

/// Whether a line of the stand-in (`/<address var> <webhook body>`) is `rule` firing.
/// A rule that errs or reads nothing notifies too, which only an unreachable-store drill wants.
pub fn fired(line: &str, rule: &Rule, drill: &Drill) -> bool {
    let Some(body) = line
        .strip_prefix('/')
        .and_then(|l| l.strip_prefix(rule.route.as_str()))
        .and_then(|l| l.strip_prefix(' '))
    else {
        return false;
    };
    let Ok(body) = serde_json::from_str::<serde_json::Value>(body) else {
        return false;
    };
    let view = format!("/grafana/{}/view", rule.uid); // not a path: part of a Grafana URL
    body["alerts"].as_array().into_iter().flatten().any(|a| {
        let name = a["labels"]["alertname"].as_str().unwrap_or("");
        a["status"] == "firing"
            && a["generatorURL"]
                .as_str()
                .is_some_and(|u| u.contains(&view))
            && (*drill == Drill::StoreUnreachable
                || !matches!(name, "DatasourceError" | "DatasourceNoData"))
    })
}

/// What a notification that was not the drilled rule's firing was: its route and alert names.
fn heading(line: &str) -> Option<String> {
    let (route, body) = line.strip_prefix('/')?.split_once(' ')?;
    let body = serde_json::from_str::<serde_json::Value>(body).unwrap_or_default();
    let names: BTreeSet<&str> = body["alerts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|a| a["labels"]["alertname"].as_str())
        .collect();
    Some(format!("{route} {names:?}"))
}

/// What an outage drill makes of everything else that was notified while it listened.
fn outage(fired_after: u64, others: &BTreeMap<String, u32>) -> Outcome {
    if others.is_empty() {
        Outcome::Fired(fired_after)
    } else {
        Outcome::Red(format!(
            "an unreachable store must send this rule's notification and no other; also heard: {others:?}"
        ))
    }
}

#[derive(Debug, PartialEq)]
pub enum Outcome {
    Fired(u64),
    /// The tree's fault.
    Red(String),
    CouldNotRun(String),
    /// The rule sent its alerts and the post was lost on the way, on a fresh stack too: the tree
    /// is not at fault.
    PostLost(String),
}

/// The exit status and the report: every drilled rule, then the one `fence:` line.
pub fn report(results: &[(String, Outcome)]) -> (i32, String) {
    let mut out = String::new();
    let mut summary = Vec::new();
    for (uid, outcome) in results {
        summary.push(match outcome {
            Outcome::Fired(s) => format!("{uid} {s}s"),
            Outcome::Red(why) => {
                out.push_str(&format!("alert-drill: red: {uid}: {why}\n"));
                format!("{uid} red")
            }
            Outcome::PostLost(why) => {
                out.push_str(&format!(
                    "alert-drill: {uid}: fired, its post was lost: {why}\n"
                ));
                format!("{uid} fired, post lost")
            }
            Outcome::CouldNotRun(why) => {
                out.push_str(&format!("alert-drill: could not run: {uid}: {why}\n"));
                format!("{uid} not run")
            }
        });
    }
    out.push_str(&format!(
        "fence: alert-drill checked {} rules: {}\n",
        results.len(),
        summary.join(", ")
    ));
    let rc = if results.iter().any(|(_, o)| matches!(o, Outcome::Red(_))) {
        1
    } else if results
        .iter()
        .any(|(_, o)| matches!(o, Outcome::CouldNotRun(_)))
    {
        75
    } else {
        0
    };
    (rc, out)
}

struct Args {
    tree: PathBuf,
    work: PathBuf,
    base: Option<String>,
    head: String,
    name: String,
    vm_image: String,
    grafana_image: String,
    plugins: Option<PathBuf>,
    token: PathBuf,
    remove: Vec<String>,
    limit: Duration,
    quiet: Duration,
    client: Vec<String>,
}

fn parse_args(args: &[String]) -> Result<Args, String> {
    let at = args
        .iter()
        .position(|a| a == "--")
        .ok_or("no `-- <client>`")?;
    let (flags, client) = (&args[..at], args[at + 1..].to_vec());
    let mut given = BTreeMap::new();
    let mut force = false;
    let mut it = flags.iter();
    while let Some(flag) = it.next() {
        if flag == "--force" {
            force = true;
            continue;
        }
        let value = it.next().ok_or(format!("{flag} takes a value"))?;
        given.insert(flag.as_str(), value.clone());
    }
    let mut take = |k: &str| given.remove(k).filter(|v| !v.is_empty());
    let need = |v: Option<String>, k: &str| v.ok_or(format!("no {k}"));
    let parsed = Args {
        tree: need(take("--tree"), "--tree")?.into(),
        work: need(take("--work"), "--work")?.into(),
        base: take("--base").filter(|_| !force),
        head: take("--head").unwrap_or_else(|| "HEAD".into()),
        name: need(take("--name"), "--name")?,
        vm_image: need(take("--vm-image"), "--vm-image")?,
        grafana_image: need(take("--grafana-image"), "--grafana-image")?,
        plugins: take("--plugins").map(PathBuf::from),
        token: need(take("--token"), "--token")?.into(),
        remove: need(take("--remove"), "--remove")?
            .split_whitespace()
            .map(str::to_string)
            .collect(),
        limit: Duration::from_secs(
            need(take("--limit"), "--limit")?
                .parse()
                .map_err(|e| format!("--limit: {e}"))?,
        ),
        quiet: Duration::from_secs(
            need(take("--quiet"), "--quiet")?
                .parse()
                .map_err(|e| format!("--quiet: {e}"))?,
        ),
        client,
    };
    if let Some(k) = given.keys().next() {
        return Err(format!("unknown argument: {k}"));
    }
    if parsed.client.is_empty() {
        return Err("no client after --".into());
    }
    if !force && parsed.base.is_none() {
        return Err("no --base and no --force".into());
    }
    Ok(parsed)
}

pub(crate) struct Client<'a> {
    pub(crate) argv: &'a [String],
}

impl Client<'_> {
    fn command(&self, secs: u64, args: &[&str]) -> spira_config::bounded::Bounded {
        let mut c = bounded_for(&self.argv[0], &secs.to_string());
        c.args(&self.argv[1..]).args(args);
        c
    }

    /// True only when the backend lists no container of that name; a listing that fails is not "gone".
    pub(crate) fn is_gone(&self, name: &str) -> bool {
        let filter = format!("name=^{name}$");
        self.call(
            LIST_SECS,
            &["ps", "-a", "--filter", &filter, "--format", "{{.Names}}"],
            "",
        )
        .is_ok_and(|listed| listed.trim().is_empty())
    }

    /// Asks again after a refusal and confirms it is gone; `Err` names a container still there
    /// and what the backend said. `secs` bounds each attempt.
    pub(crate) fn remove(&self, remove: &[&str], name: &str, secs: u64) -> Result<(), String> {
        let mut args = remove.to_vec();
        args.push(name);
        let mut said = String::new();
        let until = Instant::now() + Duration::from_secs(2 * secs);
        let gone = (0..REMOVE_ATTEMPTS).any(|attempt| {
            if attempt > 0 && Instant::now() >= until {
                return false;
            }
            if let Err(e) = self.call(secs, &args, "") {
                said = e;
            }
            self.is_gone(name)
        });
        match gone {
            true => Ok(()),
            false => Err(format!("could not remove {name}: {said}")),
        }
    }

    /// Stdout on success; the last line of stderr otherwise.
    pub(crate) fn call(&self, secs: u64, args: &[&str], stdin: &str) -> Result<String, String> {
        let mut c = self.command(secs, args);
        c.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = c.spawn().map_err(|e| e.to_string())?;
        if let Some(mut pipe) = child.stdin.take() {
            // A client that exits without reading says why through its status.
            let _ = pipe.write_all(stdin.as_bytes());
        }
        let out = child.wait_with_output().map_err(|e| e.to_string())?;
        if out.status.success() {
            return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
        }
        let said = String::from_utf8_lossy(&out.stderr);
        Err(format!(
            "{}: {}",
            out.status,
            said.trim().lines().last().unwrap_or("")
        ))
    }
}

/// Removes the drill's containers on every way out; Grafana first, as it lives in the store's
/// network namespace.
struct Containers<'a> {
    client: &'a Client<'a>,
    remove: &'a [String],
    names: Vec<String>,
}

impl Drop for Containers<'_> {
    fn drop(&mut self) {
        let remove: Vec<&str> = self.remove.iter().map(String::as_str).collect();
        for name in self.names.iter().rev() {
            if let Err(why) = self.client.remove(&remove, name, REMOVE_SECS) {
                eprintln!("alert-drill: {why}");
            }
        }
    }
}

/// What the image runs, so that `timeout` can run it.
fn entrypoint(client: &Client, image: &str) -> Result<String, String> {
    let format = "{{index .Config.Entrypoint 0}}";
    let said = client.call(30, &["image", "inspect", "--format", format, image], "")?;
    match said.trim() {
        "" => Err(format!("{image} has no entrypoint")),
        program => Ok(program.to_string()),
    }
}

/// Grafana's log; an unreadable one is an error, since a rule is only called silent by what the log does not say.
fn grafana_log(client: &Client, grafana: &str) -> Result<String, String> {
    let mut logs = client.command(LOG_SECS, &["logs", grafana]);
    let out = logs.output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(format!("{:?}", out.status));
    }
    let text = [out.stdout, out.stderr].concat();
    Ok(String::from_utf8_lossy(&text).into_owned())
}

/// The end of the Grafana log's warnings and errors about rules and notifications.
fn complaints(log: &str, uid: &str) -> String {
    let mut lines: Vec<&str> = log
        .lines()
        .filter(|l| {
            l.contains(uid)
                || (l.contains("logger=ngalert")
                    && (l.contains("level=error") || l.contains("level=warn")))
        })
        .collect();
    lines.drain(..lines.len().saturating_sub(15));
    lines.join("\n")
}

/// Whether Grafana's log shows the rule's alerts going to be notified.
fn sent(log: &str, uid: &str) -> bool {
    let rule = format!("rule_uid={uid} ");
    log.lines()
        .any(|l| l.contains(&rule) && l.contains("Sending alerts to local notifier"))
}

/// Grafana's account of a post the stand-in failed. It names no rule, so it clears none.
fn failed_posts(log: &str) -> Vec<&str> {
    let stand_in = format!("127.0.0.1:{RECEIVER_PORT}");
    log.lines()
        .filter(|l| l.contains("Notify for alerts failed") && l.contains(&stand_in))
        .collect()
}

struct Receiving {
    child: BoundedChild,
    lines: Receiver<String>,
}

const PROBE: &str = "/probe"; // not a path: the probe's request path

/// Posts to the stand-in until it says it heard, so that a silent rule is never a deaf receiver.
fn listening(client: &Client, store: &str, lines: &Receiver<String>) -> Result<(), String> {
    let url = format!("http://127.0.0.1:{RECEIVER_PORT}{PROBE}");
    let mut last = String::new();
    for _ in 0..PROBES {
        if INTERRUPTED.load(Ordering::SeqCst) {
            break;
        }
        let post = [
            "exec",
            store,
            "wget",
            "-q",
            "-O",
            "-",
            "-T",
            "2",
            "--post-data=probe",
            &url,
        ];
        if let Err(e) = client.call(10, &post, "") {
            last = e;
        }
        let deadline = Instant::now() + Duration::from_secs(1);
        while let Some(left) = deadline.checked_duration_since(Instant::now()) {
            match lines.recv_timeout(left) {
                Ok(line) if line.starts_with(PROBE) => return Ok(()),
                Ok(_) => {}
                Err(_) => break,
            }
        }
    }
    Err(format!("the stand-in receiver does not answer {last}"))
}

impl Drop for Receiving {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Grafana's own clocks: how often it evaluates, and how often it takes up provisioned routes, which
/// is a minute unless told. In a file, as Grafana ignores the tick's environment variable.
fn grafana_ini() -> String {
    let every = format!("{EVALUATION_SECS}s");
    format!(
        "[feature_toggles]\nenable = configurableSchedulerTick\n[unified_alerting]\n\
         scheduler_tick_interval = {every}\nmin_interval = {every}\ndisable_jitter = true\n\
         admin_config_poll_interval = {every}\nalertmanager_config_poll_interval = {every}\n"
    )
}

struct Stage {
    receiver: PathBuf,
    ini: PathBuf,
    provisioning: PathBuf,
    hosts: PathBuf,
    addresses: BTreeSet<String>,
}

fn write_samples(client: &Client, store: &str, samples: &[&Sample]) -> Result<(), String> {
    if samples.is_empty() {
        return Ok(());
    }
    // The store may still be opening its port.
    let script = format!(
        "cat > /tmp/samples; i=0; until wget -q -O /dev/null --post-file=/tmp/samples {STORE}; do i=$((i+1)); [ $i -lt 30 ] || exit 1; sleep 1; done" // not a path: inside the container
    );
    client
        .call(
            60,
            &["exec", "-i", store, "sh", "-c", &script],
            &exposition(samples.iter().copied(), now()),
        )
        .map(drop)
        .map_err(|e| format!("could not write the drill's samples: {e}"))
}

/// Drills one stack, pushing each rule's outcome as it is known.
fn drill_stack(
    args: &Args,
    stage: &Stage,
    index: usize,
    stack: &Stack,
    results: &mut Vec<(String, Outcome)>,
) -> Result<(), String> {
    let client = Client { argv: &args.client };
    let store = format!("{}-v{index}", args.name);
    let grafana = format!("{}-g{index}", args.name);
    let mut held = Containers {
        client: &client,
        remove: &args.remove,
        names: Vec::new(),
    };
    let limit = stack.cutoff;
    let unreachable = stack
        .rules
        .iter()
        .any(|(_, d)| **d == Drill::StoreUnreachable);

    // An unreachable store is one that listens elsewhere: the namespace still needs its holder.
    let listen = if unreachable {
        "-httpListenAddr=:8429"
    } else {
        "-httpListenAddr=:8428"
    };
    held.names.push(store.clone());
    let lifetime = (limit.as_secs() + STORE_OUTLIVES_SECS).to_string();
    let program = entrypoint(&client, &args.vm_image)?;
    let received = format!("{}/stand-in", system_paths::TMP);
    let mounted = format!("{}:{received}:ro", stage.receiver.display());
    let mut run = vec![
        "run",
        "-d",
        "--name",
        &store,
        "--network",
        "none",
        "--pull",
        "never",
        "-v",
        &mounted,
    ];
    run.extend(SELF_ENDING);
    run.extend([
        &args.vm_image,
        &lifetime,
        &program,
        listen,
        "-search.latencyOffset=0s",
    ]);
    client
        .call(60, &run, "")
        .map_err(|e| format!("could not start {}: {e}", args.vm_image))?;
    let samples: Vec<&Sample> = stack
        .rules
        .iter()
        .filter_map(|(_, d)| match d {
            Drill::Samples(s) => Some(s),
            Drill::StoreUnreachable => None,
        })
        .flatten()
        .collect();
    write_samples(&client, &store, &samples)?;

    let port = RECEIVER_PORT.to_string();
    let mut receiver = client.command(limit.as_secs() + 120, &["exec", &store, &received, &port]);
    receiver
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut child = receiver.spawn().map_err(|e| e.to_string())?;
    let pipe = child
        .stderr
        .take()
        .ok_or("the stand-in receiver has no pipe")?;
    let (send, lines) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in std::io::BufReader::new(pipe).split(b'\n') {
            let Ok(line) = line else { break };
            if send
                .send(String::from_utf8_lossy(&line).into_owned())
                .is_err()
            {
                break;
            }
        }
    });
    let receiving = Receiving { child, lines };
    listening(&client, &store, &receiving.lines)?;

    let mut run: Vec<String> = [
        "run",
        "-d",
        "--name",
        &grafana,
        "--network",
        &format!("container:{store}"),
        "--pull",
        "never",
        "--user",
        "0:0",
    ]
    .map(str::to_string)
    .to_vec();
    let mut env = vec![
        "GF_ANALYTICS_REPORTING_ENABLED=false".into(),
        "GF_ANALYTICS_CHECK_FOR_UPDATES=false".into(),
        "GF_ANALYTICS_CHECK_FOR_PLUGIN_UPDATES=false".into(),
        "GF_DATABASE_WAL=true".into(),
    ];
    env.extend(
        stage
            .addresses
            .iter()
            .map(|v| format!("{v}=http://127.0.0.1:{RECEIVER_PORT}/{v}")),
    );
    for e in env {
        run.extend(["-e".into(), e]);
    }
    let dashboards = args.tree.join("spira/metrics/grafana/dashboards");
    // Where the container looks, under the same roots as a host's.
    let (etc, lib) = (system_paths::ETC, system_paths::VAR_LIB);
    let mut mounts = vec![
        (
            args.token.as_path(),
            format!("{}/alarm-token", system_paths::RUN),
        ),
        (stage.hosts.as_path(), format!("{etc}/hosts")),
        (stage.ini.as_path(), format!("{etc}/grafana/grafana.ini")),
        (
            stage.provisioning.as_path(),
            format!("{etc}/grafana/provisioning"),
        ),
        (dashboards.as_path(), format!("{lib}/grafana-dashboards")),
    ];
    if let Some(p) = &args.plugins {
        mounts.push((p.as_path(), format!("{lib}/grafana/plugins")));
    }
    for (from, to) in mounts {
        run.extend(["-v".into(), format!("{}:{to}:ro", from.display())]);
    }
    run.extend(SELF_ENDING.map(str::to_string));
    run.extend([
        args.grafana_image.clone(),
        (limit.as_secs() + GRAFANA_OUTLIVES_SECS).to_string(),
        entrypoint(&client, &args.grafana_image)?,
    ]);
    held.names.push(grafana.clone());
    client
        .call(60, &run.iter().map(String::as_str).collect::<Vec<_>>(), "")
        .map_err(|e| format!("could not start {}: {e}", args.grafana_image))?;

    let started = Instant::now();
    let (mut written, mut seen) = (started, started);
    let mut waiting = stack.rules.clone();
    let mut heard = BTreeMap::new();
    let mut receiver_errors: Vec<String> = Vec::new();
    let mut outage_fired: Option<(&Rule, u64, Instant)> = None;
    loop {
        if INTERRUPTED.load(Ordering::SeqCst) {
            return Err("interrupted".into());
        }
        let left = match outage_fired {
            Some((rule, after, at)) => match args.quiet.checked_sub(at.elapsed()) {
                Some(left) => left,
                None => {
                    results.push((rule.uid.clone(), outage(after, &heard)));
                    return Ok(());
                }
            },
            None => match limit.checked_sub(started.elapsed()) {
                Some(left) => left,
                None => break,
            },
        };
        match receiving
            .lines
            .recv_timeout(left.min(Duration::from_millis(200)))
        {
            Ok(line) if line.starts_with(PROBE) => {}
            Ok(line) if line.starts_with(FAULT) => receiver_errors.push(line),
            Ok(line) => {
                let after = started.elapsed().as_secs();
                let before = waiting.len();
                if outage_fired.is_none() {
                    waiting.retain(|(rule, drill)| {
                        if !fired(&line, rule, drill) {
                            return true;
                        }
                        if **drill == Drill::StoreUnreachable {
                            outage_fired = Some((rule, after, Instant::now()));
                        } else {
                            results.push((rule.uid.clone(), Outcome::Fired(after)));
                        }
                        false
                    });
                }
                if waiting.len() == before {
                    if let Some(h) = heading(&line) {
                        *heard.entry(h).or_insert(0u32) += 1;
                    }
                }
                if waiting.is_empty() && outage_fired.is_none() {
                    return Ok(());
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return Err("the stand-in receiver ended".into()),
        }
        if seen.elapsed() >= ALIVE {
            if client.is_gone(&grafana) {
                let after = started.elapsed().as_secs();
                return Err(format!("Grafana ended by itself within {after}s"));
            }
            seen = Instant::now();
        }
        if written.elapsed() >= REWRITE {
            write_samples(&client, &store, &samples)?;
            written = Instant::now();
        }
    }

    let running = client.call(30, &["inspect", "-f", "{{.State.Running}}", &grafana], "");
    let secs = limit.as_secs();
    match running {
        Ok(s) if s.trim() == "true" => {}
        Ok(_) => return Err(format!("Grafana was not running after {secs}s")),
        Err(e) => {
            return Err(format!(
                "could not ask whether Grafana was running after {secs}s: {e}"
            ))
        }
    }
    listening(&client, &store, &receiving.lines)?;
    let log = match grafana_log(&client, &grafana) {
        Ok(log) => log,
        Err(why) => {
            for (rule, _) in waiting {
                results.push((
                    rule.uid.clone(),
                    Outcome::CouldNotRun(format!(
                        "no notification reached ${} and Grafana's log could not be read to tell a silent rule from a lost post: {why}",
                        rule.route
                    )),
                ));
            }
            return Ok(());
        }
    };
    let failed = failed_posts(&log);
    for (rule, _) in waiting {
        eprintln!(
            "alert-drill: {}: the stand-in heard: {heard:?}; Grafana's last complaints:\n{}",
            rule.uid,
            complaints(&log, &rule.uid)
        );
        results.push((
            rule.uid.clone(),
            if failed.is_empty() || !sent(&log, &rule.uid) {
                Outcome::Red(format!(
                    "did not fire within {}s: no notification reached ${}",
                    limit.as_secs(),
                    rule.route
                ))
            } else {
                Outcome::PostLost(format!(
                    "Grafana does not send a failed post again; the receiver said: {}; Grafana said:\n{}",
                    if receiver_errors.is_empty() {
                        "nothing".to_string()
                    } else {
                        receiver_errors.join(" | ")
                    },
                    failed.join("\n")
                ))
            },
        ));
    }
    Ok(())
}

fn changed_paths(tree: &Path, base: &str, head: &str) -> Result<Vec<String>, String> {
    let range = format!("{base}...{head}");
    let out = bounded_for("git", "60")
        .arg("-C")
        .arg(tree)
        .args(["diff", "--name-only", &range])
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(format!(
            "git diff {range}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::to_string)
        .collect())
}

/// The alerting directory where `head` forked from `base`, its notification policies assembled.
fn alerting_at(
    tree: &Path,
    base: &str,
    head: &str,
    bounds: Bounds,
) -> Result<Vec<(String, String)>, String> {
    let git = Git::new(tree);
    let fork = git.merge_base(base, head)?;
    let read = |dir: &str| -> Result<Vec<(String, String)>, String> {
        git.files(&fork, dir)
            .into_iter()
            .map(|path| {
                let content = git
                    .show(&fork, &path)
                    .ok_or(format!("git show {fork}:{path} failed"))?;
                let name = path.rsplit('/').next().unwrap_or(&path).to_string();
                Ok((name, alert_routes::with_bounds(&content, bounds)))
            })
            .collect()
    };
    assembled(
        alert_routes::with_lost_query(read(ALERTING)?)?,
        &read(ROUTES)?,
    )
}

/// `files` with its `policies.yaml` replaced by the tree assembled from it and `routes`.
fn assembled(
    files: Vec<(String, String)>,
    routes: &[(String, String)],
) -> Result<Vec<(String, String)>, String> {
    files
        .into_iter()
        .map(|(name, content)| match name == alert_routes::POLICIES {
            true => Ok((name, alert_routes::assemble(&content, routes)?)),
            false => Ok((name, content)),
        })
        .collect()
}

/// The tree's alerting files, and a copy of its provisioning with the hastened intervals.
type Staged = (Provisioning, Vec<(String, String)>, Stage);

/// The install's own bounds; refused, named, when one does not resolve.
fn bounds() -> Result<Bounds, String> {
    bounds_from(
        |key| match spira_config::resolve::locate_home_for_process() {
            Ok(_) => spira_config::process::cfg(key),
            Err(_) => spira_config::process::cfg_declared(key),
        },
    )
}

fn bounds_from(cfg: impl Fn(&str) -> Result<String, String>) -> Result<Bounds, String> {
    Bounds::read(|key| seconds_of(&cfg, key))
}

fn seconds_of(cfg: &impl Fn(&str) -> Result<String, String>, key: &str) -> Result<u64, String> {
    let value = cfg(key).map_err(|e| format!("{key}: {e}"))?;
    value
        .trim()
        .parse()
        .map_err(|_| format!("{key}: {value:?} is not a number of seconds"))
}

fn stage(args: &Args, bounds: Bounds) -> Result<Staged, String> {
    let provisioning = args.tree.join("spira/metrics/grafana/provisioning");
    let staged = args.work.join("provisioning");
    let assembled_policies = alert_routes::assemble_tree(&args.tree)?;
    let mut alerting = Vec::new();
    let lost = lost_query_of(&provisioning.join("alerting"), bounds)?;
    for dir in ["alerting", "dashboards", "datasources"] {
        let from = provisioning.join(dir);
        std::fs::create_dir_all(staged.join(dir)).map_err(|e| e.to_string())?;
        let Ok(entries) = std::fs::read_dir(&from) else {
            continue;
        };
        for entry in entries {
            let entry = entry.map_err(|e| e.to_string())?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let mut content = std::fs::read_to_string(entry.path())
                .map_err(|e| format!("{}: {e}", entry.path().display()))?;
            if dir == "alerting" && name == alert_routes::POLICIES {
                content = assembled_policies.clone();
            }
            if dir == "alerting" {
                content = alert_routes::with_bounds(&content, bounds);
                content = content.replace(&lost.0, &lost.1);
                alerting.push((name.clone(), content.clone()));
                content = hasten(&content).map_err(|e| format!("{name}: {e}"))?;
            }
            std::fs::write(staged.join(dir).join(&name), content).map_err(|e| e.to_string())?;
        }
    }
    alerting.sort();
    let read = read_provisioning(&alerting)?;
    let hosts = args.work.join("hosts");
    std::fs::write(
        &hosts,
        "127.0.0.1 localhost victoria-metrics victoria-logs\n::1 localhost\n",
    )
    .map_err(|e| e.to_string())?;
    let receiver = args.work.join("stand-in");
    std::fs::write(&receiver, RECEIVER)
        .and_then(|()| std::fs::set_permissions(&receiver, Permissions::from_mode(0o755)))
        .map_err(|e| format!("{}: {e}", receiver.display()))?;
    let ini = args.work.join("grafana.ini");
    std::fs::write(&ini, grafana_ini()).map_err(|e| format!("{}: {e}", ini.display()))?;
    let stage = Stage {
        receiver,
        ini,
        provisioning: staged,
        hosts,
        addresses: read.addresses.clone(),
    };
    Ok((read, alerting, stage))
}

/// Drills `AT_ONCE` stacks at a time, the next starting as soon as one ends.
fn drill_all(args: &Args, stage: &Stage, stacks: &[Stack]) -> Vec<(String, Outcome)> {
    let next = AtomicUsize::new(0);
    let worker = || {
        let mut done = Vec::new();
        while !INTERRUPTED.load(Ordering::SeqCst) {
            let index = next.fetch_add(1, Ordering::SeqCst);
            let Some(stack) = stacks.get(index) else {
                break;
            };
            let mut results = Vec::new();
            let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                drill_stack(args, stage, index, stack, &mut results)
            }));
            let why = match ran {
                Ok(Ok(())) => None,
                Ok(Err(why)) => Some(why),
                Err(_) => Some("the drill panicked".into()),
            };
            if let Some(why) = why {
                let unjudged: Vec<_> = stack
                    .rules
                    .iter()
                    .map(|(r, _)| &r.uid)
                    .filter(|uid| results.iter().all(|(judged, _)| judged != *uid))
                    .map(|uid| (uid.clone(), Outcome::CouldNotRun(why.clone())))
                    .collect();
                results.extend(unjudged);
            }
            let lost: Vec<_> = stack
                .rules
                .iter()
                .filter(|(r, _)| {
                    results
                        .iter()
                        .any(|(uid, o)| *uid == r.uid && matches!(o, Outcome::PostLost(_)))
                })
                .cloned()
                .collect();
            if !lost.is_empty() {
                let again = Stack {
                    cutoff: stack.cutoff,
                    rules: lost,
                };
                let mut second = Vec::new();
                let ran = drill_stack(args, stage, stacks.len() + index, &again, &mut second);
                // A rule the rerun did not reach was fired once only: no verdict, never a pass.
                if let Err(why) = ran {
                    for (_, outcome) in results.iter_mut() {
                        if let Outcome::PostLost(first) = outcome {
                            *outcome = Outcome::CouldNotRun(format!(
                                "it could not be fired again on a fresh stack: {why}\nthe first run: {first}"
                            ));
                        }
                    }
                }
                for (uid, outcome) in second {
                    if let Some(first) = results.iter_mut().find(|(u, _)| *u == uid) {
                        first.1 = outcome;
                    }
                }
            }
            done.extend(results);
        }
        done
    };
    std::thread::scope(|s| {
        let workers: Vec<_> = (0..AT_ONCE.min(stacks.len()))
            .map(|_| s.spawn(worker))
            .collect();
        workers
            .into_iter()
            .flat_map(|w| w.join().unwrap_or_default())
            .collect()
    })
}

fn run(args: &Args) -> Result<i32, String> {
    let bounds = bounds()?;
    let (read, alerting, stage) = stage(args, bounds)?;
    let selected: Vec<&Rule> = match &args.base {
        Some(base) => select(
            &read.rules,
            &changed_paths(&args.tree, base, &args.head)?,
            &alerting_at(&args.tree, base, &args.head, bounds)?,
            &alerting,
        ),
        None => read.rules.iter().collect(),
    };
    let mut results: Vec<(String, Outcome)> = Vec::new();
    let mut drills = Vec::new();
    for rule in selected {
        let path = format!("{DRILLS}/{}.toml", rule.uid);
        let drill = std::fs::read_to_string(args.tree.join(&path))
            .map_err(|_| format!("the rule has no drill ({path})"))
            .and_then(|c| read_drill(&c).map_err(|e| format!("{path}: {e}")));
        match drill {
            Ok(d) => drills.push((rule, d)),
            Err(why) => results.push((rule.uid.clone(), Outcome::Red(why))),
        }
    }
    results.extend(drill_all(args, &stage, &stacks(&drills, args.limit)));
    if INTERRUPTED.load(Ordering::SeqCst) {
        return Ok(130);
    }
    results.sort_by(|a, b| a.0.cmp(&b.0));
    let (rc, out) = report(&results);
    print!("{out}");
    Ok(rc)
}

/// `gate alert-routes --provisioning DIR --routes DIR --out DIR`: the provisioning, with its
/// assembled policies, as Grafana is to load it.
pub fn routes_main(argv: &[String]) -> i32 {
    let usage = "usage: gate alert-routes --provisioning <dir> --routes <dir> --out <dir>";
    let [a, provisioning, b, routes, c, out] = argv else {
        eprintln!("{usage}");
        return 2;
    };
    if [a, b, c] != ["--provisioning", "--routes", "--out"] {
        eprintln!("{usage}");
        return 2;
    }
    let provisioned = bounds().and_then(|bounds| {
        provision_into(
            Path::new(provisioning),
            Path::new(routes),
            Path::new(out),
            bounds,
        )
    });
    match provisioned {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("gate alert-routes: {e}");
            1
        }
    }
}

fn provision_into(from: &Path, routes: &Path, out: &Path, bounds: Bounds) -> Result<(), String> {
    let policies = alert_routes::assemble_dirs(from, routes)?;
    let retired = alert_routes::retirements(
        &yaml_texts(&out.join("alerting"), bounds)?,
        &yaml_texts(&from.join("alerting"), bounds)?,
    )?;
    let lost = lost_query_of(&from.join("alerting"), bounds)?;
    for dir in ["alerting", "dashboards", "datasources"] {
        match std::fs::remove_dir_all(out.join(dir)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.to_string()),
            _ => {}
        }
        std::fs::create_dir_all(out.join(dir)).map_err(|e| e.to_string())?;
        let Ok(entries) = std::fs::read_dir(from.join(dir)) else {
            continue;
        };
        for entry in entries {
            let entry = entry.map_err(|e| e.to_string())?;
            let name = entry.file_name();
            let to = out.join(dir).join(&name);
            if dir == "alerting" && name == alert_routes::POLICIES {
                std::fs::write(&to, &policies).map_err(|e| e.to_string())?;
            } else if dir == "alerting" {
                let text = std::fs::read_to_string(entry.path())
                    .map_err(|e| format!("{}: {e}", entry.path().display()))?;
                let text = alert_routes::with_bounds(&text, bounds).replace(&lost.0, &lost.1);
                std::fs::write(&to, text).map_err(|e| e.to_string())?;
            } else {
                std::fs::copy(entry.path(), &to)
                    .map_err(|e| format!("{}: {e}", entry.path().display()))?;
            }
        }
    }
    if let Some(text) = retired {
        std::fs::write(out.join("alerting/retired.yaml"), text).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// The lost-series placeholder and the query the rules of `dir` fill it with.
fn lost_query_of(dir: &Path, bounds: Bounds) -> Result<(String, String), String> {
    let query = alert_routes::lost_query(&yaml_texts(dir, bounds)?)?;
    Ok((format!("${{{}}}", alert_routes::LOST_KEY), query))
}

/// Each `.yaml` file of `dir` with its bounds filled in; none where `dir` does not exist.
fn yaml_texts(dir: &Path, bounds: Bounds) -> Result<Vec<String>, String> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("{}: {e}", dir.display())),
    };
    let mut texts = Vec::new();
    for entry in entries {
        let path = entry.map_err(|e| e.to_string())?.path();
        if path.extension().is_some_and(|e| e == "yaml") {
            let text =
                std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            texts.push(alert_routes::with_bounds(&text, bounds));
        }
    }
    Ok(texts)
}

pub fn main(argv: &[String]) -> i32 {
    let args = match parse_args(argv) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("gate alert-drill: {e}");
            return 2;
        }
    };
    let handler = interrupt as extern "C" fn(libc::c_int) as libc::sighandler_t;
    unsafe {
        libc::signal(libc::SIGINT, handler);
        libc::signal(libc::SIGTERM, handler);
    }
    match run(&args) {
        Ok(rc) => rc,
        Err(e) => {
            eprintln!("alert-drill: red: {e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn landing_stalled_in(out: &Path) -> String {
        let text = std::fs::read_to_string(out.join("alerting/landing-flow.yaml")).unwrap();
        let doc: Value = serde_yaml::from_str(&text).unwrap();
        let rule = list(&doc, "groups")
            .flat_map(|g| list(g, "rules"))
            .find(|r| text_of(r, "uid") == "spira-landing-stalled")
            .cloned()
            .unwrap();
        serde_yaml::to_string(&rule).unwrap()
    }

    fn text_of(v: &Value, key: &str) -> String {
        text(v, key).unwrap_or_default().to_string()
    }

    fn provisioned_at(stall_secs: u64) -> String {
        let bounds = Bounds::read(|key| {
            Ok(match key {
                alert_routes::STALL_KEY => stall_secs,
                _ => 180,
            })
        })
        .unwrap();
        let tree = testkit::manifest_dir().join("..");
        let out = testkit::TempDir::new("alert-routes-stall");
        provision_into(
            &tree.join("spira/metrics/grafana/provisioning"),
            &tree.join(alert_routes::ROUTES),
            out.path(),
            bounds,
        )
        .unwrap();
        landing_stalled_in(out.path())
    }

    #[test_id(tmon15z)]
    #[test]
    fn the_landing_stalled_rule_is_provisioned_with_the_stall_time_in_all_three_places() {
        for secs in [7200, 600] {
            let rule = provisioned_at(secs);
            assert!(
                rule.contains(&format!("spira_landing_last_at[{secs}s]")),
                "{rule}"
            );
            assert!(rule.contains(&format!("from: {secs}\n")), "{rule}");
            assert!(rule.contains(&format!("> {secs})")), "{rule}");
            assert!(rule.contains(&format!("in {secs}s")), "{rule}");
            assert!(!rule.contains("${") && !rule.contains("[10m]"), "{rule}");
        }
    }

    #[test_id(tgrt4dl)]
    #[test]
    fn a_rule_or_contact_point_dropped_since_the_last_staging_is_listed_for_deletion() {
        let tree = testkit::TempDir::new("alert-routes-retired");
        let (from, routes, out) = (tree.join("from"), tree.join("routes"), tree.join("out"));
        std::fs::create_dir_all(from.join("alerting")).unwrap();
        let write = |name: &str, body: &str| {
            std::fs::write(from.join("alerting").join(name), body).unwrap();
        };
        let start = || {
            provision_into(&from, &routes, &out, Bounds::read(|_| Ok(1)).unwrap()).unwrap();
            std::fs::read_to_string(out.join("alerting/retired.yaml"))
                .ok()
                .map(|t| serde_yaml::from_str::<Value>(&t).unwrap())
        };
        let gone = |doc: &Value, key: &str| {
            list(doc, key)
                .map(|e| text_of(e, "uid"))
                .collect::<Vec<_>>()
        };
        write(alert_routes::POLICIES, "policies: [{ receiver: bus }]\n");
        write(
            "contacts.yaml",
            "contactPoints: [{ name: a, receivers: [{ uid: stays }, { uid: leaves-contact }] }]\n",
        );
        write(
            "rules.yaml",
            "groups: [{ rules: [{ uid: kept }, { uid: leaves-rule }] }]\n",
        );
        assert_eq!(start(), None, "a first staging owes nothing");

        write(
            "contacts.yaml",
            "contactPoints: [{ name: a, receivers: [{ uid: stays }] }]\n",
        );
        write("rules.yaml", "groups: [{ rules: [{ uid: kept }] }]\n");
        for attempt in ["the start after the removal", "a later start"] {
            let doc = start().unwrap_or_else(|| panic!("{attempt}: nothing to delete"));
            assert_eq!(gone(&doc, "deleteRules"), ["leaves-rule"], "{attempt}");
            assert_eq!(
                gone(&doc, "deleteContactPoints"),
                ["leaves-contact"],
                "{attempt}"
            );
        }

        write(
            "rules.yaml",
            "groups: [{ rules: [{ uid: kept }, { uid: leaves-rule }] }]\n",
        );
        let doc = start().expect("the contact point is still owed");
        assert_eq!(gone(&doc, "deleteRules"), Vec::<String>::new());
    }

    #[test_id(tsq31se)]
    #[test]
    fn an_unresolvable_stall_key_is_refused_by_name_with_no_number_filled_in() {
        let missing = bounds_from(|_| Err("no config".into())).unwrap_err();
        assert!(missing.contains("SPIRA_THROUGHPUT_STALL_SECS"), "{missing}");
        let odd = bounds_from(|_| Ok("soon".into())).unwrap_err();
        assert!(odd.contains("SPIRA_THROUGHPUT_STALL_SECS"), "{odd}");
        let watchdog = bounds_from(|k| match k {
            alert_routes::WATCHDOG_KEY => Err("no config".into()),
            _ => Ok("7200".into()),
        })
        .unwrap_err();
        assert!(watchdog.contains("SPIRA_WATCHDOG_BOUND_SECS"), "{watchdog}");
        assert_eq!(
            bounds_from(|_| Ok("7200".into())),
            Bounds::read(|_| Ok(7200))
        );
    }

    fn rule(uid: &str, file: &str) -> Rule {
        Rule {
            uid: uid.into(),
            file: file.into(),
            route: "BUS".into(),
            reads: Some(BTreeSet::new()),
        }
    }

    fn uids(rules: Vec<&Rule>) -> Vec<String> {
        rules.iter().map(|r| r.uid.clone()).collect()
    }

    fn selected(changed: &str) -> Vec<String> {
        let rules = [rule("a", "one.yaml"), rule("b", "two.yaml")];
        let same = [(
            "p.yaml".to_string(),
            "contactPoints: [{ name: bus }]
policies: [{ receiver: bus }]
groups: [{ rules: [{ uid: a }, { uid: b }] }]
"
            .to_string(),
        )];
        uids(select(&rules, &[changed.to_string()], &same, &same))
    }

    #[test_id(ts3jlfu)]
    #[test]
    fn a_changed_rule_file_or_drill_selects_its_rules_and_a_changed_drill_run_every_rule() {
        assert_eq!(selected(&format!("{ALERTING}/two.yaml")), ["b"]);
        assert_eq!(selected(&format!("{DRILLS}/a.toml")), ["a"]);
        for every in EVERY_RULE {
            assert_eq!(selected(every), ["a", "b"], "{every}");
        }
        for unmoved in [
            format!("{ALERTING}/policies.yaml"),
            format!("{ALERTING}/contact-points.yaml"),
            "spira/metrics/grafana/dashboards/d.json".into(),
            "README.md".into(),
        ] {
            assert!(selected(&unmoved).is_empty(), "{unmoved}");
        }
    }

    #[test_id(tl3tlos)]
    #[test]
    fn a_changed_route_file_selects_its_rule_and_no_other() {
        assert_eq!(selected(&format!("{ROUTES}/b.yaml")), ["b"]);
        assert_eq!(selected(&format!("{ROUTES}/a.yaml")), ["a"]);
        assert!(selected(&format!("{ROUTES}/c.yaml")).is_empty());
    }

    const POINTS: &str = "contactPoints:
  - name: bus
    receivers: [{ settings: { url: '$__env{BUS}' } }]
  - name: other
    receivers: [{ settings: { url: '$__env{OTHER}' } }]
  - name: ping
    receivers: [{ settings: { url: '$__env{PING}' } }]
";
    const POLICIES: &str = "policies:
  - receiver: bus
    routes:
      - receiver: bus
        object_matchers: [[who, '=', one]]
        continue: true
      - receiver: bus
        object_matchers: [[who, '=', two]]
        continue: true
";
    const THREE: &str = "groups:
  - folder: F
    rules:
      - { uid: a, labels: { who: one } }
      - { uid: b, labels: { who: two } }
      - { uid: c, notification_settings: { receiver: ping } }
";

    /// The rules selected when `file` alone changes from the fixture to `to`.
    fn moved(file: &str, to: &str) -> Vec<String> {
        let base: Vec<(String, String)> = [
            ("contact-points.yaml", POINTS),
            ("policies.yaml", POLICIES),
            ("r.yaml", THREE),
        ]
        .map(|(f, c)| (f.into(), c.into()))
        .to_vec();
        let mut head = base.clone();
        for (f, c) in &mut head {
            if f == file {
                *c = to.into();
            }
        }
        let read = read_provisioning(&head).unwrap();
        let changed = [format!("{ALERTING}/{file}")];
        uids(select(&read.rules, &changed, &base, &head))
    }

    #[test_id(tutdimo)]
    #[test]
    fn a_routing_change_selects_only_the_rules_whose_notification_path_it_changes() {
        let receiver = POLICIES.replacen(
            "- receiver: bus\n        object_matchers: [[who, '=', one]]",
            "- receiver: other\n        object_matchers: [[who, '=', one]]",
            1,
        );
        assert_ne!(receiver, POLICIES);
        assert_eq!(moved("policies.yaml", &receiver), ["a"]);
        let settings = POLICIES.replace(
            "[[who, '=', two]]",
            "[[who, '=', two]]\n        group_wait: 1h",
        );
        assert_eq!(moved("policies.yaml", &settings), ["b"]);
        let comment = format!("# why\n{POLICIES}");
        assert!(moved("policies.yaml", &comment).is_empty());
        let ping = POINTS.replace("{PING}' }", "{PING}', httpMethod: PUT }");
        assert_ne!(ping, POINTS);
        assert_eq!(moved("contact-points.yaml", &ping), ["c"]);
        let bus = POINTS.replace("{BUS}' }", "{BUS}', httpMethod: PUT }");
        assert_eq!(moved("contact-points.yaml", &bus), ["a", "b"]);
    }

    #[test_id(thrbeu8)]
    #[test]
    fn a_rule_whose_path_the_base_cannot_give_is_selected() {
        let head = [("p.yaml".to_string(), format!("{POINTS}{POLICIES}{THREE}"))];
        let read = read_provisioning(&head).unwrap();
        let no_policies = [("p.yaml".to_string(), format!("{POINTS}{THREE}"))];
        assert_eq!(
            uids(select(&read.rules, &[], &no_policies, &head)),
            ["a", "b"]
        );
        assert_eq!(uids(select(&read.rules, &[], &[], &head)), ["a", "b", "c"]);
    }

    #[test_id(tde2q63)]
    #[test]
    fn a_rule_is_heard_on_its_ping_contact_point_or_the_root_policys() {
        let points = "contactPoints:
  - name: bus
    receivers: [{ settings: { url: '$__env{BUS}' } }]
  - name: ping
    receivers: [{ settings: { url: '$__env{PING}' } }]
policies:
  - receiver: bus
";
        let rules = "groups:
  - rules:
      - uid: paged
      - uid: pinged
        notification_settings: { receiver: ping }
";
        let read = read_provisioning(&[
            ("p.yaml".into(), points.into()),
            ("r.yaml".into(), rules.into()),
        ])
        .unwrap();
        let routes: Vec<(&str, &str)> = read
            .rules
            .iter()
            .map(|r| (r.uid.as_str(), r.route.as_str()))
            .collect();
        assert_eq!(routes, [("paged", "BUS"), ("pinged", "PING")]);
    }

    #[test_id(tqc0iw5)]
    #[test]
    fn a_rule_that_holds_is_cut_off_like_one_that_does_not_and_holds_as_many_evaluations() {
        let points = "contactPoints:
  - name: bus
    receivers: [{ settings: { url: '$__env{BUS}' } }]
policies:
  - receiver: bus
";
        let rules = "groups:
  - interval: 5m
    rules:
      - uid: quick
        for: 0s
      - uid: slow
        for: 15m
";
        let read = read_provisioning(&[
            ("p.yaml".into(), points.into()),
            ("r.yaml".into(), rules.into()),
        ])
        .unwrap();
        let limit = Duration::from_secs(240);
        let none = Drill::Samples(vec![]);
        for rule in &read.rules {
            let alone = [(rule, none.clone())];
            let cutoffs: Vec<Duration> = stacks(&alone, limit).iter().map(|s| s.cutoff).collect();
            assert_eq!(cutoffs, [limit], "{}", rule.uid);
        }
        let staged: Value = serde_yaml::from_str(&hasten(rules).unwrap()).unwrap();
        assert_eq!(staged["groups"][0]["rules"][0]["for"], "0s");
        assert_eq!(staged["groups"][0]["rules"][1]["for"], "3s");
    }

    #[test_id(ttvw25l)]
    #[test]
    fn rules_share_a_stack_only_when_no_drill_reaches_another_rules_query() {
        let rules = "groups:
  - rules:
      - { uid: errors, data: [{ model: { expr: 'sum(calls{outcome=\"error\"})' } }] }
      - { uid: oks, data: [{ model: { expr: 'sum(calls{outcome=\"ok\"})' } }] }
      - { uid: slow, data: [{ model: { expr: 'max(seconds) > 1' } }] }
      - { uid: nameless, data: [{ model: { expr: 'count({job=\"x\"})' } }] }
      - { uid: outage }
policies:
  - receiver: bus
contactPoints:
  - name: bus
    receivers: [{ settings: { url: '$__env{BUS}' } }]
";
        let read = read_provisioning(&[("r.yaml".into(), rules.into())]).unwrap();
        let drill = |series: &str| {
            Drill::Samples(vec![Sample {
                series: series.into(),
                value: 1.0,
                age: 0,
            }])
        };
        let drills: Vec<(&Rule, Drill)> = read
            .rules
            .iter()
            .zip([
                drill("calls{outcome=\"error\"}"),
                drill("calls{outcome=\"ok\"}"),
                drill("seconds"),
                drill("other"),
                Drill::StoreUnreachable,
            ])
            .collect();
        let stacked: Vec<Vec<&str>> = stacks(&drills, Duration::from_secs(1))
            .iter()
            .map(|s| s.rules.iter().map(|(r, _)| r.uid.as_str()).collect())
            .collect();
        assert_eq!(
            stacked,
            [
                vec!["errors", "slow"],
                vec!["oks"],
                vec!["nameless"],
                vec!["outage"]
            ]
        );
    }

    #[test_id(tibvuza)]
    #[test]
    fn a_contact_point_the_drill_cannot_redirect_is_refused_by_name() {
        let points = "contactPoints:
  - name: hard
    receivers: [{ settings: { url: 'http://example.invalid' } }]
";
        let refused = read_provisioning(&[("p.yaml".into(), points.into())]).unwrap_err();
        assert!(refused.contains("contact point hard"), "{refused}");
    }

    #[test_id(the1j2g)]
    #[test]
    fn hastening_a_rule_file_shortens_its_intervals_and_holds_and_nothing_else() {
        let before = "groups:
  - name: g
    interval: 5m
    rules:
      - uid: a
        for: 7m
        data: [{ model: { expr: 'up > 0' } }]
        notification_settings: { group_wait: 30s, group_interval: 5m }
policies:
  - routes: [{ group_wait: 10s, routes: [{ group_wait: 1h }] }]
";
        let mut want: Value = serde_yaml::from_str(before).unwrap();
        want["groups"][0]["interval"] = "1s".into();
        want["groups"][0]["rules"][0]["for"] = "2s".into();
        want["groups"][0]["rules"][0]["notification_settings"]["group_wait"] = "1s".into();
        want["policies"][0]["routes"][0]["group_wait"] = "1s".into();
        let after: Value = serde_yaml::from_str(&hasten(before).unwrap()).unwrap();
        assert_eq!(after, want);
    }

    #[test_id(t0mp73z)]
    #[test]
    fn samples_are_written_at_their_age_in_milliseconds() {
        let Drill::Samples(s) =
            read_drill("samples = [{ series = 'm{a=\"b\"}', value = 3, age = 60 }]").unwrap()
        else {
            panic!("samples")
        };
        assert_eq!(exposition(&s, 1000), "m{a=\"b\"} 3 940000\n");
    }

    #[test_id(toskjj8)]
    #[test]
    fn a_drill_is_samples_or_an_unreachable_store_and_not_both() {
        assert_eq!(
            read_drill("store = \"unreachable\"").unwrap(),
            Drill::StoreUnreachable
        );
        assert!(read_drill("").is_err());
        assert!(read_drill("store = \"unreachable\"\nsamples = []").is_err());
        assert!(read_drill("sample = []").is_err());
    }

    fn notification(route: &str, uid: &str, name: &str, status: &str) -> String {
        format!(
            "/{route} {{\"alerts\":[{{\"status\":\"{status}\",\"labels\":{{\"alertname\":\"{name}\"}},\"generatorURL\":\"http://g/alerting/grafana/{uid}/view?orgId=1\"}}]}}"
        )
    }

    #[test_id(tptn4a9)]
    #[test]
    fn only_the_drilled_rule_firing_on_its_own_route_passes() {
        let r = rule("a", "one.yaml");
        let samples = Drill::Samples(vec![]);
        assert!(fired(
            &notification("BUS", "a", "T", "firing"),
            &r,
            &samples
        ));
        for line in [
            notification("BUSY", "a", "T", "firing"),
            notification("OTHER", "a", "T", "firing"),
            notification("BUS", "ab", "T", "firing"),
            notification("BUS", "a", "T", "resolved"),
            "/BUS not json".into(), // not a path: a heard line
        ] {
            assert!(!fired(&line, &r, &samples), "{line}");
        }
    }

    #[test_id(te4wteb)]
    #[test]
    fn a_rule_that_only_erred_passes_an_unreachable_store_drill_and_no_other() {
        let r = rule("a", "one.yaml");
        for name in ["DatasourceError", "DatasourceNoData"] {
            let line = notification("BUS", "a", name, "firing");
            assert!(!fired(&line, &r, &Drill::Samples(vec![])), "{name}");
            assert!(fired(&line, &r, &Drill::StoreUnreachable), "{name}");
        }
    }

    #[test_id(t52vbdn)]
    #[test]
    fn an_outage_drill_is_red_on_any_notification_beside_its_rules() {
        assert_eq!(outage(70, &BTreeMap::new()), Outcome::Fired(70));
        let others = BTreeMap::from([("BUS {\"DatasourceError\"}".to_string(), 2)]);
        let Outcome::Red(why) = outage(70, &others) else {
            panic!("a second notifier passed")
        };
        assert!(why.contains("DatasourceError"), "{why}");
    }

    #[test_id(tbhbjp2)]
    #[test]
    fn every_drilled_rule_is_reported_and_a_red_outranks_a_drill_that_could_not_run() {
        let results = [
            ("a".to_string(), Outcome::Fired(40)),
            ("b".to_string(), Outcome::Red("why".into())),
            ("c".to_string(), Outcome::CouldNotRun("cause".into())),
        ];
        let (rc, out) = report(&results);
        assert_eq!(rc, 1, "{out}");
        assert_eq!(
            out,
            "alert-drill: red: b: why\nalert-drill: could not run: c: cause\nfence: alert-drill checked 3 rules: a 40s, b red, c not run\n"
        );
        assert_eq!(report(&results[2..]).0, 75);
        assert_eq!(report(&results[..1]).0, 0);
    }

    #[test_id(tsvil9c)]
    #[test]
    fn a_failed_post_is_told_from_the_default_emails_noise_and_is_neither_red_nor_unjudged() {
        let log = "level=error msg=\"Notify for alerts failed\" err=\"grafana-default-email/email[0]: SMTP not configured\"\n\
level=error msg=\"Notify for alerts failed\" err=\"spira-page/webhook[0]: Post: read tcp 127.0.0.1:1->127.0.0.1:9999: read: connection reset by peer\"\n\
logger=ngalert.sender.router rule_uid=a org_id=1 level=info msg=\"Sending alerts to local notifier\"";
        assert!(sent(log, "a") && !sent(log, "b"));
        let failed = failed_posts(log);
        assert_eq!(failed.len(), 1, "{failed:?}");
        assert!(failed[0].contains("connection reset by peer"));
        assert!(failed_posts("level=info msg=fine").is_empty());
        let (rc, out) = report(&[("a".into(), Outcome::PostLost("why".into()))]);
        assert_eq!(rc, 0);
        assert!(
            out.contains("a: fired, its post was lost: why") && out.contains("a fired, post lost"),
            "{out}"
        );
    }
}
