//! DRIFT: untracked or modified files in the production checkout, installed units and drop-ins
//! this install does not ship, or a declared bulk disk without its per-device dirty cap. One
//! incident per class, and each escalates while nobody acts on it. A class whose probe gives no
//! verdict `UNREADABLE_LIMIT` times in a row raises its own incident.

use std::collections::BTreeMap;

use decider::{Ask, Decider, Decision, Effect, Event, Input, Outcome, Values};
use serde::{Deserialize, Serialize};

use crate::sentinel_wire::{heard, read, Alarm, Heard, ALARM, EVERY_MS};

pub const NAME: &str = "drift-check";
/// The message that asks for the three drift probes' verdicts.
pub const READ: &str = "source-disk.drift.read";
pub const UNREADABLE_LIMIT: u32 = 3;
const UNIT_DRIFT: &str = "incident:unit-drift";

/// One probe's verdict.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Probed {
    Clean,
    Drift(String),
    Unreadable,
    /// The probe never finished: it says nothing.
    NoAnswer,
    /// The probe ran from a release that is not the one in force: it gives no verdict, and
    /// neither raises, clears nor counts as blind.
    Outgoing,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Seen {
    /// The checkout the probe reads; empty when none is named.
    pub target: String,
    /// Whether the target is a release directory rather than a git checkout.
    pub retired: bool,
    pub checkout: Probed,
    pub units: Probed,
    pub bdi: Probed,
    /// Whether the control plane suspends the `unit-drift` cause.
    pub units_suspended: bool,
    pub noted: Vec<String>,
}

/// A changed unit list: its old alarm is being cleared, and this raise follows.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Relist {
    pub files: Vec<String>,
    pub alarm: Alarm,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    /// Consecutive passes each class's probe gave no verdict, by class.
    pub unreadable: BTreeMap<String, u32>,
    /// The unit files the held unit-drift alarm was raised naming.
    pub listed: Option<Vec<String>>,
    pub relist: Option<Relist>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Decide;

/// The files a unit-drift probe names, relative to the unit directory: a drop-in keeps its `.d`
/// directory. The trailing hint line names none.
pub fn unit_files(probe: &str) -> Vec<String> {
    probe
        .lines()
        .filter_map(|l| {
            ["UNSHIPPED ", "RETIRE-NOW ", "MISSING ", "DIFFERS "]
                .iter()
                .find_map(|verb| l.strip_prefix(verb))
        })
        .map(|l| std::path::Path::new(l.split_once(" (").map_or(l, |(path, _)| path)))
        .filter_map(|path| {
            let dropin = path
                .parent()
                .filter(|p| p.extension().is_some_and(|e| e == "d"));
            let base = dropin
                .and_then(std::path::Path::parent)
                .or_else(|| path.parent())?;
            Some(path.strip_prefix(base).ok()?.display().to_string())
        })
        .collect()
}

/// The drift alarm a class's probe raises. A unit list other than the one last raised is cleared
/// first, so the intake takes the new title; a suspended cause clears nothing, as no raise would
/// replace the held alarm.
fn drift(
    seen: &Seen,
    was: &State,
    cause: &str,
    what: &str,
    out: &str,
    title: String,
    now_ms: u64,
) -> (Effect, Option<Relist>) {
    let files = (what == "units").then(|| unit_files(out));
    let title = match &files {
        Some(files) => format!(
            "UNIT DRIFT: {} installed unit file(s) this install does not ship: {}",
            files.len(),
            files.join(", ")
        ),
        None => title,
    };
    let alarm = Alarm::raise(&title, out, 2, &format!("incident:{cause}"), cause).escalates();
    match files {
        Some(files) if !seen.units_suspended && was.listed.as_ref() != Some(&files) => (
            Alarm::Clear {
                references: vec![UNIT_DRIFT.into()],
            }
            .effect(now_ms),
            Some(Relist { files, alarm }),
        ),
        _ => (alarm.if_due().effect(now_ms), None),
    }
}

