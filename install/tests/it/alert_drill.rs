//! The runbook alert rules' queries and thresholds, read from the provisioned files and run by a
//! real VictoriaMetrics over samples pushed in the shape each emitter pushes them.
//! The store-backed drills are ignored outside a `testenv --tests` run naming them
//! (`SPIRA_VM_IMAGE` overrides the image).

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::panic::AssertUnwindSafe;
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::Value;
use spira_otel::metrics::{MetricsSink, Series};

use crate::metrics_stack::provisioned_rules;

const IMAGE: &str = "docker.io/victoriametrics/victoria-metrics:v1.102.1";
/// The group interval every drilled rule is provisioned with.
pub(crate) const EVERY: u64 = 300;
/// The stall time a rule is drilled at under its own uid; `<uid>@LONG_STALL` is the same rule at this one.
pub(crate) const SHORT_STALL: u64 = 600;
pub(crate) const LONG_STALL: u64 = 7200;
/// The watchdog bound every rule is drilled at.
pub(crate) const WATCHDOG_BOUND: u64 = 240;
/// Far enough apart that no sample set is inside another's longest window.
const SLOT: u64 = 3 * 86400;

struct Vm(String);

impl Drop for Vm {
    fn drop(&mut self) {
        let _ = Command::new("podman").args(["rm", "-f", &self.0]).output();
    }
}

/// `None` when nothing at `addr` answered.
fn http(addr: &str, req: &str) -> Option<String> {
    let mut s = TcpStream::connect(addr).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    s.write_all(req.as_bytes()).ok()?;
    let mut out = String::new();
    let _ = s.read_to_string(&mut out);
    (!out.is_empty()).then_some(out)
}

fn get(addr: &str, path: &str) -> Option<String> {
    http(
        addr,
        &format!("GET {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n"),
    )
}

