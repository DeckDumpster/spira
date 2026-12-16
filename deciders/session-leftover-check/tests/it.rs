//! A leftover container from the reading through the runbook runner `watchd` rows go through, to
//! its end: a run and no page, or a page naming what was tried.

use std::cell::RefCell;

use decider::{Asked, Decider, Decision, Effect, Event, Input, Outcome};
use deciders::sentinel_wire::{Alarm, ALARM};
use deciders::session_leftover_check::{
    Backend, Bead, Carry, Decide, Kind, Object, Seen, READ,
};
use watcher_pure::facts::{Attempt, Offer, Started, SOP_MATCH, SOP_RESULT};
use watchd::ops::{Ops, SopMatch, Target, ToolRun};

const RUNBOOK: &str = "SYMPTOM: SESSION LEFTOVER: container <name> of <bead>.\n\
MATCH: SESSION LEFTOVER: container\n\
CHECK: c\nFIX: f\nRUN: testenv session-reap --bead {bead}\nDEADLINE: 300\n";

/// A shelf holding `shelf` and a tool that exits `exit`.
struct Host {
    shelf: Result<Option<&'static str>, &'static str>,
    exit: i32,
    ran: RefCell<Vec<(String, Vec<String>, u64)>>,
    applied: RefCell<Vec<(String, String, String)>>,
}

impl Host {
    fn new(shelf: Result<Option<&'static str>, &'static str>, exit: i32) -> Host {
        Host {
            shelf,
            exit,
            ran: Default::default(),
            applied: Default::default(),
        }
    }
}

impl Ops for Host {
    fn is_active(&self, units: &[String]) -> Vec<String> {
        units.iter().map(|_| "?".into()).collect()
    }
    fn show(&self, _: &[String]) -> std::collections::HashMap<String, (String, String)> {
        Default::default()
    }
    fn spira_unit(&self, _: &str, _: &str, _: &str) -> String {
        "?".into()
    }
    fn orphan_lock(&self, _: &str) -> Option<String> {
        None
    }
    fn mail_ask(&self, _: &str, _: &str, _: &str, _: &str) -> Result<(), String> {
        Ok(())
    }
    fn mail_health(&self) -> i32 {
        0
    }
    fn sop_match(&self, payload: &str) -> Result<Vec<SopMatch>, String> {
        let shelf = self.shelf.map_err(str::to_string)?;
        Ok(shelf
            .filter(|_| payload.contains("SESSION LEFTOVER: container"))
            .map(|_| SopMatch {
                slug: "sop-alarm-session-leftover-container".into(),
                runs: true,
            })
            .into_iter()
            .collect())
    }
    fn sop_show(&self, _: &str) -> Result<String, String> {
        Ok(self.shelf.ok().flatten().unwrap_or_default().into())
    }
    fn run_tool(&self, program: &str, args: &[String], deadline: u64) -> ToolRun {
        self.ran
            .borrow_mut()
            .push((program.into(), args.to_vec(), deadline));
        ToolRun::Exited {
            code: self.exit,
            output: "the reap's own words\n".into(),
        }
    }
    fn sop_applied(&self, slug: &str, on: &Target, check: &str, _: &str) -> Result<(), String> {
        let (Target::Bead(id) | Target::Pass(id)) = on;
        self.applied
            .borrow_mut()
            .push((slug.into(), id.clone(), check.into()));
        Ok(())
    }
    fn mail_concierge(&self, _: &str, _: &str, _: &str) -> Result<(), String> {
        Ok(())
    }
}

fn seen(containers: &[&str]) -> Seen {
    Seen {
        objects: containers
            .iter()
            .map(|n| Object {
                kind: Kind::Container,
                name: (*n).into(),
                beads: vec!["sp-a1".into()],
            })
            .collect(),
        beads: vec![Bead {
            id: "sp-a1".into(),
            session: Some("uuid".into()),
            held: false,
            run_live: false,
        }],
        noted: vec![],
        backend: Backend {
            name: "podman".into(),
            endpoint: None,
        },
        unsupported: vec![],
    }
}

fn turn(event: Event, carried: &Carry, now_ms: u64) -> Decision<Carry> {
    Decide.decide(&Input {
        event: &event,
        now_ms,
        facts: Ok(&decider::Facts::default()),
        delivered: &[],
        carried,
        config: &(),
    })
}

