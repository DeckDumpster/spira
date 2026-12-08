//! The alarms pass end to end: `incident::alarms_pass::run` against the control store's in-memory
//! backend through the verbs a deployed pass calls, with stub mail and HTTP ports and the real
//! mailbox fallback, on the rig's virtual clock.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;

use incident::alarms_pass::{self as ap, Config, MaildirFallback, Ports, Report};
use reconciler_engine::lc::Lc;
use tsd::alarm::Message;

use super::*;

struct Dispatch<'a, B: Backend>(&'a Rig<B>);

impl<B: Backend> Lc for Dispatch<'_, B> {
    fn call(&self, args: &[String]) -> (i32, Value) {
        let argv: Vec<&str> = args.iter().map(String::as_str).collect();
        self.0.call(&argv, None)
    }
}

/// The primary path: answers with `id` (empty prints no id), or fails when `id` is `None`.
struct Mail {
    id: RefCell<Option<String>>,
    n: Cell<u32>,
    sent: RefCell<Vec<Message>>,
}

impl Mail {
    fn answering(id: Option<&str>) -> Mail {
        Mail {
            id: RefCell::new(id.map(String::from)),
            n: Cell::new(0),
            sent: RefCell::new(vec![]),
        }
    }

    fn set(&self, id: Option<&str>) {
        *self.id.borrow_mut() = id.map(String::from);
    }
}

impl ap::Primary for Mail {
    fn send(&self, m: &Message) -> Result<String, String> {
        self.sent.borrow_mut().push(m.clone());
        self.n.set(self.n.get() + 1);
        match self.id.borrow().as_deref() {
            None => Err("the primary path is down".into()),
            Some("") => Ok(String::new()),
            Some(id) => Ok(format!("{id}-{}", self.n.get())),
        }
    }
}

struct World {
    tmp: testkit::TempDir,
    mail: Mail,
    fallback: Cell<bool>,
}

impl World {
    fn new(name: &str, id: Option<&str>) -> World {
        let tmp = testkit::TempDir::new(name);
        std::fs::create_dir_all(tmp.join("run")).unwrap();
        World {
            tmp,
            mail: Mail::answering(id),
            fallback: Cell::new(true),
        }
    }

    fn run_dir(&self) -> PathBuf {
        self.tmp.join("run")
    }

    fn mail_root(&self) -> PathBuf {
        self.tmp.join("mail")
    }

    fn cfg(&self) -> Config {
        Config {
            run_dir: self.run_dir(),
            host: "h".into(),
            fallback: self.fallback.get(),
        }
    }

    fn pass<B: Backend>(&self, r: &Rig<B>) -> Report {
        let fallback = MaildirFallback {
            mail_root: self.mail_root(),
            mute: false,
        };
        let lc = Dispatch(r);
        let p = Ports {
            lc: &lc,
            primary: &self.mail,
            fallback: &fallback,
            clock: &r.clock,
        };
        ap::run(&p, &self.cfg()).unwrap()
    }

    fn sent(&self) -> usize {
        self.mail.sent.borrow().len()
    }
}

fn alarms_section<B: Backend>(r: &Rig<B>) -> Value {
    r.ok(&["section", "get", "Alarms/all"], None)
}

/// A Probe section with the given open conditions, observed now.
fn probe<B: Backend>(r: &Rig<B>, name: &str, conditions: &[(&str, &str)]) {
    let conds: Vec<Value> = conditions.iter().map(|(t, at)| json!({ "type": t, "status": "True", "reason": "test", "lastTransitionTime": at })).collect();
    let body = json!({
        "apiVersion": "spira/v1",
        "kind": "Probe",
        "metadata": { "name": name, "owner": "probe", "observedAt": spira_desired_state::store::format_rfc3339(r.clock.now_ms() / 1000), "target_latency": "5m", "max_age": "15m" },
        "status": { "observedGeneration": 0, "depth": { "value": 3.0, "window": "level" }, "conditions": conds },
    });
    r.publish(&body);
}

