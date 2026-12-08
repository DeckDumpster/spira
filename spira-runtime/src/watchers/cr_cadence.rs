//! Keeps exactly one scheduled code review in a non-closed state: the morning after it closes, the next is
//! staged. Each tick asks the world for the reviews and the epoch the next one is due; `decide` over
//! snapshot and carried state only compares epochs and does no IO.
//! Topics: conditions, retained on `watch/cr-cadence/cr-<n>` while a review is stale and
//! `watch/cr-cadence/all` while opening the next fails; the staged review is an event on
//! `watch/cr-cadence/event`.

use cr::record::{Kind, State};
use runtime::event::*;
use serde::{Deserialize, Serialize};

use super::{answered_effect, answers_observe, carried};
use crate::watch_topics::{self, Standing, Watched};

pub const STREAM: &str = "watch.cr-cadence";
pub const TICK: EventKindTag = "cr-cadence.tick";
pub const STATE_TAG: EventKindTag = "cr-cadence.state";
pub const OBSERVE: &str = "cr-cadence.observe";
pub const OPEN: &str = "cr-cadence.open";
pub const NAME: &str = "cr-cadence";

const OBSERVE_DEADLINE_MS: u64 = 60_000;
pub const OPEN_CALL_SECS: u64 = 100;
const OPEN_DEADLINE_MS: u64 = (OPEN_CALL_SECS + 20) * 1000;
const DAY: u64 = 86_400;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CrCadence {
    pub interval_ms: u64,
    pub stale_days: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewObs {
    pub number: u32,
    pub kind: Kind,
    pub state: State,
    /// Milliseconds since the epoch, as the review record holds them.
    pub staged_at: u64,
    pub closed_at: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub reviews: Vec<ReviewObs>,
    pub due_at: u64,
    /// `cr`'s answer to whether a scheduled review is still live: its number and state.
    pub blocker: Option<(u32, State)>,
}

impl Snapshot {
    /// The snapshot of the review records, with the blocker as `cr` names it.
    pub fn from_records(records: &[cr::record::Review], due_at: u64) -> Snapshot {
        let reviews = records
            .iter()
            .map(|r| ReviewObs {
                number: r.number,
                kind: r.kind,
                state: r.state,
                staged_at: r.staged_at,
                closed_at: r.closed_at,
            })
            .collect();
        Snapshot {
            reviews,
            due_at,
            blocker: cr::record::scheduled_blocker(records),
        }
    }

    /// The same, from observations: each is given a record with nothing but the fields they carry.
    pub fn new(reviews: Vec<ReviewObs>, due_at: u64) -> Snapshot {
        let unit = cr::units::Unit {
            id: String::new(),
            kind: cr::units::Kind::Module,
            files: vec![],
            title: String::new(),
        };
        let records: Vec<cr::record::Review> = reviews
            .iter()
            .map(|o| cr::record::Review {
                number: o.number,
                kind: o.kind,
                state: o.state,
                source_repo: String::new(),
                source_sha: String::new(),
                collection: None,
                url: None,
                unit: unit.clone(),
                sealed_sha256: None,
                staged_at: o.staged_at,
                opened_at: None,
                published_at: None,
                closed_at: o.closed_at,
            })
            .collect();
        Snapshot::from_records(&records, due_at)
    }
}

/// Carried between ticks as the body of the latest state event, and sent to each observe: `anchor` is
/// when the row first looked, from which the first review is due when none has ever existed.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub anchor: Option<u64>,
    pub requested: Option<u64>,
    pub watch: Watched,
}

fn live(r: &ReviewObs) -> bool {
    r.state != State::Closed
}

/// The state to carry, and whether to open the next scheduled review.
pub fn decide(carry: &Carry, snap: &Snapshot, now: u64) -> (Carry, bool) {
    let mut next = carry.clone();
    next.anchor.get_or_insert(now);
    let open = snap.blocker.is_none() && now >= snap.due_at && carry.requested != Some(snap.due_at);
    if open {
        next.requested = Some(snap.due_at);
    }
    (next, open)
}

/// Each live review past the stale age, with its line.
fn stale<'a>(
    cfg: &'a CrCadence,
    snap: &'a Snapshot,
    now: u64,
) -> impl Iterator<Item = (u32, String)> + 'a {
    snap.reviews
        .iter()
        .filter(|r| live(r))
        .filter_map(move |r| {
            let age = now.saturating_sub(r.staged_at / 1000);
            (age > cfg.stale_days * DAY).then(|| {
                (
                    r.number,
                    format!("CR {:03} open {} days", r.number, age / DAY),
                )
            })
        })
}