fn answered(name: &str, input: String, body: String) -> Event {
    Event::Answered {
        asked: Asked {
            name: name.into(),
            input,
        },
        outcome: Outcome::Succeeded(body),
    }
}

fn reading(seen: &Seen, asked_ms: u64) -> Event {
    answered(READ, asked_ms.to_string(), serde_json::to_string(seen).unwrap())
}

fn pages(d: &Decision<Carry>) -> Vec<String> {
    d.effects
        .iter()
        .filter_map(|e| match e {
            Effect::Request(r) if r.name == ALARM => match serde_json::from_str(&r.input) {
                Ok(Alarm::Raise { body, .. }) => Some(body),
                _ => None,
            },
            _ => None,
        })
        .collect()
}

/// Reads `first`, runs what the check offers on `host`, hands the result back and reads `after`.
fn attempt_then_read(host: &Host, first: &Seen, after: &Seen) -> Decision<Carry> {
    let dir = testkit::TempDir::new("leftover-runbook");
    let ctx = watchd::context::Context {
        run: dir.path().display().to_string(),
        watchers: String::new(),
        watchers_overlay: String::new(),
        conf_file: String::new(),
        actionable: String::new(),
        health_timeout: "1".into(),
        notify_age: "1800".into(),
        id_prefix: String::new(),
        placeholders: Default::default(),
        systemctl: "systemctl".into(),
        systemctl_override: None,
        instance: "prod".into(),
        now: 0,
    };
    let offering = turn(reading(first, 1_000), &Carry::default(), 1_000);
    assert!(pages(&offering).is_empty(), "nothing is paged before the run");
    let input = offering
        .effects
        .iter()
        .find_map(|e| match e {
            Effect::Request(r) if r.name == SOP_MATCH => Some(r.input.clone()),
            _ => None,
        })
        .expect("an offer");
    let offer: Offer = serde_json::from_str(&input).unwrap();
    let started = turn(
        answered(
            SOP_MATCH,
            input,
            serde_json::to_string(&Started { id: 1 }).unwrap(),
        ),
        &offering.carry,
        1_001,
    );
    let done = Attempt::Done(source_watchers::tried(host, &ctx, &offer));
    let ended = turn(
        answered(SOP_RESULT, "1".into(), serde_json::to_string(&done).unwrap()),
        &started.carry,
        2_000,
    );
    assert!(
        ended
            .effects
            .iter()
            .any(|e| matches!(e, Effect::Probe(r) if r.name == READ)),
        "the next reading is asked for at once"
    );
    turn(reading(after, 2_000), &ended.carry, 2_001)
}

#[test_id(ti8ubcs)]
#[test]
fn a_matching_runbook_is_run_once_recorded_and_nothing_is_paged_when_the_containers_are_gone() {
    let host = Host::new(Ok(Some(RUNBOOK)), 0);
    let last = attempt_then_read(&host, &seen(&["c1", "c2"]), &seen(&[]));
    assert!(pages(&last).is_empty(), "{:?}", last.effects);
    assert_eq!(
        *host.ran.borrow(),
        [(
            "testenv".to_string(),
            vec!["session-reap".into(), "--bead".into(), "sp-a1".into()],
            300
        )]
    );
    assert_eq!(
        *host.applied.borrow(),
        [(
            "sop-alarm-session-leftover-container".to_string(),
            "sp-a1".to_string(),
            "pass".to_string()
        )]
    );
}

#[test_id(t9k7bgf)]
#[test]
fn a_container_still_standing_is_paged_naming_the_runbook_the_command_and_what_was_tried() {
    let cases = [
        (Host::new(Ok(None), 0), "nothing was run: no runbook matches"),
        (
            Host::new(Err("shelf unreadable"), 0),
            "nothing was run: tried before escalating: sop match could not decide: shelf unreadable",
        ),
        (Host::new(Ok(Some(RUNBOOK)), 1), "exit code 1; it said: the reap's own words"),
        (Host::new(Ok(Some(RUNBOOK)), 0), "exit 0; it said: the reap's own words"),
    ];
    for (host, tried) in cases {
        let last = attempt_then_read(&host, &seen(&["c1"]), &seen(&["c1"]));
        let [body] = &pages(&last)[..] else {
            panic!("{tried}: {:?}", last.effects)
        };
        for part in [
            "sop-alarm-session-leftover-container",
            "`testenv session-reap --bead sp-a1`",
            tried,
        ] {
            assert!(body.contains(part), "{part}: {body}");
        }
    }
}