fn start() -> (Vm, String) {
    assert!(
        std::env::var_os("SPIRA_VM_CONTAINER_TEST").is_some(),
        "needs a container backend: run it through `testenv --tests <name>`"
    );
    let image = std::env::var("SPIRA_VM_IMAGE").unwrap_or_else(|_| IMAGE.into());
    static STARTED: AtomicU32 = AtomicU32::new(0);
    let nth = STARTED.fetch_add(1, Ordering::Relaxed);
    let name = format!("alert-drill-vm-{}-{nth}", std::process::id());
    let out = Command::new("podman")
        .args([
            "run",
            "-d",
            "--rm",
            "--name",
            &name,
            "-p",
            "127.0.0.1::8428",
            &image,
            "-retentionPeriod=5y",
            "-search.latencyOffset=0s",
            "-search.disableCache=true",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let vm = Vm(name.clone());
    let port = Command::new("podman")
        .args(["port", &name, "8428"])
        .output()
        .unwrap();
    let addr = format!(
        "127.0.0.1:{}",
        String::from_utf8_lossy(&port.stdout)
            .trim()
            .rsplit(':')
            .next()
            .unwrap()
    );
    let end = Instant::now() + Duration::from_secs(30);
    // clock-safe: cap on a poll for GET /health to answer OK
    while Instant::now() < end {
        if get(&addr, "/health").is_some_and(|a| a.contains("OK")) {
            // not a path: the store's health URL
            return (vm, addr);
        }
        // clock-safe: cap on a poll for GET /health to answer OK
        std::thread::sleep(Duration::from_millis(200));
    }
    panic!("the store at {addr} never answered /health");
}

type Labels = BTreeMap<String, String>;

fn labels(pairs: &[(&str, &str)]) -> Labels {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

/// What one rule's own file declares of it beside its drill case.
pub(crate) struct Declared {
    pub uid: &'static str,
    /// The labels its bus route groups by, beside folder and title.
    pub group_by: &'static [&'static str],
    pub repeat: &'static str,
    /// A runbook rule has a summary, a runbook and a drill case, and fires only on its condition.
    pub runbook: bool,
}

/// Everything a rule brings that is not its rule, route and drill file: one file in `tests/it/rules/`.
pub(crate) struct RuleCase {
    pub rules: &'static [Declared],
    /// Where the series its rules read are emitted.
    pub emitters: fn() -> Vec<std::path::PathBuf>,
    pub drill: Option<fn(&Drill)>,
}

/// Every file of `tests/it/rules/`, found by directory (build.rs).
pub(crate) mod rules {
    include!(concat!(env!("OUT_DIR"), "/rule_cases.rs"));
}

pub(crate) fn declared() -> impl Iterator<Item = &'static Declared> {
    rules::ALL.iter().flat_map(|c| c.rules)
}

struct Rule {
    query: String,
    above: f64,
    held: u64,
    runbook: String,
    summary: String,
    detail: Option<String>,
    labels: Labels,
    fires_on_no_data: bool,
    fires_on_error: bool,
}

/// The seconds of a `for` that is 0s or a whole number of group intervals.
fn held_for(uid: &str, said: &str) -> u64 {
    let seconds = said
        .split_inclusive(|c: char| c.is_ascii_alphabetic())
        .map(|part| {
            let (n, unit) = part.split_at(part.len() - 1);
            let scale = match unit {
                "s" => 1,
                "m" => 60,
                "h" => 3600,
                _ => return None,
            };
            Some(n.parse::<u64>().ok()? * scale)
        })
        .sum::<Option<u64>>();
    match seconds {
        Some(s) if !said.is_empty() && s % EVERY == 0 => s,
        _ => panic!("{uid}: unmodelled for: {said}"),
    }
}

fn read_rule(uid: &str, rule: &serde_yaml::Value) -> Rule {
    let data = rule["data"].as_sequence().expect(uid);
    let step = |id: &str| {
        &data
            .iter()
            .find(|d| d["refId"].as_str() == Some(id))
            .unwrap_or_else(|| panic!("{uid}: no step {id}"))["model"]
    };
    let condition = step(rule["condition"].as_str().expect(uid));
    assert_eq!(condition["expression"].as_str(), Some("A"), "{uid}");
    let evaluator = &condition["conditions"][0]["evaluator"];
    assert_eq!(evaluator["type"].as_str(), Some("gt"), "{uid}");
    let labels = rule["labels"]
        .as_mapping()
        .into_iter()
        .flatten()
        .map(|(k, v)| (k.as_str().expect(uid).into(), v.as_str().expect(uid).into()))
        .collect();
    let fires_on_no_data = match rule["noDataState"].as_str().expect(uid) {
        "OK" => false,
        "Alerting" => true,
        other => panic!("{uid}: unmodelled noDataState: {other}"),
    };
    Rule {
        labels,
        fires_on_no_data,
        fires_on_error: rule["execErrState"].as_str().expect(uid) != "OK",
        query: step("A")["expr"].as_str().expect(uid).to_string(),
        detail: data
            .iter()
            .find(|d| d["refId"].as_str() == Some("B"))
            .and_then(|d| d["model"]["expr"].as_str())
            .map(str::to_string),
        above: evaluator["params"][0].as_f64().expect(uid),
        held: held_for(uid, rule["for"].as_str().expect(uid)),
        runbook: rule["annotations"]["runbook"]
            .as_str()
            .expect(uid)
            .to_string(),
        summary: rule["annotations"]["summary"]
            .as_str()
            .expect(uid)
            .to_string(),
    }
}

/// The label sets firing when `answer(back)` is the query's series `back` seconds before the
/// judged evaluation, for a rule loaded `loaded_ago` seconds before it: a rule is first evaluated
/// when it loads, so a `for` reaching back past that has not been held.
fn firing(
    rule: &Rule,
    loaded_ago: u64,
    mut answer: impl FnMut(u64) -> Vec<(Labels, f64)>,
) -> BTreeSet<Labels> {
    if rule.held > loaded_ago {
        return BTreeSet::new();
    }
    let mut over = |back| -> BTreeSet<Labels> {
        let series = answer(back);
        if series.is_empty() && rule.fires_on_no_data {
            return BTreeSet::from([rule.labels.clone()]);
        }
        series
            .into_iter()
            .filter(|(_, v)| *v > rule.above)
            .map(|(l, _)| l)
            .collect()
    };
    let mut held = over(0);
    for back in (EVERY..=rule.held).step_by(EVERY as usize) {
        let earlier = over(back);
        held.retain(|l| earlier.contains(l));
    }
    held
}

/// A rule loaded before any evaluation the drill reaches back to.
const LOADED_LONG_AGO: u64 = u64::MAX;

pub(crate) struct Drill {
    addr: String,
    rules: BTreeMap<String, Rule>,
    newest: u64,
    slots: Cell<u64>,
    seq: Cell<u64>,
}

/// One sample set: its samples sit before `at`, the evaluation that judges them.
struct Set<'a> {
    drill: &'a Drill,
    at: u64,
    loaded_ago: u64,
}