fn blind_alarm(what: &str, n: u32) -> Alarm {
    let title =
        format!("DRIFT CHECK BLIND: the {what} drift check could not run {n} times in a row");
    let body = format!("the {what} drift check exited without a verdict {n} consecutive runs; the {what} half of the drift check is not checking anything.");
    Alarm::raise(
        &title,
        &body,
        2,
        &format!("incident:drift-unreadable-{what}"),
        &format!("drift-unreadable-{what}"),
    )
    .if_due()
}

fn pass(seen: &Seen, was: &State, now_ms: u64) -> (State, Vec<Effect>) {
    let mut next = was.clone();
    let mut effects = vec![];
    let clear = |effects: &mut Vec<Effect>, refs: &[String]| {
        let references: Vec<String> = refs
            .iter()
            .filter(|r| seen.noted.contains(r))
            .cloned()
            .collect();
        if !references.is_empty() {
            effects.push(Alarm::Clear { references }.effect(now_ms));
        }
    };
    let classes = [
        (
            "checkout-drift",
            "checkout",
            &seen.checkout,
            format!(
                "CHECKOUT DRIFT: {} carries untracked or modified files git does not expect",
                seen.target
            ),
        ),
        ("unit-drift", "units", &seen.units, String::new()),
        (
            "bdi-drift",
            "bdi",
            &seen.bdi,
            "BDI DRIFT: a declared bulk disk is missing its per-device dirty cap".to_string(),
        ),
    ];
    for (cause, what, probe, title) in classes {
        if *probe == Probed::Outgoing {
            continue;
        }
        let blind_ref = format!("incident:drift-unreadable-{what}");
        if what == "checkout" && seen.retired {
            next.unreadable.remove(what);
            clear(&mut effects, &[format!("incident:{cause}"), blind_ref]);
            continue;
        }
        let blind = matches!(probe, Probed::Unreadable | Probed::NoAnswer);
        let n = if blind {
            let n = was.unreadable.get(what).copied().unwrap_or(0) + 1;
            next.unreadable.insert(what.into(), n);
            n
        } else {
            next.unreadable.remove(what);
            clear(&mut effects, std::slice::from_ref(&blind_ref));
            0
        };
        match probe {
            Probed::Drift(out) => {
                let (alarm, relist) = drift(seen, was, cause, what, out, title, now_ms);
                effects.push(alarm);
                if relist.is_some() {
                    next.relist = relist;
                }
            }
            Probed::Unreadable | Probed::NoAnswer if n >= UNREADABLE_LIMIT => {
                effects.push(blind_alarm(what, n).effect(now_ms));
            }
            Probed::Unreadable | Probed::NoAnswer | Probed::Outgoing => {}
            Probed::Clean => {
                clear(&mut effects, &[format!("incident:{cause}")]);
                if what == "units" {
                    next.listed = None;
                    next.relist = None;
                }
            }
        }
    }
    (next, effects)
}

/// The end of an alarm request in a changed list's clear-then-raise: the cleared list's raise
/// follows, and the list is kept once that raise is taken. A failed step drops the relist, so the
/// next pass starts it again.
fn relisted(was: &State, alarm: &Alarm, outcome: &Outcome, now_ms: u64) -> (State, Vec<Effect>) {
    let mut next = was.clone();
    let Some(relist) = &was.relist else {
        return (next, vec![]);
    };
    let ok = matches!(outcome, Outcome::Succeeded(_));
    match alarm {
        Alarm::Clear { references } if references.as_slice() == [UNIT_DRIFT] => {
            if ok {
                return (next, vec![relist.alarm.effect(now_ms)]);
            }
            next.relist = None;
        }
        Alarm::Raise {
            reference,
            if_due: false,
            ..
        } if reference == UNIT_DRIFT => {
            if ok {
                next.listed = Some(relist.files.clone());
            }
            next.relist = None;
        }
        _ => {}
    }
    (next, vec![])
}