const OPEN_FAILED: &str = "open-failed/";

/// The first moment after `now_ms` at which the snapshot changes what the row does: the next review
/// falling due, or a live review going stale.
fn due_at(cfg: &CrCadence, snap: &Snapshot, now_ms: u64) -> Option<u64> {
    let open = snap
        .blocker
        .is_none()
        .then_some(snap.due_at.saturating_mul(1000));
    let stale = snap.reviews.iter().filter(|r| live(r)).map(|r| {
        r.staged_at
            .saturating_add((cfg.stale_days * DAY + 1) * 1000)
    });
    open.into_iter()
        .chain(stale)
        .filter(|at| *at > now_ms)
        .min()
}

/// What the topics hold after a look: the stale reviews, and a failed open while the next review
/// is still owed.
fn standing(cfg: &CrCadence, watch: &Watched, snap: &Snapshot, now: u64) -> Vec<Standing> {
    let owed = snap.blocker.is_none() && now >= snap.due_at;
    let failed = watch
        .held
        .iter()
        .filter(|h| owed && h.id.starts_with(OPEN_FAILED))
        .cloned();
    stale(cfg, snap, now)
        .map(|(n, line)| watch.kept(&format!("stale/{n}"), &format!("cr-{n:03}"), || line))
        .chain(failed)
        .collect()
}

/// What the topics hold after an open ended: `failure` replaces whatever the last one said.
fn after_open(watch: &Watched, failure: Option<(&str, &str)>) -> Vec<Standing> {
    let mut held: Vec<Standing> = watch
        .held
        .iter()
        .filter(|h| !h.id.starts_with(OPEN_FAILED))
        .cloned()
        .collect();
    held.extend(failure.map(|(why, line)| {
        watch.kept(&watch_topics::digest_id(OPEN_FAILED, why), "all", || {
            line.to_string()
        })
    }));
    held
}

/// `cr open`'s first line is `<NNN> <unit>`.
fn staged_line(out: &str) -> String {
    let number = out.split_whitespace().next().unwrap_or("???");
    format!("CR {number} staged (scheduled): seal with cr seal --review {number}")
}

impl CrCadence {
    pub fn registration(self) -> Registration {
        Registration::new(NAME, self)
    }

    pub fn boot() -> (&'static str, &'static str, EventKind) {
        ("cr-cadence/boot", STREAM, EventKind::new(TICK, ""))
    }
}

fn state(c: &Carry) -> Command {
    Command::Emit(EventKind::new(
        STATE_TAG,
        &serde_json::to_string(c).unwrap_or_default(),
    ))
}

impl Handler for CrCadence {
    fn interests(&self) -> &[EventKindTag] {
        &[TICK, EFFECT_SUCCEEDED, EFFECT_FAILED, EFFECT_TIMED_OUT]
    }

    fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        if ev.stream.0 != STREAM {
            return vec![];
        }
        let now = ev.at / 1000;
        let carry = carried::<Carry>(view, &ev.stream, STATE_TAG);
        if ev.kind.tag == TICK {
            let input = watch_topics::asked_with(
                serde_json::to_value(&carry).unwrap_or_default(),
                NAME,
                &carry.watch.published,
            );
            return vec![
                Command::Probe(EffectSpec::probe(OBSERVE, input, OBSERVE_DEADLINE_MS)),
                Command::Timer {
                    at: ev.at + self.interval_ms,
                    kind: EventKind::new(TICK, ""),
                },
            ];
        }
        if let Some(again) = watch_topics::again(view, ev, &carry.watch.published) {
            return vec![Command::Effect(again)];
        }
        if answers_observe(view, ev, OBSERVE) {
            let Some(snap) = (ev.kind.tag == EFFECT_SUCCEEDED)
                .then(|| serde_json::from_str::<Snapshot>(&ev.kind.body).ok())
                .flatten()
            else {
                return vec![];
            };
            let (mut next, open) = decide(&carry, &snap, now);
            let change = next
                .watch
                .pass(NAME, standing(self, &carry.watch, &snap, now), ev.at);
            ctx.event()
                .set("cr_cadence.held", next.watch.held.len() as u64);
            let mut cmds = vec![];
            if next != carry {
                cmds.push(state(&next));
            }
            if open {
                cmds.push(Command::Effect(EffectSpec::keyed(
                    OPEN,
                    format!("{NAME}:open:{}", snap.due_at),
                    String::new(),
                    OPEN_DEADLINE_MS,
                )));
            }
            cmds.extend(change.map(Command::Effect));
            cmds.extend(due_at(self, &snap, ev.at).map(|at| Command::Due { at }));
            return cmds;
        }
        if answered_effect(view, ev).as_deref() != Some(OPEN) {
            return vec![];
        }
        if ev.kind.tag == EFFECT_SUCCEEDED {
            let staged = staged_line(&ev.kind.body);
            let mut next = carry.clone();
            let change = next.watch.pass(NAME, after_open(&carry.watch, None), ev.at);
            let mut cmds = if next == carry {
                vec![]
            } else {
                vec![state(&next)]
            };
            cmds.push(Command::Effect(watch_topics::report(NAME, &staged, ev.at)));
            cmds.extend(change.map(Command::Effect));
            return cmds;
        }
        let why = if ev.kind.tag == EFFECT_FAILED {
            ev.kind.body.trim()
        } else {
            "timed out"
        };
        let line = format!("cr open --count 1 --scheduled failed: {why}");
        let mut retry = Carry {
            requested: None,
            ..carry.clone()
        };
        let change = retry
            .watch
            .pass(NAME, after_open(&carry.watch, Some((why, &line))), ev.at);
        let mut cmds = vec![state(&retry)];
        cmds.extend(change.map(Command::Effect));
        cmds.push(Command::Due {
            at: ev.at + self.interval_ms,
        });
        cmds
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DUE: u64 = 10 * DAY;