#[test_id(tb30fsi)]
#[test]
fn a_page_on_raise_condition_pages_on_raise() {
    let r = rig();
    let w = World::new("alarms-raise", Some("sp-ask"));
    probe(&r, "b", &[("Wedged", NOW)]);
    assert_eq!(w.pass(&r).sent, ["page:Probe/b:Wedged"]);
    r.clock.advance(MIN);
    probe(&r, "b", &[("Wedged", NOW)]);
    assert!(w.pass(&r).sent.is_empty(), "one page per raise");
    r.clock.advance(MIN);
    probe(&r, "b", &[("Wedged", "2026-10-31T19:41:00Z")]);
    assert_eq!(
        w.pass(&r).sent,
        ["page:Probe/b:Wedged"],
        "a new raise pages inside the window"
    );
}

#[test_id(tiqnsnp)]
#[test]
fn raised_conditions_of_one_type_page_once_each_by_key_and_link_their_runbook() {
    let r = rig();
    let w = World::new("alarms-keyed", Some("sp-ask"));
    let cond = |key: &str| json!({ "type": "Wedged", "status": "True", "reason": format!("reason of {key}"), "key": key, "runbook": "rc/runbook#wedged", "lastTransitionTime": NOW });
    let body = json!({
        "apiVersion": "spira/v1",
        "kind": "Probe",
        "metadata": { "name": "b", "owner": "probe", "observedAt": spira_desired_state::store::format_rfc3339(r.clock.now_ms() / 1000), "target_latency": "5m", "max_age": "15m" },
        "status": { "observedGeneration": 0, "depth": { "value": 3.0, "window": "level" }, "conditions": [cond("k1"), cond("k2")] },
    });
    r.publish(&body);
    w.pass(&r);
    assert_eq!(w.sent(), 2, "one page per key");
    let bodies: Vec<String> = w
        .mail
        .sent
        .borrow()
        .iter()
        .map(|m| m.body.clone())
        .collect();
    assert!(
        bodies.iter().all(|b| b.contains("rc/runbook#wedged")),
        "{bodies:?}"
    );
    assert!(
        bodies.iter().any(|b| b.contains("reason of k1"))
            && bodies.iter().any(|b| b.contains("reason of k2")),
        "{bodies:?}"
    );
    r.clock.advance(MIN);
    w.pass(&r);
    assert_eq!(w.sent(), 2, "the same raise does not page again");
}

fn lifecycle<B: Backend>(r: &Rig<B>, rate: Value, below: bool) {
    let at = spira_desired_state::store::format_rfc3339(r.clock.now_ms() / 1000);
    let rev = r.call(&["section", "get", "Lifecycle/all"], None).1["section"]["metadata"]
        ["resourceVersion"]
        .as_str()
        .map_or("0".to_string(), String::from);
    let conditions = if below {
        json!([{ "type": "BelowFloor", "status": "True", "reason": "rate under 150", "lastTransitionTime": NOW }])
    } else {
        json!([])
    };
    let body = json!({
        "apiVersion": "spira/v1",
        "kind": "Lifecycle",
        "metadata": { "name": "all", "owner": "spira-lc", "observedAt": at, "target_latency": "5m", "max_age": "15m" },
        "status": { "observedGeneration": 1, "goodput_rate_24h": rate, "conditions": conditions },
    });
    r.ok(
        &[
            "section",
            "publish-status",
            "--actor",
            "spira-lc",
            "--expect-rev",
            &rev,
        ],
        Some(&body),
    );
}