impl Drill {
    fn set(&self) -> Set<'_> {
        let n = self.slots.replace(self.slots.get() + 1);
        Set {
            drill: self,
            at: self.newest - n * SLOT,
            loaded_ago: LOADED_LONG_AGO,
        }
    }

    /// The store's whole answer to `query`, or `None` when nothing answered.
    fn ask(&self, query: &str, at: u64) -> Option<String> {
        let body = format!("query={}&time={at}", encode(query));
        http(
            &self.addr,
            &format!(
                "POST /api/v1/query HTTP/1.0\r\nHost: x\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            ),
        )
    }

    /// Whether the rule fires once the store is stopped. Any answer at all is a red.
    fn fires_store_down(&self, uid: &str) -> bool {
        let rule = &self.rules[uid];
        if let Some(answer) = self.ask(&rule.query, self.newest) {
            panic!("{uid}: the store is not stopped, it answered: {answer}");
        }
        rule.fires_on_error
    }

    fn query(&self, query: &str, at: u64) -> Vec<(Labels, f64)> {
        let answer = self
            .ask(query, at)
            .unwrap_or_else(|| panic!("{query}: the store did not answer"));
        let json = answer.split_once("\r\n\r\n").map(|(_, b)| b).unwrap_or("");
        let v: Value = serde_json::from_str(json).unwrap_or_else(|e| panic!("{e}: {answer}"));
        assert_eq!(v["status"], "success", "{query}: {answer}");
        v["data"]["result"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| {
                let labels = s["metric"]
                    .as_object()
                    .unwrap()
                    .iter()
                    .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_string()))
                    .collect();
                (labels, s["value"][1].as_str().unwrap().parse().unwrap())
            })
            .collect()
    }
}

