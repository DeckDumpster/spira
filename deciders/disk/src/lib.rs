//! DISK: every path the operator names, the store's data directory and the declared container
//! backend's storage root keep a floor of free space. A path under the floor is pruned: the build
//! output of landed worktrees is reaped and the backend's dangling images and unattached volumes are pruned, except the store's
//! RAM-backed directory, which only an online collection of the live store frees.

use decider::{Ask, Decider, Decision, Input, Row, Values};

use crate::host_wire::{self as wire, Carry, DiskAsk, DiskSeen, HostRow, Judged, PathStep};
use crate::row_hysteresis::{self as hysteresis, Limits};

pub const NAME: &str = "disk";
const PATHS_KEY: &str = "SPIRA_DISK_PATHS";
const FLOOR_KEY: &str = "SPIRA_DISK_FLOOR_PCT";
const ROW: HostRow = HostRow {
    row: hysteresis::Row {
        name: NAME,
        resource: "disk",
        verb: "prune-path",
        frees: true,
    },
    read: wire::DISK_READ,
    steps: true,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub limits: Limits,
    pub paths: Vec<String>,
    pub floor_pct: i64,
}

#[derive(Clone, Debug, Default)]
pub struct Decide;

fn judge(body: &str, floor: i64, now: u64) -> Result<Judged, String> {
    let seen: DiskSeen =
        serde_json::from_str(body).map_err(|e| format!("{}: unreadable: {e}", wire::DISK_READ))?;
    if seen.held.is_some() {
        return Ok(Judged::held());
    }
    let (mut gap, mut unreadable, mut steps, mut short) = (0.0, None, vec![], vec![]);
    for p in &seen.paths {
        match p.free_pct {
            None if p.configured => {
                unreadable.get_or_insert(format!("could not read free space for {}", p.path));
            }
            None => {}
            Some(free) if free >= floor => {}
            Some(free) => {
                gap += ((floor - free) as f64).max(1.0);
                short.push(format!("{} {free}% free", p.path));
                let name = if p.store {
                    wire::STORE_GC
                } else {
                    wire::DISK_PRUNE
                };
                let path = PathStep {
                    path: p.path.clone(),
                };
                steps.push(wire::step(name, NAME, now, steps.len(), &path));
            }
        }
    }
    if let Some(refused) = seen.backend_refused {
        unreadable.get_or_insert(refused);
    }
    let what = if short.is_empty() {
        String::new()
    } else {
        format!("{}; floor {floor}%", short.join(", "))
    };
    Ok(Judged::of(gap, unreadable, steps).saying(what))
}

impl Decider for Decide {
    type State = Carry;
    type Config = Config;

    fn period_ms(config: &Config) -> u64 {
        config.limits.backstop_ms
    }
    const ROWS: &'static [Row] = &[];

    fn configure(values: &Values) -> Result<Config, String> {
        let raw = values.get(FLOOR_KEY)?;
        Ok(Config {
            limits: Limits::configure(values)?,
            paths: values
                .get(PATHS_KEY)?
                .split_whitespace()
                .map(String::from)
                .collect(),
            floor_pct: raw
                .trim()
                .parse::<u32>()
                .map_err(|_| format!("{FLOOR_KEY} is not a valid value: {raw:?}"))?
                .into(),
        })
    }

    fn declares(&self) -> &[Ask] {
        &[]
    }

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let cfg = input.config;
        let ask = DiskAsk {
            paths: cfg.paths.clone(),
        };
        wire::turn(&ROW, input, &cfg.limits, &ask, |body| {
            judge(body, cfg.floor_pct, input.now_ms)
        })
    }
}

#[cfg(test)]
mod tests {
    use decider::{Asked, Event, Outcome};
    use serde_json::json;

    use super::*;
    use crate::host_wire::fixture::*;
    use crate::host_wire::PathSeen;
    use crate::row_hysteresis::fixture::{limits, values, BACKSTOP_MS, GRACE_MS, HANDOFF};
    use crate::row_hysteresis::fixture::payloads;
    use crate::row_hysteresis::{Reading, BACKOFF_CAP_MS};

    fn config() -> Config {
        Decide::configure(&values(&[(PATHS_KEY, "var spool"), (FLOOR_KEY, "17")])).unwrap()
    }

    fn path(path: &str, free: Option<i64>, configured: bool, store: bool) -> PathSeen {
        PathSeen {
            path: path.into(),
            free_pct: free,
            configured,
            store,
        }
    }

    fn seen(paths: Vec<PathSeen>) -> DiskSeen {
        DiskSeen {
            held: None,
            paths,
            backend_refused: None,
        }
    }