    fn cfg() -> CrCadence {
        CrCadence {
            interval_ms: 300_000,
            stale_days: 7,
        }
    }

    fn rev(number: u32, kind: Kind, state: State) -> ReviewObs {
        ReviewObs {
            number,
            kind,
            state,
            staged_at: (DUE - DAY) * 1000,
            closed_at: (state == State::Closed).then_some((DUE - 3600) * 1000),
        }
    }

    fn snap(reviews: Vec<ReviewObs>) -> Snapshot {
        Snapshot::new(reviews, DUE)
    }

    fn opens(carry: &Carry, s: &Snapshot, now: u64) -> bool {
        decide(carry, s, now).1
    }

    #[test_id(tc3yjth)]
    #[test]
    fn an_open_scheduled_review_is_never_followed_by_another() {
        let s = snap(vec![rev(1, Kind::Scheduled, State::Open)]);
        for now in [0, DUE, DUE + 30 * DAY] {
            assert!(!opens(&Carry::default(), &s, now), "now={now}");
        }
        for st in [State::Staged, State::Published] {
            assert!(!opens(
                &Carry::default(),
                &snap(vec![rev(1, Kind::Scheduled, st)]),
                DUE
            ));
        }
    }

    #[test_id(tbesfb6)]
    #[test]
    fn a_staged_scheduled_review_past_the_due_epoch_does_not_open_another_and_names_itself_as_the_blocker(
    ) {
        let s = snap(vec![
            rev(1, Kind::Scheduled, State::Closed),
            rev(2, Kind::Scheduled, State::Staged),
        ]);
        assert_eq!(s.blocker, Some((2, State::Staged)));
        assert!(!opens(&Carry::default(), &s, DUE + DAY));
    }

    #[test_id(tcx3t16)]
    #[test]
    fn a_closed_scheduled_review_is_followed_at_the_due_epoch_and_once() {
        let s = snap(vec![rev(1, Kind::Scheduled, State::Closed)]);
        assert!(!opens(&Carry::default(), &s, DUE - 1));
        let (carry, open) = decide(&Carry::default(), &s, DUE);
        assert!(open);
        assert!(
            !opens(&carry, &s, DUE + 300),
            "the same snapshot at the next tick opens nothing"
        );
    }

    #[test_id(tc9ash9)]
    #[test]
    fn an_on_demand_review_neither_counts_toward_the_one_nor_delays_it() {
        let s = snap(vec![rev(1, Kind::OnDemand, State::Open)]);
        assert!(opens(&Carry::default(), &s, DUE));
        let s = snap(vec![
            rev(1, Kind::Scheduled, State::Closed),
            rev(2, Kind::OnDemand, State::Open),
        ]);
        assert!(opens(&Carry::default(), &s, DUE));
    }

    fn stale_lines(s: &Snapshot, now: u64) -> Vec<String> {
        stale(&cfg(), s, now).map(|(_, line)| line).collect()
    }

    #[test_id(tk7qaej)]
    #[test]
    fn a_review_past_the_stale_days_is_stale() {
        let mut r = rev(4, Kind::OnDemand, State::Open);
        r.staged_at = (100 * DAY - 8 * DAY - 5) * 1000;
        assert_eq!(
            stale_lines(&snap(vec![r]), 100 * DAY),
            ["CR 004 open 8 days"]
        );
    }