fn encode(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

impl Set<'_> {
    /// The rules were loaded `seconds` before the evaluation that judges this set.
    fn loaded(self, seconds: u64) -> Self {
        Set {
            loaded_ago: seconds,
            ..self
        }
    }

    /// The rule's summary template, unrendered.
    fn summary(&self, uid: &str) -> &str {
        &self.drill.rules[uid].summary
    }

    /// The rule's summary as Grafana renders it for a page raised on missing data: the rule's own
    /// labels and no value for any query.
    fn missing_page(&self, uid: &str) -> String {
        let rule = &self.drill.rules[uid];
        let mut text = String::new();
        let mut rest = rule.summary.as_str();
        while let Some((before, after)) = rest.split_once("{{") {
            let (inside, tail) = after
                .split_once("}}")
                .unwrap_or_else(|| panic!("{uid}: unclosed template: {}", rule.summary));
            text.push_str(before);
            let inside = inside.trim();
            let rendered = match inside.strip_prefix("$labels.") {
                Some(k) => rule.labels.get(k).map_or("[no value]", String::as_str),
                None if inside.starts_with("printf") && inside.contains("$values.") => "%!f(<nil>)",
                None if inside.starts_with("$values.") => "[no value]",
                None => panic!("{uid}: unmodelled template: {inside}"),
            };
            text.push_str(rendered);
            rest = tail;
        }
        text.push_str(rest);
        text
    }

    /// One gauge sample `back` seconds before the evaluation, as a counter or a delta is pushed.
    fn sample(&self, back: u64, name: &str, value: f64, labels: &[(&str, &str)]) {
        let seq = self.drill.seq.replace(self.drill.seq.get() + 1);
        let series = Series {
            name: name.into(),
            value,
            labels: labels
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            at: UNIX_EPOCH
                + Duration::from_secs(self.at - back)
                + Duration::from_millis(seq % 1000),
        };
        MetricsSink::new(Some(&self.drill.addr), "drill", Duration::from_secs(5))
            .try_push_series(&[series])
            .unwrap();
    }

    fn count(&self, times: usize, name: &str, labels: &[(&str, &str)]) {
        for _ in 0..times {
            self.sample(60, name, 1.0, labels);
        }
    }

    fn row(&self, back: u64, family: &str, fields: Vec<(&str, Value)>) {
        let fields: Vec<(String, Value)> = fields
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect();
        let line = tsd::build_row(&tsd::iso_utc(self.at - back), "h1", family, &fields).unwrap();
        tsd::store::push_row(Some(&self.drill.addr), family, &line).unwrap();
    }

    fn session(&self, bead: &str, status: &str) {
        self.session_of("builder", bead, status);
    }

    fn session_of(&self, rune: &str, bead: &str, status: &str) {
        let n = self.drill.seq.replace(self.drill.seq.get() + 1);
        self.row(
            3600,
            "dwarf-session",
            vec![
                ("bead", bead.into()),
                ("rune", rune.into()),
                ("rc", 0.into()),
                ("status", status.into()),
                ("wall_s", (600 + n).into()),
            ],
        );
    }

    fn event(&self, t: &Transition, applied: bool) {
        self.stage("bead", t, t.from, applied);
    }

    /// A transition of `key` in `machine` into `to`, applied or refused.
    fn moved(&self, machine: &str, key: &'static str, to: &'static str, applied: bool) {
        let t = Transition {
            event: "Move",
            refusal: "",
            actor: "drill",
            from: "WORKING",
            key,
        };
        self.stage(machine, &t, to, applied);
    }

    fn stage(&self, machine: &str, t: &Transition, to: &str, applied: bool) {
        let n = self.drill.seq.replace(self.drill.seq.get() + 1);
        self.row(
            600,
            "bead-stage",
            vec![
                ("seq", n.into()),
                ("machine", machine.into()),
                ("key", t.key.into()),
                ("event", t.event.into()),
                ("from_state", t.from.into()),
                ("to_state", to.into()),
                ("applied", applied.into()),
                ("actor", t.actor.into()),
                ("source", "lc".into()),
                ("refusal", t.refusal.into()),
            ],
        );
    }

    /// The rule's summary as its `{{ $labels.x }}` references render on each label set it fires on.
    fn summaries(&self, uid: &str) -> Vec<String> {
        self.fired(uid)
            .into_iter()
            .map(|(labels, _)| {
                labels
                    .iter()
                    .fold(self.drill.rules[uid].summary.clone(), |text, (k, v)| {
                        text.replace(&format!("{{{{ $labels.{k} }}}}"), v)
                    })
            })
            .collect()
    }

    /// The summary of the one label set the rule fires on, its `printf "%.0f" $values.A.Value`
    /// rendered from query A.
    fn aged_page(&self, uid: &str) -> String {
        let rule = &self.drill.rules[uid];
        let fired = self.fired(uid);
        assert_eq!(fired.len(), 1, "{uid}: {fired:?}");
        let (labels, _) = fired.into_iter().next().unwrap();
        let (_, value) = self
            .drill
            .query(&rule.query, self.at)
            .into_iter()
            .find(|(l, _)| *l == labels)
            .unwrap_or_else(|| panic!("{uid}: query A does not answer {labels:?}"));
        rule.summary.replace(
            "{{ printf \"%.0f\" $values.A.Value }}",
            &format!("{value:.0}"),
        )
    }

    /// The summary of each firing label set, rendered the way Grafana does: `$labels` from the
    /// alert's own, `$values.A.Value` from query A (as `toTime` or `printf "%.1f"`), `$values.B.Labels` from the newest series of
    /// query B that carries the alert's labels, and `toTime` as a UTC time.
    fn detailed_summaries(&self, uid: &str) -> Vec<String> {
        let rule = &self.drill.rules[uid];
        let detail = rule.detail.as_deref().expect("a rule with a query B");
        let deadlines = self.drill.query(&rule.query, self.at);
        let details = self.drill.query(detail, self.at);
        let utc = |epoch: &str| {
            let at = tsd::iso_utc(epoch.parse::<f64>().unwrap() as u64);
            format!("{} +0000 UTC", at.replace('T', " ").trim_end_matches('Z'))
        };
        self.fired(uid)
            .into_iter()
            .map(|(labels, _)| {
                let mut text = rule.summary.clone();
                let value = deadlines
                    .iter()
                    .find(|(l, _)| *l == labels)
                    .map(|(_, v)| v.to_string())
                    .expect("query A answers the firing label set");
                text = text.replace("{{ $values.A.Value | toTime }}", &utc(&value));
                text = text.replace(
                    "{{ printf \"%.1f\" $values.A.Value }}",
                    &format!("{:.1}", value.parse::<f64>().unwrap()),
                );
                if let Some(opened) = labels.get("opened_at") {
                    text = text.replace("{{ $labels.opened_at | toTime }}", &utc(opened));
                }
                let matching: Vec<&Labels> = details
                    .iter()
                    .map(|(l, _)| l)
                    .filter(|l| labels.iter().all(|(k, v)| l.get(k) == Some(v)))
                    .collect();
                assert_eq!(matching.len(), 1, "{uid}: one detail for {labels:?}");
                for (k, v) in matching[0] {
                    text = text.replace(&format!("{{{{ $values.B.Labels.{k} }}}}"), v);
                }
                for (k, v) in &labels {
                    text = text.replace(&format!("{{{{ $labels.{k} }}}}"), v);
                }
                assert!(!text.contains("{{"), "{uid}: unrendered: {text}");
                text
            })
            .collect()
    }

    fn refused(&self, times: usize, t: &Transition) {
        for _ in 0..times {
            self.event(t, false);
        }
    }

    /// `total` requests of which `over` passed the answer limit, as one push interval's deltas.
    fn requests(&self, total: u32, over: u32, verb: &str, caller: &str, task: &str) {
        self.requests_at(60, total, over, verb, caller, task);
    }

    fn requests_at(&self, back: u64, total: u32, over: u32, verb: &str, caller: &str, task: &str) {
        let labels = [("verb", verb), ("caller", caller), ("task", task)];
        self.sample(back, "spira_lc_requests", total.into(), &labels);
        self.sample(back, "spira_lc_requests_over", over.into(), &labels);
    }

    /// The same push in every evaluation interval of the last 30 minutes, so each 15-minute
    /// window an evaluation reads in the last 15 minutes holds this share.
    fn sustained(&self, total: u32, over: u32, verb: &str, caller: &str, task: &str) {
        for back in (60..1800).step_by(EVERY as usize) {
            self.requests_at(back, total, over, verb, caller, task);
        }
    }

    /// The label sets the rule fires on, each with the runbook its annotation renders to.
    fn fired(&self, uid: &str) -> BTreeSet<(Labels, String)> {
        let get = get(&self.drill.addr, "/internal/force_flush"); // not a path: the store's flush URL
        assert!(get.as_ref().is_some_and(|a| a.contains(" 200 ")), "{get:?}");
        let rule = &self.drill.rules[uid];
        let held = firing(rule, self.loaded_ago, |back| {
            self.drill.query(&rule.query, self.at - back)
        });
        held.into_iter()
            .map(|mut l| {
                let set = l.remove("runbook");
                let runbook = if rule.runbook == sop::alert_runbooks::BY_LABEL {
                    set.unwrap_or_else(|| panic!("{uid}: {l:?} names no runbook"))
                } else {
                    rule.runbook.clone()
                };
                (l, runbook)
            })
            .collect()
    }

    fn fires(&self, uid: &str, label_set: &[(&str, &str)], runbook: &str) {
        let expected = BTreeSet::from([(labels(label_set), runbook.to_string())]);
        assert_eq!(self.fired(uid), expected, "{uid}");
    }

    fn quiet(&self, uid: &str, why: &str) {
        assert_eq!(self.fired(uid), BTreeSet::new(), "{uid}: {why}");
    }
}

