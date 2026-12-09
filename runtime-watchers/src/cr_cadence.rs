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
use task_kernel::watch_topics::{self, Standing, Watched};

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