    #[test_id(t44559n)]
    #[test]
    fn a_review_staged_in_milliseconds_eight_days_before_the_tick_is_stale() {
        let tick_ms: u64 = 100 * DAY * 1000;
        let mut r = rev(4, Kind::OnDemand, State::Open);
        r.staged_at = tick_ms - 8 * DAY * 1000;
        assert_eq!(
            stale_lines(&snap(vec![r]), tick_ms / 1000),
            ["CR 004 open 8 days"]
        );
    }

    #[test_id(tx0mq28)]
    #[test]
    fn a_closed_or_young_review_is_not_reported() {
        let mut old_closed = rev(1, Kind::OnDemand, State::Closed);
        old_closed.staged_at = 0;
        let mut young = rev(2, Kind::OnDemand, State::Open);
        young.staged_at = (100 * DAY - 7 * DAY) * 1000;
        assert!(stale_lines(&snap(vec![old_closed, young]), 100 * DAY).is_empty());
    }

    #[test_id(t337tcl)]
    #[test]
    fn the_staged_line_names_the_review_cr_printed() {
        assert_eq!(
            staged_line("007 mod:cr\nseal with: cr seal --review 007 < comments.json\n"),
            "CR 007 staged (scheduled): seal with cr seal --review 007"
        );
    }

    #[test_id(tkffaoo)]
    #[test]
    fn a_stale_review_publishes_the_condition_on_its_topic() {
        let mut r = rev(4, Kind::OnDemand, State::Open);
        r.staged_at = 0;
        let world = serde_json::to_string(&Snapshot::new(vec![r], u64::MAX)).unwrap();
        let mut rig = runtime::taskrig::TaskRig::new(1, cfg().registration())
            .unwrap()
            .double(OBSERVE, move |_| Ok(world.clone()));
        rig.clock.advance_to(8 * DAY * 1000 + 5000);
        let (_, stream, kind) = CrCadence::boot();
        rig.tick(stream, kind).unwrap();
        let [change] = &watch_topics::asked(&rig)[..] else {
            panic!("one publish")
        };
        assert_eq!(
            (
                change.prefix.as_str(),
                change.set.keys().map(String::as_str).collect::<Vec<_>>()
            ),
            (&*format!("watch/{NAME}"), vec!["cr-004"])
        );
        assert_eq!(change.set["cr-004"].text, "CR 004 open 8 days");
        watch_topics::assert_next_observe_carries(&mut rig, OBSERVE, change);
    }

    #[test_id(tqutl6a)]
    #[test]
    fn a_staged_review_publishes_one_event() {
        let world =
            serde_json::to_string(&snap(vec![rev(1, Kind::Scheduled, State::Closed)])).unwrap();
        let mut rig = runtime::taskrig::TaskRig::new(1, cfg().registration())
            .unwrap()
            .double(OBSERVE, move |_| Ok(world.clone()))
            .double(OPEN, |_| Ok("007 mod:cr".into()));
        rig.clock.advance_to(DUE * 1000);
        let (_, stream, kind) = CrCadence::boot();
        rig.tick(stream, kind).unwrap();
        let events: Vec<_> = watch_topics::asked(&rig)
            .into_iter()
            .filter_map(|c| c.event)
            .collect();
        let [event] = &events[..] else {
            panic!("one event: {events:?}")
        };
        assert_eq!(
            event.text,
            "CR 007 staged (scheduled): seal with cr seal --review 007"
        );
    }

    #[test_id(tejn65y)]
    #[test]
    fn a_failed_open_is_held_while_the_review_is_owed_and_cleared_when_it_is_not() {
        use std::sync::{Arc, Mutex};
        let owed = snap(vec![rev(1, Kind::Scheduled, State::Closed)]);
        let world = Arc::new(Mutex::new(serde_json::to_string(&owed).unwrap()));
        let seen = world.clone();
        let mut rig = runtime::taskrig::TaskRig::new(1, cfg().registration())
            .unwrap()
            .double(OBSERVE, move |_| Ok(seen.lock().unwrap().clone()))
            .double(OPEN, |_| Err("no unit left".into()));
        rig.clock.advance_to(DUE * 1000);
        let (_, stream, kind) = CrCadence::boot();
        rig.tick(stream, kind).unwrap();
        rig.advance(cfg().interval_ms * 2).unwrap();
        let held: Vec<_> = watch_topics::asked(&rig)
            .into_iter()
            .filter(|c| c.event.is_none())
            .collect();
        let [set] = &held[..] else {
            panic!("one set while it keeps failing: {held:?}")
        };
        assert_eq!(
            set.set["all"].text,
            "cr open --count 1 --scheduled failed: no unit left"
        );
        *world.lock().unwrap() =
            serde_json::to_string(&snap(vec![rev(2, Kind::Scheduled, State::Open)])).unwrap();
        rig.advance(cfg().interval_ms).unwrap();
        assert_eq!(
            watch_topics::asked(&rig).last().unwrap().clear,
            vec!["all".to_string()]
        );
    }