#[derive(Clone, Copy)]
struct Transition {
    event: &'static str,
    refusal: &'static str,
    actor: &'static str,
    from: &'static str,
    key: &'static str,
}

/// A drill over `rules` on a store of its own.
fn drill(rules: BTreeMap<String, Rule>) -> (Vm, Drill) {
    let (vm, addr) = start();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let drill = Drill {
        addr,
        rules,
        newest: (now - SLOT) / EVERY * EVERY,
        slots: Cell::new(0),
        seq: Cell::new(0),
    };
    (vm, drill)
}

const PLANTED: &str = "spira_drill_planted";
const LIVENESS: &str = r#"{ spira_liveness: "true" }"#;

/// A rule firing while `PLANTED` has a sample over zero in the minute before an evaluation.
fn planted(uid: &str, held: &str, no_data: &str, error: &str, labels: &str) -> Rule {
    let yaml = format!(
        r#"
uid: {uid}
condition: C
for: {held}
noDataState: {no_data}
execErrState: {error}
labels: {labels}
annotations: {{ runbook: sop-planted, summary: planted }}
data:
  - refId: A
    model: {{ expr: "sum(last_over_time({PLANTED}[1m]))" }}
  - refId: C
    model: {{ expression: A, conditions: [{{ evaluator: {{ type: gt, params: [0] }} }}] }}
"#
    );
    read_rule(uid, &serde_yaml::from_str(&yaml).unwrap())
}

