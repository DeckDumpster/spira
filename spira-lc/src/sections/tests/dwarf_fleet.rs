//! The DwarfFleet section end to end: `sentinel::section::run` against the control store's
//! in-memory backend through the verbs a deployed call pass calls, on the rig's virtual clock,
//! with the ceiling held by a fake `spira-config` and the ledger a fixture in the real grammar.

use std::cell::Cell;

use sentinel::model::LcRow;
use sentinel::section::{self as fs, Config as CeilingConfig, Ports, Report, Run};
use spira_desired_state::sections::dwarf_fleet as fleet;
use spira_desired_state::store::format_rfc3339;

use super::*;

struct Dispatch<'a, B: Backend>(&'a Rig<B>);

impl<B: Backend> Lc for Dispatch<'_, B> {
    fn call(&self, args: &[String]) -> (i32, Value) {
        let argv: Vec<&str> = args.iter().map(String::as_str).collect();
        self.0.call(&argv, None)
    }
}

use reconciler_engine::lc::Lc;

struct Ceiling(Cell<u64>);

impl CeilingConfig for Ceiling {
    fn get(&self, key: &str) -> Result<u64, String> {
        assert_eq!(key, fleet::CEILING_KEY);
        Ok(self.0.get())
    }
}

fn secs(r: &Rig<MemBackend>) -> u64 {
    r.clock.now_ms() / 1000
}

fn stamp(epoch: u64) -> String {
    format_rfc3339(epoch)
}

/// A ledger in the real grammar: each run is a `born` and a `done`, sorted by time.
fn ledger(now: u64, runs: &[(u64, u64, &str)]) -> String {
    let mut lines: Vec<(u64, String)> = Vec::new();
    for (i, (ended_ago, minutes, bead)) in runs.iter().enumerate() {
        let end = now - ended_ago * 60;
        let start = end - minutes * 60;
        lines.push((start, format!("{} born builder {}", stamp(start), 1000 + i)));
        lines.push((
            end,
            format!(
                "{} done builder {bead} rc=0 status=open wall_s={} api_s=?",
                stamp(end),
                minutes * 60
            ),
        ));
    }
    lines.sort_by_key(|(t, _)| *t);
    lines.into_iter().map(|(_, l)| l + "\n").collect()
}

fn row(bead: &str, state: &str, now: u64, landed_ago_min: u64) -> LcRow {
    LcRow {
        bead_id: bead.into(),
        state: state.into(),
        updated_at: Some((now - landed_ago_min * 60) as i64),
        ..LcRow::default()
    }
}

/// 2026-10-29..10-31: ten beads landed in the day behind `now`, twelve minutes-of-work runs on
/// them, one submitted and not yet landed, and two runs that never submitted.
type Shape = (
    Vec<(u64, u64, &'static str)>,
    Vec<(&'static str, &'static str, u64)>,
);

fn day() -> Shape {
    let landed = ["b1", "b2", "b3", "b4", "b5", "b6", "b7", "b8", "b9", "b10"];
    let mut runs: Vec<(u64, u64, &str)> = landed
        .iter()
        .enumerate()
        .map(|(i, b)| (120 + 60 * i as u64, 45, *b))
        .collect();
    runs.push((200, 18, "b11"));
    runs.push((300, 66, "b12"));
    runs.push((400, 66, "b13"));
    runs.push((500, 30, "sweep"));
    let mut rows: Vec<(&str, &str, u64)> = landed
        .iter()
        .enumerate()
        .map(|(i, b)| (*b, "LANDED", 100 + 60 * i as u64))
        .collect();
    rows.extend([
        ("b11", "SUBMITTED", 190),
        ("b12", "WORKING", 290),
        ("b13", "READY", 390),
    ]);
    (runs, rows)
}

fn spec_seeded(r: &Rig<MemBackend>) {
    let fragment = parse_fragment(include_str!(
        "../../../../desired-state/examples/dwarf-fleet.toml"
    ))
    .unwrap();
    let composite = compose(&[fragment]).unwrap();
    for s in spira_desired_state::compose::section_specs(&composite) {
        r.apply_spec(&s);
    }
}

fn world(config: Ceiling) -> (Rig<MemBackend>, Ceiling) {
    let r = rig();
    spec_seeded(&r);
    (r, config)
}

struct Pass<'a> {
    r: &'a Rig<MemBackend>,
    config: &'a Ceiling,
}

impl<'a> Pass<'a> {
    fn new(r: &'a Rig<MemBackend>, config: &'a Ceiling) -> Pass<'a> {
        Pass { r, config }
    }

    fn run(&self, runs: &[Run], rows: &[LcRow], live: u64, ready: u64) -> Result<Report, String> {
        fs::run(
            &Ports {
                lc: &Dispatch(self.r),
                config: self.config,
            },
            secs(self.r),
            runs,
            rows,
            live,
            ready,
        )
    }
}

fn runs_of(now: u64, shape: &[(u64, u64, &str)]) -> Vec<Run> {
    fs::runs(&ledger(now, shape), now, &|_| false)
}

fn live_runs(now: u64) -> Vec<Run> {
    let text = format!(
        "{}\n{}\n{}\n{}\n",
        format_args!("{} born builder 101", stamp(now - 4 * 3600)),
        format_args!("{} born builder 102", stamp(now - 4 * 3600)),
        format_args!("{} born builder 103", stamp(now - 4 * 3600)),
        format_args!("{} born builder 104", stamp(now - 1800)),
    );
    fs::runs(&text, now, &|pid| (101..=104).contains(&pid))
}