    #[test_id(tm34h0p)]
    #[test]
    fn a_successful_open_clears_the_failure() {
        let mut watch = Watched::default();
        watch.pass(
            NAME,
            after_open(&Watched::default(), Some(("why", "line"))),
            1,
        );
        assert!(watch.published.contains_key("all"));
        watch.pass(NAME, after_open(&watch, None), 2);
        assert!(watch.published.is_empty());
    }

    #[test_id(tbfsq1k)]
    #[test]
    fn a_failed_open_with_a_very_long_error_still_holds_its_own_condition() {
        let why = "e".repeat(40_000);
        let mut watch = Watched::default();
        watch.pass(
            NAME,
            after_open(&Watched::default(), Some((&why, "cr open failed"))),
            1,
        );
        assert_eq!(watch.published["all"].text, "cr open failed");
        let owed = snap(vec![rev(1, Kind::Scheduled, State::Closed)]);
        assert_eq!(
            standing(&cfg(), &watch, &owed, DUE),
            watch.held,
            "the next look still finds it"
        );
    }

    fn due_rig_over(
        world: String,
        open: Result<&'static str, &'static str>,
    ) -> runtime::taskrig::TaskRig {
        let rig = crate::watchers::due_rig(cfg().registration(), 1000)
            .double(OBSERVE, move |_| Ok(world.clone()))
            .double(OPEN, move |_| {
                open.map(str::to_string).map_err(str::to_string)
            });
        let (_, stream, kind) = CrCadence::boot();
        let mut rig = rig;
        rig.tick(stream, kind).unwrap();
        rig
    }

    #[test_id(t6pwvlp)]
    #[test]
    fn a_snapshot_due_at_t_runs_the_open_at_t_and_not_before() {
        let world =
            serde_json::to_string(&snap(vec![rev(1, Kind::Scheduled, State::Closed)])).unwrap();
        let mut rig = due_rig_over(world, Ok("007 mod:cr"));
        rig.advance(DUE * 1000 - 1).unwrap();
        assert_eq!(
            (
                crate::watchers::asked_for(&rig, OBSERVE),
                crate::watchers::asked_for(&rig, OPEN)
            ),
            (1, 0),
            "nothing before the due epoch"
        );
        rig.advance(1).unwrap();
        assert_eq!(
            (
                crate::watchers::asked_for(&rig, OBSERVE),
                crate::watchers::asked_for(&rig, OPEN)
            ),
            (2, 1)
        );
    }

    #[test_id(t8jav17)]
    #[test]
    fn a_live_review_is_looked_at_again_when_it_goes_stale_and_not_before() {
        let mut r = rev(4, Kind::OnDemand, State::Open);
        r.staged_at = 0;
        let world = serde_json::to_string(&Snapshot::new(vec![r], u64::MAX / 2000)).unwrap();
        let mut rig = due_rig_over(world, Ok(""));
        let stale_at = (7 * DAY + 1) * 1000;
        rig.advance(stale_at - 1).unwrap();
        assert_eq!(crate::watchers::asked_for(&rig, OBSERVE), 1);
        rig.advance(1).unwrap();
        assert_eq!(crate::watchers::asked_for(&rig, OBSERVE), 2);
    }

    #[test_id(tj0x15n)]
    #[test]
    fn a_failed_open_is_tried_again_at_the_failure_plus_the_cadence_and_not_before() {
        let world =
            serde_json::to_string(&snap(vec![rev(1, Kind::Scheduled, State::Closed)])).unwrap();
        let mut rig = due_rig_over(world, Err("no unit left"));
        rig.advance(DUE * 1000).unwrap();
        assert_eq!(crate::watchers::asked_for(&rig, OPEN), 1);
        rig.advance(cfg().interval_ms - 1).unwrap();
        assert_eq!(
            crate::watchers::asked_for(&rig, OPEN),
            1,
            "not before the cadence"
        );
        rig.advance(1).unwrap();
        assert_eq!(crate::watchers::asked_for(&rig, OPEN), 2);
    }
}
