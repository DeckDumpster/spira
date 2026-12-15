//! The runbook alert rules' queries and thresholds, read from the provisioned files and run by a
//! real VictoriaMetrics over samples pushed in the shape each emitter pushes them.
//! Skips unless `SPIRA_VM_CONTAINER_TEST` is set (`SPIRA_VM_IMAGE` overrides the image).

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

use crate::metrics_stack::{provisioned_rules, RUNBOOK_RULES};

const IMAGE: &str = "docker.io/victoriametrics/victoria-metrics:v1.102.1";
/// The group interval every drilled rule is provisioned with.
const EVERY: u64 = 300;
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

fn start() -> Option<(Vm, String)> {
    std::env::var_os("SPIRA_VM_CONTAINER_TEST")?;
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
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let vm = Vm(name.clone());
    let port = Command::new("podman")
        .args(["port", &name, "8428"])
        .output()
        .ok()?;
    let addr = format!(
        "127.0.0.1:{}",
        String::from_utf8_lossy(&port.stdout)
            .trim()
            .rsplit(':')
            .next()?
    );
    let end = Instant::now() + Duration::from_secs(30);
    // clock-safe: cap on a poll for GET /health to answer OK
    while Instant::now() < end {
        if get(&addr, "/health").is_some_and(|a| a.contains("OK")) {
            // not a path: the store's health URL
            return Some((vm, addr));
        }
        // clock-safe: cap on a poll for GET /health to answer OK
        std::thread::sleep(Duration::from_millis(200));
    }
    None
}

type Labels = BTreeMap<String, String>;