    fn turn(seen: &DiskSeen) -> Decision<Carry> {
        looked(
            &Decide,
            &config(),
            1_000,
            &Carry::default(),
            &answered(wire::DISK_READ, seen),
        )
    }

    #[test_id(t0qyr3q)]
    #[test]
    fn a_wake_asks_the_source_for_the_operators_paths() {
        let d = turn_of(
            &Decide,
            &config(),
            0,
            &Carry::default(),
            &decider::Event::Woke,
        );
        let [decider::Effect::Probe(p)] = &d.effects[..] else {
            panic!("{:?}", d.effects)
        };
        assert_eq!(p.name, "source-host.disk.read");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&p.input).unwrap(),
            json!({"paths": ["var", "spool"]})
        );
    }

    #[test_id(t8h2g48)]
    #[test]
    fn a_path_under_the_floor_is_pruned_and_the_gap_is_the_points_under_it() {
        let d = turn(&seen(vec![
            path("var", Some(10), true, false),
            path("spool", Some(50), true, false),
        ]));
        assert_eq!(
            steps(&d.effects),
            [("host.disk.prune".to_string(), json!({"path": "var"}))]
        );
        assert_eq!(d.carry.keep.steps[0].gap_before, 7.0);
    }

    #[test_id(tk7kdwd)]
    #[test]
    fn the_stores_directory_under_the_floor_starts_its_collection_and_every_path_under_it_is_stepped_on(
    ) {
        let d = turn(&seen(vec![
            path("var", Some(16), true, false),
            path("dolt", Some(3), false, true),
        ]));
        assert_eq!(
            steps(&d.effects),
            [
                ("host.disk.prune".to_string(), json!({"path": "var"})),
                ("host.store.gc".to_string(), json!({"path": "dolt"}))
            ]
        );
        assert_eq!(d.carry.keep.steps[0].gap_before, 15.0);
    }

    #[test_id(tt84yu4)]
    #[test]
    fn nothing_is_pruned_while_every_path_keeps_its_floor() {
        let d = turn(&seen(vec![
            path("var", Some(17), true, false),
            path("graph", None, false, false),
        ]));
        assert!(d.effects.is_empty(), "{:?}", d.effects);
    }

    #[test_id(tssjeah)]
    #[test]
    fn an_operators_path_that_cannot_be_read_is_unreadable_and_a_derived_one_is_skipped() {
        let d = turn(&seen(vec![path("var", None, true, false)]));
        assert!(d.effects.is_empty());
        assert!(d.carry.keep.unreadable.is_some());
        let skipped = turn(&seen(vec![path("graph", None, false, false)]));
        assert_eq!(skipped.carry.keep.unreadable, None);
    }

    #[test_id(t3h8njh)]
    #[test]
    fn no_step_is_taken_while_the_world_is_halted_or_the_remedies_lane_is_stopped() {
        let mut s = seen(vec![path("var", Some(1), true, false)]);
        s.held = Some("reconciler: remedies lane stopped".into());
        let d = turn(&s);
        assert!(d.effects.is_empty(), "{:?}", d.effects);
    }

    #[test_id(t1cnl6c)]
    #[test]
    fn a_source_reported_down_reaches_the_row_as_an_unread_reading_and_no_step_is_taken() {
        let turns = standing(
            &Decide,
            &config(),
            BACKSTOP_MS,
            GRACE_MS,
            &failed(wire::DISK_READ, "source-host did not answer"),
        );
        assert!(turns.iter().all(|d| steps(&d.effects).is_empty()));
        let raised: Vec<_> = turns.iter().flat_map(|d| incidents(&d.effects)).collect();
        assert_eq!(raised.len(), 1);
        assert_eq!(raised[0].0, "reconciler:disk");
    }

    #[test_id(tps1jkm)]
    #[test]
    fn prunes_that_do_not_free_the_path_are_handed_to_an_incident_at_the_handoff_count() {
        let answer = answered(
            wire::DISK_READ,
            &seen(vec![path("var", Some(5), true, false)]),
        );
        let turns = standing(&Decide, &config(), BACKSTOP_MS, 3_600_000, &answer);
        let handed = turns
            .iter()
            .position(|d| !incidents(&d.effects).is_empty())
            .unwrap();
        assert_eq!(
            turns[..=handed]
                .iter()
                .flat_map(|d| steps(&d.effects))
                .count(),
            HANDOFF as usize
        );
        let raised: Vec<_> = turns.iter().flat_map(|d| incidents(&d.effects)).collect();
        assert_eq!(
            raised,
            [(
                "reconciler:disk".to_string(),
                "reconciler row disk: var 5% free; floor 17%".to_string()
            )]
        );
    }

    fn short() -> Event {
        answered(
            wire::DISK_READ,
            &seen(vec![path("var", Some(5), true, false)]),
        )
    }

    fn prune_answered(outcome: Outcome) -> Event {
        Event::Answered {
            asked: Asked {
                name: wire::DISK_PRUNE.into(),
                input: json!({"path": "var"}).to_string(),
            },
            outcome,
        }
    }

    fn said(text: &str) -> Event {
        prune_answered(Outcome::Succeeded(text.into()))
    }

    /// Turns from `from` at each backstop, every prune answering `result`: the turns, as
    /// (time, decision), and what is carried after them.
    fn pruning(
        from: u64,
        backstops: u64,
        carried: Carry,
        result: &str,
    ) -> (Vec<(u64, Decision<Carry>)>, Carry) {
        let (mut carried, mut out) = (carried, vec![]);
        for n in 0..backstops {
            let now = from + n * BACKSTOP_MS;
            let got = looked(&Decide, &config(), now, &carried, &short());
            carried = got.carry.clone();
            if !steps(&got.effects).is_empty() {
                carried = turn_of(&Decide, &config(), now + 2, &carried, &said(result)).carry;
            }
            out.push((now, got));
        }
        (out, carried)
    }

    fn body_of(effects: &[decider::Effect]) -> String {
        payloads(effects)[0]["body"].as_str().unwrap().to_string()
    }

    #[test_id(tf2n6qa)]
    #[test]
    fn a_handed_on_gap_is_still_pruned_at_the_backoff_and_raises_nothing_new() {
        let (turns, carried) = pruning(0, 8_000, Carry::default(), "nothing to free");
        assert_eq!(
            turns.iter().flat_map(|(_, d)| incidents(&d.effects)).count(),
            1
        );
        let at: Vec<u64> = turns
            .iter()
            .filter(|(_, d)| !steps(&d.effects).is_empty())
            .map(|(now, _)| *now)
            .collect();
        assert!(at.len() > HANDOFF as usize + 2, "{at:?}");
        let apart: Vec<u64> = at.windows(2).map(|w| w[1] - w[0]).collect();
        assert!(apart.windows(2).all(|w| w[0] <= w[1]), "{apart:?}");
        assert!(apart.last().unwrap() >= &BACKOFF_CAP_MS, "{apart:?}");
        assert!(carried.keep.handed_off_ms.is_some());

        // Something prunable appears: the next step takes it, and nothing is raised for it.
        let (more, carried) = pruning(8_000 * BACKSTOP_MS, 1_500, carried, "freed 13.0GB");
        assert!(more.iter().all(|(_, d)| incidents(&d.effects).is_empty()));
        assert_eq!(
            carried.keep.steps.last().unwrap().results,
            ["var: freed 13.0GB"]
        );
    }

    #[test_id(tm7w3xe)]
    #[test]
    fn a_gap_handed_on_before_this_is_stepped_on_without_closing_first() {
        let carried = Carry {
            keep: serde_json::from_value(json!({
                "handed_off_ms": 1,
                "incident": true,
                "ineffectual": 3,
                "backoff_ms": 1,
                "steps": [{"label": "prune-path", "taken_ms": 0, "gap_before": 12.0,
                           "expected_gap": 11.0, "judged": null}],
            }))
            .unwrap(),
            asked_ms: 0,
        };
        let d = looked(&Decide, &config(), BACKSTOP_MS, &carried, &short());
        assert_eq!(steps(&d.effects).len(), 1);
        let asked = payloads(&d.effects);
        assert!(asked.iter().all(|p| p["label_only"] == true), "{asked:?}");
    }

    #[test_id(ty5c0kr)]
    #[test]
    fn what_each_prune_answered_is_in_the_record_and_in_the_incidents_text() {
        // The gap never shrinks: what was freed was written again, and is still shown.
        for result in ["freed 2.0GB", "nothing to free"] {
            let (turns, carried) = pruning(0, 60, Carry::default(), result);
            let raised = turns
                .iter()
                .find(|(_, d)| !incidents(&d.effects).is_empty())
                .unwrap();
            let body = body_of(&raised.1.effects);
            assert_eq!(
                body.matches(&format!("var: {result}")).count(),
                HANDOFF as usize,
                "{body}"
            );
            assert_eq!(carried.keep.steps[0].results, [format!("var: {result}")]);
        }
    }

    #[test_id(tq8j1dn)]
    #[test]
    fn a_prune_that_failed_or_gave_no_answer_says_so() {
        let stepped = looked(&Decide, &config(), 0, &Carry::default(), &short()).carry;
        for (outcome, want) in [
            (Outcome::Failed("podman failed".into()), "podman failed"),
            (
                Outcome::TimedOut {
                    lost_at_restart: false,
                },
                "not known",
            ),
        ] {
            let d = turn_of(&Decide, &config(), 2, &stepped, &prune_answered(outcome));
            let results = &d.carry.keep.steps[0].results;
            assert!(results[0].contains(want), "{results:?}");
        }
    }

    #[test_id(tsl0w4f)]
    #[test]
    fn the_incident_calls_a_failed_step_failed_and_one_that_only_missed_the_gap_ineffectual() {
        let cut = "podman images was cut off after 9000 ms";
        let (mut carried, mut body) = (Carry::default(), None);
        for n in 0..60 {
            let got = looked(&Decide, &config(), n * BACKSTOP_MS, &carried, &short());
            carried = got.carry.clone();
            if !incidents(&got.effects).is_empty() {
                body = Some(body_of(&got.effects));
                break;
            }
            if !steps(&got.effects).is_empty() {
                let outcome = if carried.keep.steps.len() == 1 {
                    Outcome::Succeeded("nothing to free".into())
                } else {
                    Outcome::Failed(cut.into())
                };
                let at = n * BACKSTOP_MS + 2;
                carried = turn_of(&Decide, &config(), at, &carried, &prune_answered(outcome)).carry;
            }
        }
        let body = body.expect("handed on");
        assert!(
            body.contains("handed on after 3 steps (limit 3), 2 of them failed"),
            "{body}"
        );
        assert_eq!(body.matches(", failed\n").count(), 2, "{body}");
        assert_eq!(body.matches(", ineffectual\n").count(), 1, "{body}");
        assert_eq!(body.matches(&format!("var: failed: {cut}")).count(), 2);
        let failed: Vec<_> = carried.keep.steps.iter().map(|s| s.failed).collect();
        assert_eq!(failed, [false, true, true]);
    }

    #[test_id(tz4h9sb)]
    #[test]
    fn a_later_incident_carries_the_results_of_the_steps_after_the_hand_off() {
        let (_, carried) = pruning(0, 60, Carry::default(), "nothing to free");
        let (_, carried) = pruning(60 * BACKSTOP_MS, 600, carried, "freed 7.0GB");
        let unread = failed(wire::DISK_READ, "source-host did not answer");
        let first = looked(&Decide, &config(), 660 * BACKSTOP_MS, &carried, &unread);
        let late = looked(
            &Decide,
            &config(),
            660 * BACKSTOP_MS + GRACE_MS,
            &first.carry,
            &unread,
        );
        let body = body_of(&late.effects);
        assert!(body.contains("var: freed 7.0GB"), "{body}");
    }

    #[test_id(t6ny2fd)]
    #[test]
    fn the_incidents_line_names_every_path_under_the_floor_its_free_space_and_the_floor() {
        let answer = answered(
            wire::DISK_READ,
            &seen(vec![
                path("var", Some(5), true, false),
                path("fine", Some(60), true, false),
                path("spool", Some(9), true, false),
            ]),
        );
        let turns = standing(&Decide, &config(), BACKSTOP_MS, 3_600_000, &answer);
        let raised: Vec<_> = turns.iter().flat_map(|d| incidents(&d.effects)).collect();
        assert_eq!(
            raised[0].1,
            "reconciler row disk: var 5% free, spool 9% free; floor 17%"
        );
    }

    #[test_id(tz1kead)]
    #[test]
    fn a_refused_backend_root_is_unreadable_while_every_path_keeps_its_floor() {
        let body = r#"{"paths":[{"path":"var","free_pct":50,"configured":true}],"backend_refused":"SPIRA_DOCKER_HOST is not set"}"#;
        let judged = judge(body, 17, 1_000).unwrap();
        assert!(judged.steps.is_empty());
        let Reading::Unreadable(why) = judged.reading else {
            panic!("{:?}", judged.reading)
        };
        assert!(why.contains("SPIRA_DOCKER_HOST"), "{why}");
    }

    #[test_id(t3vwtun)]
    #[test]
    fn a_path_under_the_floor_is_still_stepped_on_when_the_backend_root_is_refused() {
        let body = r#"{"paths":[{"path":"var","free_pct":5,"configured":true}],"backend_refused":"SPIRA_DOCKER_HOST is not set"}"#;
        let judged = judge(body, 17, 1_000).unwrap();
        assert_eq!(judged.reading, Reading::Gap(12.0));
        assert_eq!(
            steps(&judged.steps),
            [("host.disk.prune".to_string(), json!({"path": "var"}))]
        );
    }

    #[test_id(tv9e05q)]
    #[test]
    fn a_floor_that_is_not_a_number_is_refused_by_name() {
        let why = Decide::configure(&values(&[(PATHS_KEY, ""), (FLOOR_KEY, "lots")])).unwrap_err();
        assert!(why.contains(FLOOR_KEY), "{why}");
        assert_eq!(config().limits, limits());
    }
}
