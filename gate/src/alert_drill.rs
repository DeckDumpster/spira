//! `gate alert-drill`: drives each selected Grafana alert rule to firing on a throwaway
//! VictoriaMetrics and Grafana, and requires its notification at the route's address
//! (README.md "Alert drills"). `spira/grafana-load.sh` starts it and picks the client.

use serde_yaml::Value;
use spira_config::bounded::{bounded_for, BoundedChild};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const DRILLS: &str = "spira/metrics/alert-drills";
const ALERTING: &str = "spira/metrics/grafana/provisioning/alerting";
/// A change to one of these can move any rule's notification, or how it is observed.
const EVERY_RULE: [&str; 4] = [
    "spira/metrics/grafana/provisioning/alerting/policies.yaml",
    "spira/metrics/grafana/provisioning/alerting/contact-points.yaml",
    "spira/grafana-load.sh",
    "gate/src/alert_drill.rs",
];
const EVALUATION_SECS: u64 = 10;
const RECEIVER_PORT: u16 = 9999;
const AT_ONCE: usize = 6;
const PROBES: u32 = 30;
/// A loaded host can be slow to tear a container down, and a leaked one is worse.
const REMOVE_SECS: u64 = 90;
/// Past its rule's limit each container ends and removes itself, for a kill that runs no cleanup.
/// The store holds Grafana's network namespace, so it is the one that lasts longer.
const GRAFANA_OUTLIVES_SECS: u64 = 150;
const STORE_OUTLIVES_SECS: u64 = 300;
const SELF_ENDING: [&str; 3] = ["--rm", "--entrypoint", "timeout"];
const REWRITE: Duration = Duration::from_secs(30);
const STORE: &str = "http://127.0.0.1:8428/api/v1/import/prometheus";
/// busybox `nc -e` puts the connection on stdin and stdout; stderr stays the caller's and is shared
/// by every connection, so a line longer than one write is written under a lock.
pub const RECEIVE: &str = r#"#!/bin/sh
read -r method path rest
len=0
while IFS= read -r header; do
    header=${header%?}
    [ -n "$header" ] || break
    case "$header" in [Cc]ontent-[Ll]ength:*) len=$((${header#*:} + 0)) ;; esac
done
body=$(head -c "$len" | tr -d '\n')
printf '%s %s\n' "$path" "$body" > "$0.$$"
flock "$0.lock" cat "$0.$$" >&2
rm "$0.$$"
printf 'HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n'
"#;

static INTERRUPTED: AtomicBool = AtomicBool::new(false);

extern "C" fn interrupt(_: libc::c_int) {
    INTERRUPTED.store(true, Ordering::SeqCst);
}

#[derive(Debug, PartialEq, Eq)]
pub struct Rule {
    pub uid: String,
    pub file: String,
    /// The env var of the contact point's address: the rule's ping route, or the bus.
    pub route: String,
    /// The rule's `for`: how long its condition holds before it can notify.
    pub held: Duration,
}

impl Rule {
    fn limit(&self, base: Duration) -> Duration {
        base + self.held
    }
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

/// The long holds start first, so none of them is what the run waits on alone.
fn longest_first(mut rules: Vec<&Rule>) -> Vec<&Rule> {
    rules.sort_by_key(|r| std::cmp::Reverse(r.held));
    rules
}

#[derive(Debug)]
pub struct Provisioning {
    pub rules: Vec<Rule>,
    /// Every contact point's address variable.
    pub addresses: BTreeSet<String>,
}

#[derive(Debug, PartialEq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sample {
    pub series: String,
    pub value: f64,
    /// Seconds before the write.
    pub age: u64,
}

#[derive(Debug, PartialEq)]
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
            let held = match text(rule, "for") {
                Some(t) => duration(t).ok_or(format!(
                    "{file}: rule {uid} has a `for` the drill cannot read: {t}"
                ))?,
                None => Duration::ZERO,
            };
            rules.push(Rule {
                held,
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

/// The rules the changed paths call for.
pub fn select<'a>(rules: &'a [Rule], changed: &[String]) -> Vec<&'a Rule> {
    let every = changed.iter().any(|c| EVERY_RULE.contains(&c.as_str()));
    rules
        .iter()
        .filter(|r| {
            every
                || changed.iter().any(|c| {
                    *c == format!("{ALERTING}/{}", r.file)
                        || *c == format!("{DRILLS}/{}.toml", r.uid)
                })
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

/// The group interval is the one thing of the tree's provisioning the drill changes.
pub fn hasten(content: &str) -> Result<String, String> {
    let mut doc: Value = serde_yaml::from_str(content).map_err(|e| e.to_string())?;
    if let Some(groups) = doc.get_mut("groups").and_then(Value::as_sequence_mut) {
        for g in groups.iter_mut().filter_map(Value::as_mapping_mut) {
            g.insert("interval".into(), format!("{EVALUATION_SECS}s").into());
        }
    }
    serde_yaml::to_string(&doc).map_err(|e| e.to_string())
}

/// The exposition text of `samples` as of `now` (seconds).
pub fn exposition(samples: &[Sample], now: u64) -> String {
    samples
        .iter()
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

struct Client<'a> {
    argv: &'a [String],
}

impl Client<'_> {
    fn command(&self, secs: u64, args: &[&str]) -> spira_config::bounded::Bounded {
        let mut c = bounded_for(&self.argv[0], &secs.to_string());
        c.args(&self.argv[1..]).args(args);
        c
    }

    /// Stdout on success; the last line of stderr otherwise.
    fn call(&self, secs: u64, args: &[&str], stdin: &str) -> Result<String, String> {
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
        for name in self.names.iter().rev() {
            let mut args: Vec<&str> = self.remove.iter().map(String::as_str).collect();
            args.push(name);
            if let Err(e) = self.client.call(REMOVE_SECS, &args, "") {
                if self.client.call(5, &["inspect", name], "").is_ok() {
                    eprintln!("alert-drill: could not remove {name}: {e}");
                }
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

/// The end of the Grafana log's warnings and errors about rules and notifications.
fn complaints(client: &Client, grafana: &str, uid: &str) -> String {
    let mut logs = client.command(10, &["logs", grafana]);
    let Ok(out) = logs.output() else {
        return String::new();
    };
    let text = [out.stdout, out.stderr].concat();
    let text = String::from_utf8_lossy(&text);
    let mut lines: Vec<&str> = text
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

struct Stage {
    provisioning: PathBuf,
    hosts: PathBuf,
    addresses: BTreeSet<String>,
}

fn write_samples(client: &Client, store: &str, samples: &[Sample]) -> Result<(), String> {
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
            &exposition(samples, now()),
        )
        .map(drop)
        .map_err(|e| format!("could not write the drill's samples: {e}"))
}

fn drill_rule(
    args: &Args,
    stage: &Stage,
    index: usize,
    rule: &Rule,
    drill: &Drill,
) -> Result<Outcome, String> {
    let client = Client { argv: &args.client };
    let store = format!("{}-v{index}", args.name);
    let grafana = format!("{}-g{index}", args.name);
    let mut held = Containers {
        client: &client,
        remove: &args.remove,
        names: Vec::new(),
    };
    let started = Instant::now();
    let limit = rule.limit(args.limit);

    // An unreachable store is one that listens elsewhere: the namespace still needs its holder.
    let listen = match drill {
        Drill::StoreUnreachable => "-httpListenAddr=:8429",
        Drill::Samples(_) => "-httpListenAddr=:8428",
    };
    held.names.push(store.clone());
    let lifetime = (limit.as_secs() + STORE_OUTLIVES_SECS).to_string();
    let program = entrypoint(&client, &args.vm_image)?;
    let mut run = vec![
        "run",
        "-d",
        "--name",
        &store,
        "--network",
        "none",
        "--pull",
        "never",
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
    client
        .call(
            30,
            &[
                "exec",
                "-i",
                &store,
                "sh",
                "-c",
                "cat > /tmp/receive; chmod +x /tmp/receive",
            ],
            RECEIVE,
        )
        .map_err(|e| format!("could not place the stand-in receiver: {e}"))?;
    let samples: &[Sample] = match drill {
        Drill::Samples(s) => s,
        Drill::StoreUnreachable => &[],
    };
    write_samples(&client, &store, samples)?;

    let port = RECEIVER_PORT.to_string();
    let received = format!("{}/receive", system_paths::TMP);
    let mut nc = client.command(
        limit.as_secs() + 120,
        &["exec", &store, "nc", "-lk", "-p", &port, "-e", &received],
    );
    nc.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut child = nc.spawn().map_err(|e| e.to_string())?;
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
        format!("GF_UNIFIED_ALERTING_MIN_INTERVAL={EVALUATION_SECS}s"),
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

    let mut written = Instant::now();
    let mut heard = BTreeMap::new();
    let mut outage_fired: Option<(u64, Instant)> = None;
    loop {
        if INTERRUPTED.load(Ordering::SeqCst) {
            return Ok(Outcome::CouldNotRun("interrupted".into()));
        }
        let left = match outage_fired {
            Some((after, at)) => match args.quiet.checked_sub(at.elapsed()) {
                Some(left) => left,
                None => return Ok(outage(after, &heard)),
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
            Ok(line) if outage_fired.is_none() && fired(&line, rule, drill) => {
                let after = started.elapsed().as_secs();
                if *drill != Drill::StoreUnreachable {
                    return Ok(Outcome::Fired(after));
                }
                outage_fired = Some((after, Instant::now()));
            }
            Ok(line) if line.starts_with(PROBE) => {}
            Ok(line) => {
                if let Some(h) = heading(&line) {
                    *heard.entry(h).or_insert(0u32) += 1;
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return Err("the stand-in receiver ended".into()),
        }
        if written.elapsed() >= REWRITE {
            write_samples(&client, &store, samples)?;
            written = Instant::now();
        }
    }

    let running = client
        .call(5, &["inspect", "-f", "{{.State.Running}}", &grafana], "")
        .is_ok_and(|s| s.trim() == "true");
    if !running {
        return Err(format!(
            "Grafana was not running after {}s",
            limit.as_secs()
        ));
    }
    listening(&client, &store, &receiving.lines)?;
    eprintln!(
        "alert-drill: {}: the stand-in heard: {heard:?}; Grafana's last complaints:\n{}",
        rule.uid,
        complaints(&client, &grafana, &rule.uid)
    );
    Ok(Outcome::Red(format!(
        "did not fire within {}s: no notification reached ${}",
        limit.as_secs(),
        rule.route
    )))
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

/// The tree's alerting files, and a copy of its provisioning with the hastened intervals.
fn stage(args: &Args) -> Result<(Provisioning, Stage), String> {
    let provisioning = args.tree.join("spira/metrics/grafana/provisioning");
    let staged = args.work.join("provisioning");
    let mut alerting = Vec::new();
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
            if dir == "alerting" {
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
    let stage = Stage {
        provisioning: staged,
        hosts,
        addresses: read.addresses.clone(),
    };
    Ok((read, stage))
}

/// Drills `AT_ONCE` rules at a time, the next starting as soon as one ends.
fn drill_all(args: &Args, stage: &Stage, drills: &[(&Rule, Drill)]) -> Vec<(String, Outcome)> {
    let next = AtomicUsize::new(0);
    let worker = || {
        let mut done = Vec::new();
        while !INTERRUPTED.load(Ordering::SeqCst) {
            let index = next.fetch_add(1, Ordering::SeqCst);
            let Some((rule, drill)) = drills.get(index) else {
                break;
            };
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                drill_rule(args, stage, index, rule, drill)
            }));
            let outcome = match outcome {
                Ok(Ok(o)) => o,
                Ok(Err(why)) => Outcome::CouldNotRun(why),
                Err(_) => Outcome::CouldNotRun("the drill panicked".into()),
            };
            done.push((rule.uid.clone(), outcome));
        }
        done
    };
    std::thread::scope(|s| {
        let workers: Vec<_> = (0..AT_ONCE.min(drills.len()))
            .map(|_| s.spawn(worker))
            .collect();
        workers
            .into_iter()
            .flat_map(|w| w.join().unwrap_or_default())
            .collect()
    })
}

fn run(args: &Args) -> Result<i32, String> {
    let (read, stage) = stage(args)?;
    let selected: Vec<&Rule> = match &args.base {
        Some(base) => select(&read.rules, &changed_paths(&args.tree, base, &args.head)?),
        None => read.rules.iter().collect(),
    };
    let mut results: Vec<(String, Outcome)> = Vec::new();
    let mut drills = Vec::new();
    for rule in longest_first(selected) {
        let path = format!("{DRILLS}/{}.toml", rule.uid);
        let drill = std::fs::read_to_string(args.tree.join(&path))
            .map_err(|_| format!("the rule has no drill ({path})"))
            .and_then(|c| read_drill(&c).map_err(|e| format!("{path}: {e}")));
        match drill {
            Ok(d) => drills.push((rule, d)),
            Err(why) => results.push((rule.uid.clone(), Outcome::Red(why))),
        }
    }
    results.extend(drill_all(args, &stage, &drills));
    if INTERRUPTED.load(Ordering::SeqCst) {
        return Ok(130);
    }
    results.sort_by(|a, b| a.0.cmp(&b.0));
    let (rc, out) = report(&results);
    print!("{out}");
    Ok(rc)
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

    fn rule(uid: &str, file: &str) -> Rule {
        Rule {
            uid: uid.into(),
            file: file.into(),
            route: "BUS".into(),
            held: Duration::ZERO,
        }
    }

    fn selected(changed: &str) -> Vec<String> {
        let rules = [rule("a", "one.yaml"), rule("b", "two.yaml")];
        select(&rules, &[changed.to_string()])
            .iter()
            .map(|r| r.uid.clone())
            .collect()
    }

    #[test_id(ts3jlfu)]
    #[test]
    fn a_drill_runs_for_a_changed_rule_file_drill_routing_file_or_drill_run_only() {
        assert_eq!(selected(&format!("{ALERTING}/two.yaml")), ["b"]);
        assert_eq!(selected(&format!("{DRILLS}/a.toml")), ["a"]);
        for every in EVERY_RULE {
            assert_eq!(selected(every), ["a", "b"], "{every}");
        }
        assert!(selected("spira/metrics/grafana/dashboards/d.json").is_empty());
        assert!(selected("README.md").is_empty());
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

    #[test_id(tfr9eiw)]
    #[test]
    fn a_rule_that_holds_for_a_while_gets_that_long_past_the_limit_and_starts_first() {
        let points = "contactPoints:
  - name: bus
    receivers: [{ settings: { url: '$__env{BUS}' } }]
policies:
  - receiver: bus
";
        let rules = "groups:
  - rules:
      - uid: quick
        for: 0s
      - uid: slow
        for: 1h5m
";
        let read = read_provisioning(&[
            ("p.yaml".into(), points.into()),
            ("r.yaml".into(), rules.into()),
        ])
        .unwrap();
        let limit = Duration::from_secs(240);
        let limits: Vec<u64> = read
            .rules
            .iter()
            .map(|r| r.limit(limit).as_secs())
            .collect();
        assert_eq!(limits, [240, 4140]);
        let order: Vec<&str> = longest_first(read.rules.iter().collect())
            .iter()
            .map(|r| r.uid.as_str())
            .collect();
        assert_eq!(order, ["slow", "quick"]);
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
    fn hastening_a_rule_file_changes_its_group_intervals_and_nothing_else() {
        let before = "groups:
  - name: g
    interval: 5m
    rules:
      - uid: a
        for: 1m
        data: [{ model: { expr: 'up > 0' } }]
        notification_settings: { group_interval: 5m }
";
        let mut want: Value = serde_yaml::from_str(before).unwrap();
        want["groups"][0]["interval"] = "10s".into();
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
}