fn labels(pairs: &[(&str, &str)]) -> Labels {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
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
/// judged evaluation.
fn firing(rule: &Rule, mut answer: impl FnMut(u64) -> Vec<(Labels, f64)>) -> BTreeSet<Labels> {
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

struct Drill {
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
}

impl Drill {
    fn set(&self) -> Set<'_> {
        let n = self.slots.replace(self.slots.get() + 1);
        Set {
            drill: self,
            at: self.newest - n * SLOT,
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

    /// The summary of each firing label set, rendered the way Grafana does: `$labels` from the
    /// alert's own, `$values.A.Value` from query A, `$values.B.Labels` from the newest series of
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
                    "{{ $labels.opened_at | toTime }}",
                    &utc(&labels["opened_at"]),
                );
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
        let held = firing(rule, |back| self.drill.query(&rule.query, self.at - back));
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

fn release_runs(d: &Drill) {
    for (uid, operation, other, runbook) in [
        (
            "spira-release-activate-failed",
            "activate",
            "verify",
            "sop-cockpit-prod-activate-invalidargument",
        ),
        (
            "spira-release-verify-failed",
            "verify",
            "activate",
            "sop-deploy-fault-duplicate-watcher-row",
        ),
    ] {
        let run = |operation, outcome| {
            vec![
                ("component", "release"),
                ("operation", operation),
                ("outcome", outcome),
            ]
        };
        let failed = [run(operation, "error"), vec![("error_class", "exit_1")]].concat();
        let set = d.set();
        set.count(1, "spira_component_invocations", &failed);
        set.fires(uid, &[("error_class", "exit_1")], runbook);

        let set = d.set();
        set.count(3, "spira_component_invocations", &run(operation, "ok"));
        set.count(3, "spira_component_invocations", &run(other, "error"));
        set.sample(1200, "spira_component_invocations", 1.0, &failed);
        set.quiet(uid, "ok runs, the other operation and an old failure");
    }
}

fn bead_store(d: &Drill) {
    const BURST: &str = "spira-bead-store-error-burst";
    const ALL: &str = "spira-bead-store-all-failing";
    let calls = |set: &Set, back, times: usize, outcome| {
        for _ in 0..times {
            let labels = [("verb", "show"), ("outcome", outcome)];
            set.sample(back, "spira_bead_store_calls", 1.0, &labels);
        }
    };

    let mixed = d.set();
    for back in [60, 360] {
        calls(&mixed, back, 10, "error");
        calls(&mixed, back, 1, "ok");
    }
    mixed.fires(BURST, &[], "sop-dolt-client-drop-bursts");
    mixed.quiet(ALL, "some calls succeed");

    let all = d.set();
    for back in [60, 360] {
        calls(&all, back, 12, "error");
    }
    all.fires(ALL, &[], "sop-dolt-groupby-leak-blocks-shutdown");
    all.quiet(BURST, "no call succeeds");

    let few = d.set();
    calls(&few, 60, 9, "error");
    calls(&few, 60, 1, "ok");
    few.quiet(BURST, "nine errors");

    let brief = d.set();
    calls(&brief, 60, 3, "error");
    calls(&brief, 360, 1, "ok");
    brief.quiet(ALL, "all failing for one evaluation only");
}

fn builder_sessions(d: &Drill) {
    const TIMEOUT: &str = "spira-builder-sessions-timing-out";
    const NO_SUBMIT: &str = "spira-builder-sessions-not-submitting";

    let set = d.set();
    set.session("sp-a", "timeout");
    set.session("sp-a", "timeout");
    set.session("sp-a", "released");
    set.fires(
        TIMEOUT,
        &[("bead", "sp-a")],
        "sop-oversized-task-wall-stall",
    );
    set.quiet(NO_SUBMIT, "a bead that timed out twice is the other rule's");

    let set = d.set();
    set.session("sp-b", "timeout");
    set.session("sp-b", "released");
    set.session("sp-b", "released");
    set.fires(
        NO_SUBMIT,
        &[("bead", "sp-b"), ("rune", "builder")],
        "sop-escalation-staleness-wall-burn",
    );
    set.quiet(TIMEOUT, "one timeout");

    let set = d.set();
    for bead in ["sp-c", "sp-d"] {
        set.session(bead, "timeout");
        set.session(bead, "released");
    }
    set.quiet(TIMEOUT, "one timeout on each of two beads");
    set.quiet(NO_SUBMIT, "two sessions each");

    for done in ["submitted", "closed"] {
        let set = d.set();
        set.session("sp-e", "released");
        set.session("sp-e", "released");
        set.session("sp-e", done);
        set.quiet(NO_SUBMIT, done);
    }

    let five_steward_sessions = |set: &Set| {
        for _ in 0..5 {
            set.session_of("steward", "sp-f", "released");
        }
    };
    for terminal in ["LANDED", "SUPERSEDED", "DROPPED", "DONE"] {
        let set = d.set();
        five_steward_sessions(&set);
        set.moved("bead", "sp-f", terminal, true);
        set.quiet(NO_SUBMIT, terminal);
    }

    let set = d.set();
    five_steward_sessions(&set);
    set.moved("bead", "sp-f", "DROPPED", false);
    set.moved("bead", "sp-f", "REWORK", true);
    set.moved("bead", "sp-other", "DROPPED", true);
    set.moved("batch", "sp-f", "LANDED", true);
    set.fires(
        NO_SUBMIT,
        &[("bead", "sp-f"), ("rune", "steward")],
        "sop-escalation-staleness-wall-burn",
    );
    let summaries = set.summaries(NO_SUBMIT);
    assert!(
        summaries[0].starts_with("sp-f has had ") && summaries[0].contains(" steward sessions "),
        "{summaries:?}"
    );

    let set = d.set();
    for _ in 0..3 {
        set.session("sp-g", "released");
    }
    set.fires(
        NO_SUBMIT,
        &[("bead", "sp-g"), ("rune", "builder")],
        "sop-escalation-staleness-wall-burn",
    );

    let set = d.set();
    for rune in ["builder", "steward"] {
        set.session_of(rune, "sp-h", "released");
        set.session_of(rune, "sp-h", "released");
    }
    set.quiet(NO_SUBMIT, "two sessions of each rune");
}

fn unit_and_landing(d: &Drill) {
    const UNIT: &str = "spira-prod-unit-timed-out";
    let runs = |set: &Set, unit, result| {
        set.count(1, "spira_unit_runs", &[("unit", unit), ("result", result)])
    };
    let set = d.set();
    runs(&set, "spira-landing-pass-prod.service", "timeout");
    set.fires(
        UNIT,
        &[("unit", "spira-landing-pass-prod.service")],
        "sop-fenced-unit-timeout-host-contention",
    );
    let set = d.set();
    runs(&set, "spira-landing-pass-prod.service", "success");
    runs(&set, "spira-landing-pass-test.service", "timeout");
    set.quiet(UNIT, "a success, and another instance's timeout");

    const SLOW: &str = "spira-landing-pass-slow";
    let took = |set: &Set, operation, seconds| {
        let labels = [
            ("component", "landing-pass"),
            ("operation", operation),
            ("outcome", "ok"),
        ];
        set.sample(60, "spira_component_duration_seconds", seconds, &labels)
    };
    let set = d.set();
    took(&set, "land", 1801.0);
    set.fires(SLOW, &[], "sop-landing-pass-rebase-survivors-on2");
    let set = d.set();
    took(&set, "land", 1799.0);
    took(&set, "pass", 4000.0);
    set.quiet(SLOW, "a land under the bound, and another operation");
}

fn timer_unarmed(d: &Drill) {
    const UID: &str = "spira-timer-unarmed";
    let unit = [("unit", "spira-watchdog-prod.timer")];
    // `next` pushed once before each of the latest `evaluations`, the newest `ago` evaluations old.
    let pushed = |set: &Set, ago: u64, evaluations: u64, next: f64| {
        for n in ago..ago + evaluations {
            set.sample(n * EVERY + 10, "spira_timer_next_elapse_at", next, &unit);
        }
    };
    // The evaluations at 0, 5, … 60 minutes back.
    const HOUR: u64 = 13;

    let set = d.set();
    pushed(&set, 0, HOUR, 0.0);
    set.fires(UID, &unit, "sop-timer-onactivesec-rearm");

    let set = d.set();
    pushed(&set, 0, HOUR - 1, 0.0);
    set.quiet(UID, "one evaluation short of an hour");

    let set = d.set();
    pushed(&set, 0, HOUR, (set.at + 60) as f64);
    set.quiet(UID, "a real next elapse");

    let set = d.set();
    pushed(&set, 4, HOUR, 0.0);
    set.quiet(UID, "a timer no longer reported");
}

fn lifecycle_refusals(d: &Drill) {
    const UID: &str = "spira-lifecycle-refusal-repeats";
    let t = |event, refusal, actor, from, key| Transition {
        event,
        refusal,
        actor,
        from,
        key,
    };
    // (driven transition, the label sets' fields beside event and refusal, runbook)
    type Case = (Transition, &'static [&'static str], &'static str);
    let mut cases: Vec<Case> = vec![
        (
            t(
                "ContentOnBase",
                "Terminal",
                "landing-pass",
                "LANDED",
                "sp-a",
            ),
            &["actor", "from_state"],
            "sop-refused-contentonbase-from-landed",
        ),
        (
            t(
                "Supersede",
                "Terminal",
                "supersede-duty",
                "SUPERSEDED",
                "sp-a",
            ),
            &["actor", "from_state"],
            "sop-supersede-duty-terminal-refusal",
        ),
    ];
    for actor in ["queue", "queue.sh", "reconcile"] {
        cases.push((
            t("Delivered", "Terminal", actor, "LANDED", "sp-a"),
            &["from_state"],
            "sop-refused-delivered-from-landed",
        ));
    }
    cases.push((
        t("GatePass", "TipMismatch", "gate", "SUBMITTED", "sp-a"),
        &["from_state", "key"],
        "sop-refused-gatepass-tipmismatch",
    ));
    cases.push((
        t("StackOn", "StackStale", "dwarf-x", "WORKING", "sp-a"),
        &["from_state", "key"],
        "sop-refused-stackon-stackstale",
    ));
    cases.push((
        t(
            "Release",
            "IllegalTransition",
            "reconciler",
            "REWORK",
            "sp-a",
        ),
        &["from_state"],
        "sop-refused-release-from-rework",
    ));
    // The rows that name no from_state, each from two of them.
    for from in ["SUBMITTED", "LANDED"] {
        cases.push((
            t("ContentOnBase", "AwaitingReply", "hel", from, "sp-a"),
            &["actor"],
            "sop-refused-contentonbase-awaiting-reply",
        ));
        cases.push((
            t("Supersede", "AwaitingReply", "supersede-duty", from, "sp-a"),
            &["actor", "key"],
            "sop-supersede-duty-awaiting-reply",
        ));
        cases.push((
            t("Hold", "Terminal", "dwarf-x", from, "sp-a"),
            &["key"],
            "sop-refused-hold-dropped-by-dwarf",
        ));
        cases.push((
            t("Unhold", "Terminal", "reconciler", from, "sp-a"),
            &["actor"],
            "sop-reconciler-unhold-terminal",
        ));
    }
    for (driven, fields, runbook) in &cases {
        let set = d.set();
        set.refused(3, driven);
        let mut expected = vec![("event", driven.event), ("refusal", driven.refusal)];
        expected.extend(fields.iter().map(|&f| {
            let value = match f {
                "actor" => driven.actor,
                "from_state" => driven.from,
                _ => driven.key,
            };
            (f, value)
        }));
        set.fires(UID, &expected, runbook);
    }

    let set = d.set();
    for key in ["sp-a", "sp-b", "sp-c"] {
        set.refused(1, &t("GatePass", "TipMismatch", "gate", "SUBMITTED", key));
    }
    set.quiet(UID, "one refusal on each of three beads");

    let set = d.set();
    let twice = t("Unhold", "Terminal", "reconciler", "LANDED", "sp-a");
    set.refused(2, &twice);
    for _ in 0..3 {
        set.event(&twice, true);
    }
    set.quiet(UID, "two refusals, and applied transitions");

    let outside = [
        t("Close", "Terminal", "probe", "LANDED", "sp-a"),
        t(
            "ContentOnBase",
            "Terminal",
            "landing-pass",
            "CLOSED",
            "sp-a",
        ),
        t("Delivered", "Terminal", "queue", "CLOSED", "sp-a"),
        t("GatePass", "TipMismatch", "gate", "WORKING", "sp-a"),
        t("StackOn", "StackStale", "dwarf-x", "SUBMITTED", "sp-a"),
        t("Supersede", "Terminal", "supersede-duty", "CLOSED", "sp-a"),
        t(
            "Release",
            "IllegalTransition",
            "reconciler",
            "WORKING",
            "sp-a",
        ),
    ];
    for refused in &outside {
        let set = d.set();
        set.refused(3, refused);
        set.quiet(
            UID,
            &format!(
                "{} {} from {}",
                refused.event, refused.refusal, refused.from
            ),
        );
    }
}

fn store_requests(d: &Drill) {
    const UID: &str = "spira-lc-requests-over-limit";
    const MOSTLY: &str = "spira-lc-requests-mostly-over-limit";
    const VERBS: &str = "sop-slow-query-lc-request-verbs";
    for (verb, caller, runbook) in [
        ("reconciler-row", "dwarf", "pre-work-stall-writes"),
        ("publish-readiness", "gate", "pre-work-stall-writes"),
        (
            "content",
            "spira-runtime",
            "request-cut-content-create-io-copy",
        ),
        ("content", "dwarf", "request-cut-content-note"),
        ("journal", "gate", "request-cut-journal-after-activation"),
        ("dwell", "gate", "request-cut-journal-after-activation"),
        ("mend-watch", "gate", "request-cut-mend-watch"),
        ("plan", "gate", "request-cut-plan-lane"),
        ("publish-section", "gate", "request-cut-publish-section"),
        ("ship-status", "gate", "request-cut-ship-status"),
        ("work", "work", "request-work-broker"),
    ] {
        let set = d.set();
        // Two tasks, neither enough alone: a named row counts across tasks.
        set.requests(5, 3, verb, caller, "t1");
        set.requests(5, 2, verb, caller, "t2");
        set.fires(
            UID,
            &[("verb", verb), ("caller", caller)],
            &format!("sop-slow-query-{runbook}"),
        );
        let set = d.set();
        set.sustained(8, 8, verb, caller, "t1");
        set.quiet(MOSTLY, "a verb and caller with a runbook of its own");
    }
    for (verb, caller) in [("show", "dwarf"), ("content", "gate"), ("work", "gate")] {
        let set = d.set();
        set.sustained(8, 5, verb, caller, "t1");
        set.fires(
            MOSTLY,
            &[("verb", verb), ("caller", caller), ("task", "t1")],
            VERBS,
        );
        set.quiet(UID, "a verb and caller with no runbook of its own");
    }

    let set = d.set();
    // One call a push: 3 of 3 in each 15-minute window.
    set.sustained(1, 1, "show", "dwarf", "t1");
    set.fires(
        MOSTLY,
        &[("verb", "show"), ("caller", "dwarf"), ("task", "t1")],
        VERBS,
    );

    let set = d.set();
    set.requests(8, 7, "reconcile-content", "source-disk", "-");
    set.quiet(UID, "a burst of a verb with no runbook of its own");
    set.quiet(MOSTLY, "cut calls of no task");
    // One case per branch of the rule's query, each of which excludes the no-task labels itself.
    for (verb, caller) in [
        ("reconcile-content", "source-disk"),
        ("content", "gate"),
        ("work", "gate"),
    ] {
        for task in ["-", ""] {
            let set = d.set();
            set.sustained(8, 7, verb, caller, task);
            set.quiet(MOSTLY, "calls of no task, mostly cut for 15 minutes");
        }
    }
    let set = d.set();
    for (back, total, over) in [(60, 3, 3), (360, 3, 2), (660, 2, 2)] {
        set.requests_at(back, total, over, "reconcile-content", "source-disk", "t1");
    }
    set.quiet(UID, "a burst of a verb with no runbook of its own");
    set.quiet(MOSTLY, "mostly cut in one 15-minute window only");
    let set = d.set();
    set.sustained(10, 5, "show", "dwarf", "t1");
    set.quiet(MOSTLY, "exactly half over the limit");

    let set = d.set();
    set.requests(4, 4, "plan", "gate", "t1");
    set.quiet(UID, "four over the limit");
    let set = d.set();
    set.requests(11, 5, "plan", "gate", "t1");
    set.quiet(UID, "under half over the limit");
    let set = d.set();
    for task in ["t1", "t2", "t3", "t4", "t5"] {
        set.requests(1, 1, "show", "dwarf", task);
    }
    set.quiet(UID, "one over-limit request for each of five tasks");
    set.quiet(MOSTLY, "one over-limit request for each of five tasks");
}

fn config_resolve(d: &Drill) {
    const UID: &str = "spira-config-resolve-failed";
    let labels = [("component", "spira-config"), ("operation", "get")];
    let set = d.set();
    set.count(1, "spira_config_resolve_failures", &labels);
    set.fires(UID, &labels, "sop-toml-gate-basic-string-breaks-config");
    let set = d.set();
    set.sample(1200, "spira_config_resolve_failures", 1.0, &labels);
    set.quiet(UID, "an old failure");
}

fn unit_drift(d: &Drill) {
    const UID: &str = "spira-unit-drift";
    let held = |set: &Set, evaluations: u64| {
        for n in 0..evaluations {
            set.sample(n * EVERY + 10, "spira_unit_drift_unshipped", 1.0, &[]);
        }
    };
    let set = d.set();
    held(&set, 7);
    set.fires(UID, &[], "sop-unit-drift-deliberate-local-units");
    let set = d.set();
    held(&set, 6);
    set.quiet(UID, "one evaluation short of 30 minutes");
}

/// The store rule fires only on an evaluation error, so a store that answers leaves it quiet.
fn metrics_store(d: &Drill) {
    d.set()
        .quiet("spira-metrics-store-unreachable", "the store answers");
}

/// What the store pushes for one overdue owed duty: its deadline under the labels that never
/// change, and its detail under those and what does.
fn owed_duty(set: &Set, back: u64, id: &str, text: &str, waited_on: &str) {
    const DEADLINE: &str = "1797600000";
    let identity = [("id", id), ("owner", "concierge"), ("opened_at", OPENED_AT)];
    set.sample(
        back,
        "spira_owed_duty_overdue_deadline_seconds",
        DEADLINE.parse().unwrap(),
        &identity,
    );
    let detail = [
        identity.to_vec(),
        vec![
            ("text", text),
            ("condition", "items-landed=sp-a,sp-b"),
            ("waited_on", waited_on),
        ],
    ]
    .concat();
    set.sample(back, "spira_owed_duty_overdue_detail", 1.0, &detail);
}

const OPENED_AT: &str = "1797000000";

fn owed_duties(d: &Drill) {
    const UID: &str = "spira-owed-duty-overdue";
    const RUNBOOK: &str = "sop-owed-duty-overdue-do-it-or-ask-him";
    let key = |id| [("id", id), ("owner", "concierge"), ("opened_at", OPENED_AT)];
    let before = "sp-a=WORKING,sp-b=LANDED";
    let after = "sp-a=SUBMITTED,sp-b=LANDED";

    let one = d.set();
    owed_duty(&one, 60, "du-1", "re-cut stage 2", before);
    one.fires(UID, &key("du-1"), RUNBOOK);
    let said = one.detailed_summaries(UID);
    assert_eq!(said.len(), 1);
    for part in [
        "du-1",
        "re-cut stage 2",
        "items-landed=sp-a,sp-b",
        before,
        "owed since 2026-12-11 14:40:00 +0000 UTC",
        "its deadline 2026-12-18 13:20:00 +0000 UTC",
    ] {
        assert!(said[0].contains(part), "{part} not in {}", said[0]);
    }

    let two = d.set();
    owed_duty(&two, 60, "du-1", "a", before);
    owed_duty(&two, 60, "du-2", "b", before);
    assert_eq!(
        two.fired(UID)
            .into_iter()
            .map(|(l, _)| l)
            .collect::<BTreeSet<_>>(),
        BTreeSet::from([labels(&key("du-1")), labels(&key("du-2"))])
    );

    d.set().quiet(UID, "no overdue owed duty is pushed");

    let moved = d.set();
    owed_duty(&moved, 360, "du-1", "re-cut stage 2", before);
    owed_duty(&moved, 60, "du-1", "re-cut stage 2", after);
    moved.fires(UID, &key("du-1"), RUNBOOK);
    let said = moved.detailed_summaries(UID);
    assert_eq!(said.len(), 1);
    assert!(
        said[0].contains(after) && !said[0].contains(before),
        "{}",
        said[0]
    );

    let reworded = d.set();
    owed_duty(&reworded, 360, "du-1", "re-cut stage 2", before);
    owed_duty(&reworded, 60, "du-1", "re-cut stage 3", before);
    reworded.fires(UID, &key("du-1"), RUNBOOK);
    let said = reworded.detailed_summaries(UID);
    assert_eq!(said.len(), 1);
    assert!(
        said[0].contains("re-cut stage 3") && !said[0].contains("stage 2"),
        "{}",
        said[0]
    );
}

const LOCK_HELD: &str = "spira-queue-lock-held-long";

fn queue_lock(d: &Drill) {
    const SERIES: &str = "spira_queue_lock_taken_at";
    let labels = [("repo", "spira"), ("verb", "land-local")];
    // `(seconds before the evaluation, seconds before it the lock was taken or None for a 0)`
    let pushed = |pushes: &[(u64, Option<u64>)]| {
        let set = d.set();
        for &(back, taken) in pushes {
            let value = taken.map_or(0, |t| set.at - t);
            set.sample(back, SERIES, value as f64, &labels);
        }
        set
    };

    let set = pushed(&[(30, Some(660)), (10, Some(660))]);
    set.fires(LOCK_HELD, &labels, "sop-sp-hsxk8");
    pushed(&[(30, Some(540)), (10, Some(540))]).quiet(LOCK_HELD, "a hold of nine minutes");
    pushed(&[(30, Some(660)), (10, None)]).quiet(LOCK_HELD, "a lock given back");
    pushed(&[(150, Some(900)), (130, Some(900))]).quiet(LOCK_HELD, "a holder that stopped beating");
}

/// A drill over `rules` on a store of its own, or `None` where no container test was asked for.
fn drill(rules: BTreeMap<String, Rule>) -> Option<(Vm, Drill)> {
    let Some((vm, addr)) = start() else {
        eprintln!("skipped: set SPIRA_VM_CONTAINER_TEST to run against a container ({IMAGE})");
        return None;
    };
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
    Some((vm, drill))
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
    assert_eq!(firing(&rule, over), BTreeSet::from([Labels::new()]));
    let gap = firing(&rule, |back| {
        if back == 2 * EVERY {
            vec![]
        } else {
            over(back)
        }
    });
    assert_eq!(gap, BTreeSet::new(), "one evaluation short of the for");

    let live = planted("live", "10m", "Alerting", "OK", LIVENESS);
    assert_eq!(
        firing(&live, |_| vec![]),
        BTreeSet::from([labels(&[("spira_liveness", "true")])])
    );
    assert_eq!(firing(&rule, |_| vec![]), BTreeSet::new(), "no data is OK");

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
fn the_drill_holds_a_condition_over_every_evaluation_in_any_for() {
    let cases = [("10m", 3), ("30m", 7), ("1h", 13)];
    let rules = cases
        .iter()
        .map(|(f, _)| (f.to_string(), planted(f, f, "OK", "OK", "{}")))
        .collect();
    let Some((_vm, drill)) = drill(rules) else {
        return;
    };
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
fn the_drill_fires_a_liveness_rule_whose_query_has_no_series() {
    let rules = [
        ("live", planted("live", "0s", "Alerting", "OK", LIVENESS)),
        ("held", planted("held", "10m", "Alerting", "OK", LIVENESS)),
        ("plain", planted("plain", "0s", "OK", "OK", "{}")),
    ];
    let rules = rules.map(|(uid, r)| (uid.to_string(), r)).into();
    let Some((_vm, drill)) = drill(rules) else {
        return;
    };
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
    let Some((vm, drill)) = drill(rules) else {
        return;
    };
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
fn each_runbook_rule_fires_on_its_condition_with_its_runbook_and_not_otherwise() {
    let provisioned = provisioned_rules();
    let rules = RUNBOOK_RULES
        .iter()
        .map(|(uid, _)| {
            let rule = provisioned
                .get(*uid)
                .unwrap_or_else(|| panic!("no rule {uid}"));
            (uid.to_string(), read_rule(uid, rule))
        })
        .collect();
    let Some((vm, drill)) = drill(rules) else {
        return;
    };
    release_runs(&drill);
    bead_store(&drill);
    builder_sessions(&drill);
    unit_and_landing(&drill);
    lifecycle_refusals(&drill);
    store_requests(&drill);
    config_resolve(&drill);
    owed_duties(&drill);
    metrics_store(&drill);
    unit_drift(&drill);
    timer_unarmed(&drill);
    queue_lock(&drill);
    // Last: every case above needs the store.
    drop(vm);
    assert!(!drill.fires_store_down("spira-unit-drift"));
    assert!(!drill.fires_store_down("spira-timer-unarmed"));
    assert!(!drill.fires_store_down(LOCK_HELD), "a stopped store");
}