fn section_of(r: &Rig<MemBackend>) -> Value {
    r.ok(&["section", "get", "DwarfFleet/fleet"], None)["section"].clone()
}

fn config(live: u64) -> Ceiling {
    Ceiling(Cell::new(live))
}

#[test_id(tb40vx0)]
#[test]
fn the_ledger_and_landings_read_as_utilisation_minutes_per_bead_and_the_never_submitted_share() {
    let (r, c) = world(config(4));
    let now = secs(&r);
    let (shape, rows) = day();
    let mut runs = runs_of(now, &shape);
    runs.extend(live_runs(now));
    let rows: Vec<LcRow> = rows
        .iter()
        .map(|(b, s, ago)| row(b, s, now, *ago))
        .collect();
    let p = Pass::new(&r, &c);
    assert!(p.run(&runs, &rows, 4, 7).unwrap().published);

    let s = section_of(&r);
    let status = &s["status"];
    assert_eq!(
        status[fleet::UTILISATION],
        json!({ "value": 0.875, "window": "1h" })
    );
    assert_eq!(
        status[fleet::MINUTES_PER_LANDED],
        json!({ "value": 60.0, "window": "24h" })
    );
    let share = status[fleet::NEVER_SUBMITTED]["value"].as_f64().unwrap();
    assert!((share - 0.22).abs() < 1e-9, "{share}");
    assert_eq!(
        (
            status["live"]["value"].clone(),
            status["ceiling"]["value"].clone(),
            status["claimable_ready"]["value"].clone()
        ),
        (json!(4.0), json!(4.0), json!(7.0))
    );

    let parsed = spira_desired_state::section::parse_section(&s).unwrap();
    let kind = spira_desired_state::sections::lookup(fleet::NAME).unwrap();
    assert!(
        (parsed.distance_value(kind).unwrap().unwrap() - 0.025).abs() < 1e-9,
        "the distance is utilisation over its target alone"
    );
    assert_eq!(
        parsed
            .status
            .conditions
            .iter()
            .find(|c| c.type_ == fleet::SATURATED)
            .unwrap()
            .status,
        spira_desired_state::section::ConditionStatus::True
    );
}

#[test_id(t2x77io)]
#[test]
fn no_work_waiting_reads_zero_utilisation_and_no_landing_leaves_minutes_per_bead_unobservable() {
    let (r, c) = world(config(4));
    let now = secs(&r);
    let runs = live_runs(now);
    Pass::new(&r, &c).run(&runs, &[], 4, 0).unwrap();
    let s = section_of(&r);
    assert_eq!(s["status"][fleet::UTILISATION]["value"], 0.0);
    assert!(s["status"][fleet::MINUTES_PER_LANDED]["unobservable"].is_string());
    assert!(s["status"][fleet::NEVER_SUBMITTED]["unobservable"].is_string());
    let saturated = s["status"]["conditions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["type"] == fleet::SATURATED)
        .unwrap()
        .clone();
    assert_eq!(saturated["status"], "False");

    let zero = fs::measure(&fs::Reading {
        now,
        runs: &runs,
        rows: &[],
        live: 0,
        ceiling: 0,
        claimable_ready: 5,
    });
    assert_eq!(
        zero.utilisation_1h, 0.0,
        "a zero ceiling has no capacity to be busy in"
    );
}

#[test_id(t5h16hw)]
#[test]
fn an_unchanged_section_is_published_again_only_at_its_keepalive() {
    let (r, c) = world(config(4));
    let p = Pass::new(&r, &c);
    assert!(p.run(&[], &[], 4, 0).unwrap().published);
    r.clock.advance(MIN);
    assert!(
        !p.run(&[], &[], 4, 0).unwrap().published,
        "the same status inside the keepalive"
    );
    r.clock.advance(5 * MIN);
    assert!(p.run(&[], &[], 4, 0).unwrap().published, "the keepalive");
    r.clock.advance(MIN);
    assert!(
        p.run(&[], &[], 5, 0).unwrap().published,
        "a changed status at once"
    );
}

#[test_id(tv2uh1p)]
#[test]
fn a_ceiling_the_config_cannot_state_stops_the_pass_before_it_publishes_anything() {
    struct Unreadable;
    impl CeilingConfig for Unreadable {
        fn get(&self, key: &str) -> Result<u64, String> {
            Err(format!("{key} is unreadable"))
        }
    }
    let r = rig();
    let head = r.head();
    let e = fs::run(
        &Ports {
            lc: &Dispatch(&r),
            config: &Unreadable,
        },
        secs(&r),
        &[],
        &[],
        0,
        0,
    )
    .unwrap_err();
    assert!(e.contains("unreadable"), "{e}");
    assert_eq!(r.head(), head);
}

#[test_id(tiut8dp)]
#[test]
fn a_section_no_pass_republishes_reads_stale() {
    let (r, c) = world(config(4));
    Pass::new(&r, &c).run(&[], &[], 4, 0).unwrap();
    let freshness = |r: &Rig<MemBackend>| {
        let snap = r.ok(&["section", "snapshot"], None);
        let item = snap["sections"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["section"]["kind"] == fleet::NAME)
            .unwrap()
            .clone();
        item["freshness"]["state"].clone()
    };
    assert_eq!(freshness(&r), json!("Fresh"));
    r.clock.advance(16 * MIN);
    assert_eq!(freshness(&r), json!("Stale"));
}