/// Puts `PLANTED` over the bound at the judged evaluation and the `evaluations - 1` before it.
fn hold(set: &Set, evaluations: u64) {
    for n in 0..evaluations {
        set.sample(n * EVERY + 10, PLANTED, 1.0, &[]);
    }
}

#[test_id(tmcumkn)]
#[test]
fn the_drill_reads_a_rules_for_and_states_and_judges_its_series_without_a_store() {
    for (said, seconds) in [
        ("0s", 0),
        ("5m", 300),
        ("10m", 600),
        ("1h", 3600),
        ("1h30m", 5400),
    ] {
        assert_eq!(held_for("r", said), seconds, "{said}");
    }

    let over = |_| vec![(Labels::new(), 1.0)];
    let rule = planted("held", "10m", "OK", "OK", "{}");
    assert_eq!(
        firing(&rule, LOADED_LONG_AGO, over),
        BTreeSet::from([Labels::new()])
    );
    let gap = firing(&rule, LOADED_LONG_AGO, |back| {
        if back == 2 * EVERY {
            vec![]
        } else {
            over(back)
        }
    });
    assert_eq!(gap, BTreeSet::new(), "one evaluation short of the for");

    let live = planted("live", "10m", "Alerting", "OK", LIVENESS);
    assert_eq!(
        firing(&live, LOADED_LONG_AGO, |_| vec![]),
        BTreeSet::from([labels(&[("spira_liveness", "true")])])
    );
    assert_eq!(
        firing(&rule, LOADED_LONG_AGO, |_| vec![]),
        BTreeSet::new(),
        "no data is OK"
    );

    let loaded = |seconds| firing(&live, seconds, |_| vec![]);
    assert_eq!(
        loaded(0),
        BTreeSet::new(),
        "the first evaluation after loading"
    );
    assert_eq!(
        loaded(EVERY),
        BTreeSet::new(),
        "one evaluation short of the for"
    );
    assert_eq!(
        loaded(2 * EVERY).len(),
        1,
        "the for has been held since loading"
    );

    assert!(!live.fires_on_error && !rule.fires_on_error);
    for state in ["Error", "Alerting"] {
        assert!(
            planted(state, "0s", "OK", state, "{}").fires_on_error,
            "{state}"
        );
    }
}

#[test_id(tbbisg0)]
#[test]
#[ignore = "needs nested containers"]
fn the_drill_holds_a_condition_over_every_evaluation_in_any_for() {
    let cases = [("10m", 3), ("30m", 7), ("1h", 13)];
    let rules = cases
        .iter()
        .map(|(f, _)| (f.to_string(), planted(f, f, "OK", "OK", "{}")))
        .collect();
    let (_vm, drill) = drill(rules);
    for (held, evaluations) in cases {
        let set = drill.set();
        hold(&set, evaluations - 1);
        set.quiet(held, "one evaluation short of the for");
        let set = drill.set();
        hold(&set, evaluations);
        set.fires(held, &[], "sop-planted");
    }
}

#[test_id(tl5c8e0)]
#[test]
#[should_panic(expected = "seven: unmodelled for: 7m")]
fn the_drill_refuses_a_for_that_is_not_a_whole_number_of_evaluations() {
    planted("seven", "7m", "OK", "OK", "{}");
}