impl Decider for Decide {
    type State = State;
    type Config = ();

    fn min_gap_ms(_: &()) -> u64 {
        EVERY_MS
    }

    fn period_ms(_: &()) -> u64 {
        EVERY_MS
    }

    fn configure(_: &Values) -> Result<(), String> {
        Ok(())
    }

    fn declares(&self) -> &[Ask] {
        &[]
    }

    fn decide(&self, input: &Input<'_, State, ()>) -> Decision<State> {
        let mut decision = Decision {
            effects: vec![],
            carry: input.carried.clone(),
            next_wake_ms: None,
        };
        match heard(input.event, READ) {
            Heard::Wake => {
                decision.next_wake_ms = Some(input.now_ms + EVERY_MS);
                decision.effects = vec![read(READ, &())];
            }
            Heard::Read { body: Ok(body), .. } => {
                if let Ok(seen) = serde_json::from_str::<Seen>(body) {
                    (decision.carry, decision.effects) = pass(&seen, input.carried, input.now_ms);
                }
            }
            Heard::Read { body: Err(_), .. } => {}
            Heard::Other => {
                if let Event::Answered { asked, outcome } = input.event {
                    if let (ALARM, Ok(alarm)) = (
                        asked.name.as_str(),
                        serde_json::from_str::<Alarm>(&asked.input),
                    ) {
                        (decision.carry, decision.effects) =
                            relisted(input.carried, &alarm, outcome, input.now_ms);
                    }
                }
            }
        }
        decision
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use decider::Asked;

    const NOW_MS: u64 = 1_000_000;
    const UNITS: &str = "UNSHIPPED u/spira-old.service (not in the manifest)\nRETIRE-NOW u/spira-x.service.d/over.conf\nhint: run install";

    #[test_id(tspbrwu)]
    #[test]
    fn a_planned_file_that_is_missing_or_changed_is_listed_with_the_unshipped_ones() {
        let probe = "MISSING /u/shop-sweep.timer (planned unit, not on the host)\nDIFFERS /u/shop-web.service (planned unit, changed since the activation placed it)\nUNSHIPPED /u/spira-x-prod.service (y)\n";

        assert_eq!(
            unit_files(probe),
            ["shop-sweep.timer", "shop-web.service", "spira-x-prod.service"]
        );
    }

    fn seen(checkout: Probed, units: Probed, bdi: Probed, noted: &[&str]) -> Seen {
        Seen {
            target: "checkout-x".into(),
            retired: false,
            checkout,
            units,
            bdi,
            units_suspended: false,
            noted: noted.iter().map(|s| s.to_string()).collect(),
        }
    }

    fn clean(noted: &[&str]) -> Seen {
        seen(Probed::Clean, Probed::Clean, Probed::Clean, noted)
    }

    fn turn(event: &Event, carried: &State) -> Decision<State> {
        Decide.decide(&Input {
            event,
            now_ms: NOW_MS,
            facts: Ok(&decider::Facts::default()),
            delivered: &[],
            carried,
            config: &(),
        })
    }

    fn answered(name: &str, input: &str, outcome: Outcome) -> Event {
        Event::Answered {
            asked: Asked {
                name: name.into(),
                input: input.into(),
            },
            outcome,
        }
    }

    fn reading(seen: &Seen, carried: &State) -> Decision<State> {
        turn(
            &answered(
                READ,
                "null",
                Outcome::Succeeded(serde_json::to_string(seen).unwrap()),
            ),
            carried,
        )
    }

    fn alarms(d: &Decision<State>) -> Vec<Alarm> {
        d.effects
            .iter()
            .filter_map(|e| match e {
                Effect::Request(r) if r.name == ALARM => serde_json::from_str(&r.input).ok(),
                _ => None,
            })
            .collect()
    }

    fn input_of(d: &Decision<State>) -> String {
        let [Effect::Request(r)] = &d.effects[..] else {
            panic!("{:?}", d.effects)
        };
        r.input.clone()
    }

    #[test_id(tnc2wkv)]
    #[test]
    fn a_wake_asks_the_source_and_wakes_again() {
        let d = turn(&Event::Woke, &State::default());
        let [Effect::Probe(p)] = &d.effects[..] else {
            panic!("{:?}", d.effects)
        };
        assert_eq!(p.name, READ);
        assert_eq!(d.next_wake_ms, Some(NOW_MS + EVERY_MS));
    }

    #[test_id(ta630z0)]
    #[test]
    fn checkout_drift_raises_an_escalating_incident_if_due_and_a_clean_checkout_clears_the_held_one(
    ) {
        let d = reading(
            &seen(
                Probed::Drift("?? stray".into()),
                Probed::Clean,
                Probed::Clean,
                &[],
            ),
            &State::default(),
        );
        let [Alarm::Raise {
            title,
            body,
            reference,
            cause,
            if_due: true,
            escalates: true,
            ..
        }] = &alarms(&d)[..]
        else {
            panic!("{:?}", d.effects)
        };
        assert!(
            title.starts_with("CHECKOUT DRIFT: checkout-x carries"),
            "{title}"
        );
        assert_eq!(
            (body.as_str(), reference.as_str(), cause.as_str()),
            ("?? stray", "incident:checkout-drift", "checkout-drift")
        );
        let held = reading(&clean(&["incident:checkout-drift"]), &State::default());
        assert_eq!(
            alarms(&held),
            [Alarm::Clear {
                references: vec!["incident:checkout-drift".into()]
            }]
        );
        assert!(reading(&clean(&[]), &State::default()).effects.is_empty());
    }

    #[test_id(tbc3r27)]
    #[test]
    fn a_blind_probe_raises_at_exactly_the_unreadable_limit_and_not_one_pass_before() {
        let after = |n: u32| State {
            unreadable: [("bdi".to_string(), n)].into(),
            ..State::default()
        };
        let blind = seen(Probed::Clean, Probed::Clean, Probed::NoAnswer, &[]);
        let below = reading(&blind, &after(UNREADABLE_LIMIT - 2));
        assert!(below.effects.is_empty(), "{:?}", below.effects);
        assert_eq!(below.carry, after(UNREADABLE_LIMIT - 1));
        let at = reading(&blind, &below.carry);
        let [Alarm::Raise {
            title,
            reference,
            if_due: true,
            escalates: false,
            ..
        }] = &alarms(&at)[..]
        else {
            panic!("{:?}", at.effects)
        };
        assert_eq!(reference, "incident:drift-unreadable-bdi");
        assert!(title.contains("could not run 3 times in a row"), "{title}");
        let seen_again = reading(&clean(&["incident:drift-unreadable-bdi"]), &at.carry);
        assert_eq!(seen_again.carry, State::default());
        assert_eq!(
            alarms(&seen_again),
            [Alarm::Clear {
                references: vec!["incident:drift-unreadable-bdi".into()]
            }]
        );
    }

    #[test_id(tp9tv1w)]
    #[test]
    fn a_changed_unit_list_clears_the_old_alarm_then_raises_and_is_kept_once_the_raise_is_taken() {
        let drift = seen(
            Probed::Clean,
            Probed::Drift(UNITS.into()),
            Probed::Clean,
            &[],
        );
        let first = reading(&drift, &State::default());
        assert_eq!(
            alarms(&first),
            [Alarm::Clear {
                references: vec![UNIT_DRIFT.into()]
            }]
        );
        let cleared = turn(
            &answered(
                ALARM,
                &input_of(&first),
                Outcome::Succeeded("1 cleared".into()),
            ),
            &first.carry,
        );
        let [Alarm::Raise {
            title,
            if_due: false,
            escalates: true,
            ..
        }] = &alarms(&cleared)[..]
        else {
            panic!("{:?}", cleared.effects)
        };
        assert_eq!(
            title,
            "UNIT DRIFT: 2 installed unit file(s) this install does not ship: spira-old.service, spira-x.service.d/over.conf"
        );
        let taken = turn(
            &answered(
                ALARM,
                &input_of(&cleared),
                Outcome::Succeeded(UNIT_DRIFT.into()),
            ),
            &cleared.carry,
        );
        assert_eq!(
            taken.carry.listed,
            Some(vec![
                "spira-old.service".to_string(),
                "spira-x.service.d/over.conf".to_string()
            ])
        );
        assert_eq!(taken.carry.relist, None);
        let same = reading(&drift, &taken.carry);
        let [Alarm::Raise { if_due: true, .. }] = &alarms(&same)[..] else {
            panic!("{:?}", same.effects)
        };
        let gone = reading(&clean(&[UNIT_DRIFT]), &taken.carry);
        assert_eq!(gone.carry.listed, None);
    }

    #[test_id(t8x37q7)]
    #[test]
    fn a_refused_unit_raise_keeps_no_list_and_a_suspended_cause_raises_if_due_without_clearing() {
        let drift = seen(
            Probed::Clean,
            Probed::Drift(UNITS.into()),
            Probed::Clean,
            &[],
        );
        let first = reading(&drift, &State::default());
        let cleared = turn(
            &answered(
                ALARM,
                &input_of(&first),
                Outcome::Succeeded("1 cleared".into()),
            ),
            &first.carry,
        );
        let refused = turn(
            &answered(
                ALARM,
                &input_of(&cleared),
                Outcome::Failed("not filed".into()),
            ),
            &cleared.carry,
        );
        assert_eq!(refused.carry, State::default());
        let suspended = Seen {
            units_suspended: true,
            ..drift
        };
        let d = reading(&suspended, &State::default());
        let [Alarm::Raise { if_due: true, .. }] = &alarms(&d)[..] else {
            panic!("{:?}", d.effects)
        };
    }

    #[test_id(trfmhcc)]
    #[test]
    fn a_retired_release_target_clears_the_checkout_alarms_it_holds_and_resets_its_count() {
        let mut retired = seen(
            Probed::Unreadable,
            Probed::Clean,
            Probed::Clean,
            &[
                "incident:checkout-drift",
                "incident:drift-unreadable-checkout",
            ],
        );
        retired.retired = true;
        let was = State {
            unreadable: [("checkout".to_string(), 5)].into(),
            ..State::default()
        };
        let d = reading(&retired, &was);
        assert_eq!(d.carry, State::default());
        assert_eq!(
            alarms(&d),
            [Alarm::Clear {
                references: vec![
                    "incident:checkout-drift".into(),
                    "incident:drift-unreadable-checkout".into()
                ]
            }]
        );
    }

    #[test_id(tt8cztt)]
    #[test]
    fn a_source_reported_down_raises_and_clears_nothing_and_keeps_its_counts() {
        let was = State {
            unreadable: [("units".to_string(), 2)].into(),
            ..State::default()
        };
        for outcome in [
            Outcome::Failed("source-disk exited".into()),
            Outcome::TimedOut {
                lost_at_restart: false,
            },
            Outcome::Succeeded("garbled".into()),
        ] {
            let d = turn(&answered(READ, "null", outcome), &was);
            assert!(d.effects.is_empty(), "{:?}", d.effects);
            assert_eq!(d.carry, was);
        }
    }

    #[test_id(tq3hx8m)]
    #[test]
    fn an_outgoing_units_probe_raises_clears_and_counts_nothing_and_keeps_the_list() {
        let was = State {
            unreadable: [("units".to_string(), 2)].into(),
            listed: Some(vec!["spira-old.service".into()]),
            ..State::default()
        };
        let outgoing = seen(
            Probed::Clean,
            Probed::Outgoing,
            Probed::Clean,
            &[UNIT_DRIFT, "incident:drift-unreadable-units"],
        );
        let d = reading(&outgoing, &was);
        assert!(d.effects.is_empty(), "{:?}", d.effects);
        assert_eq!(d.carry, was);
    }
}