#[test_id(t37308x)]
#[test]
fn below_the_floor_is_one_standing_ask_until_the_floor_is_cleared() {
    let r = rig();
    let w = World::new("alarms-floor", Some("sp-ask"));
    r.apply_spec(&json!({ "apiVersion": "spira/v1", "kind": "Lifecycle", "metadata": { "name": "all" }, "spec": { "goodput_rate_floor": { "value": 150.0, "statute": "law-throughput-floor" } } }));
    lifecycle(&r, json!({ "value": 40.0, "window": "24h" }), true);
    let rep = w.pass(&r);
    assert_eq!(rep.floor.as_deref(), Some("BelowFloor"));
    let ask = w.mail.sent.borrow()[0].clone();
    assert_eq!(
        (ask.mailbox.as_str(), ask.class.as_deref()),
        ("operator", Some("policy"))
    );
    for want in [
        "MOOT-WHEN: incident floor-cleared",
        "## Class basis",
        "## What was read",
        "floor 150",
    ] {
        assert!(ask.body.contains(want), "{want} missing: {}", ask.body);
    }

    for _ in 0..8 {
        r.clock.advance(6 * HOUR);
        lifecycle(&r, json!({ "value": 40.0, "window": "24h" }), true);
        assert_eq!(
            w.pass(&r).floor,
            None,
            "the standing ask sends nothing more"
        );
    }
    assert_eq!(w.sent(), 1, "48 virtual hours, one ask");

    assert_eq!(
        ap::floor_cleared(&Dispatch(&r)),
        Ok(false),
        "40 is below the floor"
    );
    lifecycle(&r, json!({ "value": 150.0, "window": "24h" }), false);
    assert_eq!(
        ap::floor_cleared(&Dispatch(&r)),
        Ok(true),
        "a rate at the floor clears it"
    );
    lifecycle(&r, json!("WarmingUp"), false);
    assert_eq!(
        ap::floor_cleared(&Dispatch(&r)),
        Ok(false),
        "a warming rate never clears it"
    );
}

#[test_id(tlpqjjx)]
#[test]
fn when_the_alarms_pass_stops_its_section_reads_stale() {
    let r = rig();
    let w = World::new("alarms-stale", Some("sp-ask"));
    assert!(w.pass(&r).published);
    assert_eq!(alarms_section(&r)["freshness"]["state"], "Fresh");
    r.clock.advance(16 * MIN);
    assert_eq!(alarms_section(&r)["freshness"]["state"], "Stale");
}

#[test_id(tlve41b)]
#[test]
fn the_probe_proves_the_primary_path_alone_and_its_health_reads_the_latest_probe() {
    let r = rig();
    let w = World::new("alarms-probe", Some("m"));
    let run_dir = w.run_dir();
    let fallback = MaildirFallback {
        mail_root: w.mail_root(),
        mute: false,
    };
    let lc = Dispatch(&r);
    let p = Ports {
        lc: &lc,
        primary: &w.mail,
        fallback: &fallback,
        clock: &r.clock,
    };
    let now = || r.clock.now_ms() / 1000;
    assert!(
        ap::probe_health(&run_dir, now(), 7200).is_err(),
        "no probe yet"
    );
    assert_eq!(
        ap::probe(&p, &w.cfg(), "alarms-probe"),
        Ok("m-1".to_string())
    );
    assert_eq!(w.mail.sent.borrow()[0].mailbox, "alarms-probe");
    assert_eq!(ap::probe_health(&run_dir, now(), 7200), Ok(()));
    r.clock.advance(2 * HOUR + 1000);
    assert!(ap::probe_health(&run_dir, now(), 7200)
        .unwrap_err()
        .contains("old"));
    w.mail.set(None);
    assert!(ap::probe(&p, &w.cfg(), "alarms-probe").is_err());
    assert!(!w.mail_root().exists(), "a probe never falls back");
    assert!(ap::probe_health(&run_dir, now(), 7200)
        .unwrap_err()
        .contains("failed"));
}

#[test_id(tu7l96u)]
#[test]
fn two_idle_passes_a_target_latency_apart_commit_one_revision() {
    let r = rig();
    let w = World::new("alarms-idle", Some("sp-ask"));
    let head = r.head();
    assert!(w.pass(&r).published);
    r.clock.advance(5 * MIN);
    w.pass(&r);
    assert_eq!(r.head(), head + 1, "the store's head moved once");
    let status = &alarms_section(&r)["section"]["status"];
    assert!(status.get("pass_age_secs").is_none(), "{status}");
}