#[test_id(tyahcat)]
#[test]
#[ignore = "needs nested containers"]
fn the_drill_fires_a_liveness_rule_whose_query_has_no_series() {
    let rules = [
        ("live", planted("live", "0s", "Alerting", "OK", LIVENESS)),
        ("held", planted("held", "10m", "Alerting", "OK", LIVENESS)),
        ("plain", planted("plain", "0s", "OK", "OK", "{}")),
    ];
    let rules = rules.map(|(uid, r)| (uid.to_string(), r)).into();
    let (_vm, drill) = drill(rules);
    let set = drill.set();
    set.fires("live", &[("spira_liveness", "true")], "sop-planted");
    set.fires("held", &[("spira_liveness", "true")], "sop-planted");
    set.quiet(
        "plain",
        "no data is not alerting without noDataState: Alerting",
    );

    let set = drill.set();
    set.sample(EVERY + 10, PLANTED, 0.0, &[]);
    set.quiet("held", "a series answered inside the for");
}

#[test_id(t1lea6f)]
#[test]
#[ignore = "needs nested containers"]
fn the_drill_judges_a_stopped_store_by_exec_err_state() {
    let rules = [
        ("ok", planted("ok", "0s", "OK", "OK", "{}")),
        ("error", planted("error", "0s", "OK", "Error", "{}")),
        (
            "alerting",
            planted("alerting", "0s", "OK", "Alerting", "{}"),
        ),
        ("live", planted("live", "0s", "Alerting", "OK", LIVENESS)),
    ];
    let rules = rules.map(|(uid, r)| (uid.to_string(), r)).into();
    let (vm, drill) = drill(rules);
    let answered = std::panic::catch_unwind(AssertUnwindSafe(|| drill.fires_store_down("error")));
    assert!(
        answered.is_err(),
        "an empty answer was read as a stopped store"
    );

    drop(vm);
    assert!(!drill.fires_store_down("ok"));
    assert!(drill.fires_store_down("error"));
    assert!(drill.fires_store_down("alerting"));
    assert!(
        !drill.fires_store_down("live"),
        "a failed query is not missing data"
    );
}

#[test_id(tefoybh)]
#[test]
#[ignore = "needs nested containers"]
fn each_runbook_rule_fires_on_its_condition_with_its_runbook_and_not_otherwise() {
    let provisioned = provisioned_rules();
    let at = |rule: &serde_yaml::Value, secs: u64| -> serde_yaml::Value {
        let bounds = alert_routes::Bounds::read(|key| {
            Ok(match key {
                alert_routes::STALL_KEY => secs,
                alert_routes::WATCHDOG_KEY => WATCHDOG_BOUND,
                // Off their defaults, so a rule holding a literal fails its drill.
                alert_routes::CUT_KEY => 2000,
                alert_routes::PR_KEY => 700,
                alert_routes::ROUNDS_KEY => 2,
                alert_routes::GAVE_WAY_KEY => 3,
                other => return Err(format!("{other} has no drill value")),
            })
        })
        .unwrap();
        let text = alert_routes::with_bounds(&serde_yaml::to_string(rule).unwrap(), bounds);
        serde_yaml::from_str(&text).unwrap()
    };
    let rules = declared()
        .filter(|r| r.runbook)
        .flat_map(|r| {
            let rule = provisioned
                .get(r.uid)
                .unwrap_or_else(|| panic!("no rule {}", r.uid));
            let mut read = vec![(r.uid.to_string(), read_rule(r.uid, &at(rule, SHORT_STALL)))];
            if serde_yaml::to_string(rule)
                .unwrap()
                .contains(alert_routes::STALL_KEY)
            {
                let long = read_rule(r.uid, &at(rule, LONG_STALL));
                read.push((format!("{}@{LONG_STALL}", r.uid), long));
            }
            read
        })
        .collect();
    let (vm, drill) = drill(rules);
    for run in rules::ALL.iter().filter_map(|c| c.drill) {
        run(&drill);
    }
    // Last: every case above needs the store.
    drop(vm);
    for r in declared().filter(|r| r.runbook) {
        assert_eq!(
            drill.fires_store_down(r.uid),
            r.uid == "spira-metrics-store-unreachable",
            "{}",
            r.uid
        );
    }
}
