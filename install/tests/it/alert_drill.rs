//! The runbook alert rules' queries and thresholds, read from the provisioned files and run by a
//! real VictoriaMetrics over samples pushed in the shape each emitter pushes them.
//! Skips unless `SPIRA_VM_CONTAINER_TEST` is set (`SPIRA_VM_IMAGE` overrides the image).

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::process::Command;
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

fn http(addr: &str, req: &str) -> String {
    let mut s = TcpStream::connect(addr).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    s.write_all(req.as_bytes()).unwrap();
    let mut out = String::new();
    let _ = s.read_to_string(&mut out);
    out
}

fn get(addr: &str, path: &str) -> String {
    http(
        addr,
        &format!("GET {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n"),
    )
}

fn start() -> Option<(Vm, String)> {
    std::env::var_os("SPIRA_VM_CONTAINER_TEST")?;
    let image = std::env::var("SPIRA_VM_IMAGE").unwrap_or_else(|_| IMAGE.into());
    let name = format!("alert-drill-vm-{}", std::process::id());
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
        if TcpStream::connect(&addr).is_ok() && get(&addr, "/health").contains("OK") {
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
    let held = match rule["for"].as_str().expect(uid) {
        "0s" => 0,
        "5m" => 300,
        "15m" => 900,
        other => panic!("{uid}: unmodelled for: {other}"),
    };
    Rule {
        query: step("A")["expr"].as_str().expect(uid).to_string(),
        above: evaluator["params"][0].as_f64().expect(uid),
        held,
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

    fn query(&self, query: &str, at: u64) -> Vec<(Labels, f64)> {
        let body = format!("query={}&time={at}", encode(query));
        let answer = http(
            &self.addr,
            &format!(
                "POST /api/v1/query HTTP/1.0\r\nHost: x\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            ),
        );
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
        assert!(get.contains(" 200 "), "{get}");
        let rule = &self.drill.rules[uid];
        let over = |at| -> BTreeSet<Labels> {
            self.drill
                .query(&rule.query, at)
                .into_iter()
                .filter(|(_, v)| *v > rule.above)
                .map(|(l, _)| l)
                .collect()
        };
        let mut held = over(self.at);
        for back in (EVERY..=rule.held).step_by(EVERY as usize) {
            let earlier = over(self.at - back);
            held.retain(|l| earlier.contains(l));
        }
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

/// The store rule fires only on an evaluation error, so a store that answers leaves it quiet.
fn metrics_store(d: &Drill) {
    d.set()
        .quiet("spira-metrics-store-unreachable", "the store answers");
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
    let Some((_vm, addr)) = start() else {
        eprintln!("skipped: set SPIRA_VM_CONTAINER_TEST to run against a container ({IMAGE})");
        return;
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
    release_runs(&drill);
    bead_store(&drill);
    builder_sessions(&drill);
    unit_and_landing(&drill);
    lifecycle_refusals(&drill);
    store_requests(&drill);
    config_resolve(&drill);
    metrics_store(&drill);
}
