//! MOOT ASK: an open ask the store already settles, because an item on its `work-bead:` label
//! is over or a design page it names is approved. Closes nothing: whoever reads the line runs
//! its `resolve`, which closes an ask with or without an ask row, quoting what decided it.
//! Topic: a condition per (ask, fact), retained on `watch/asks/<ask id>-<hash of the fact>`
//! from the pass that first reads the fact until the ask is no longer open. A row holds what
//! fits one store column (`watch_topics::bounded`): pairs past that are counted as "and N more"
//! and each is named once closing earlier asks makes room.

use std::collections::BTreeSet;

use runtime::event::*;
use runtime::rows::Part;
use serde::{Deserialize, Serialize};

use super::{answers_observe, carried};
use crate::watch_topics::{self, Standing, Watched};

pub const STREAM: &str = "watch.asks";
pub const TICK: EventKindTag = "asks.tick";
pub const STATE: EventKindTag = "asks.state";
pub const OBSERVE: &str = "asks.observe";
pub const NAME: &str = "asks";

const ROW_PARTS: &[Part] = &[Part::Field("watch")];

const DEADLINE_MS: u64 = 10_000;
const LINE_CHARS: usize = 170;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asks {
    pub interval_ms: u64,
}

/// `open` is the id of every open ask; `moot` is (ask id, fact) for each fact that settles one.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub open: BTreeSet<String>,
    #[serde(default)]
    pub moot: Vec<(String, String)>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub watch: Watched,
}

fn moot_line(id: &str, fact: &str) -> String {
    // The command precedes the fact so that the cut can only shorten the fact.
    format!("MOOT ASK {id}: resolve {id} \"<what decided it>\" — {fact}")
        .chars()
        .take(LINE_CHARS)
        .collect()
}

/// What the topics hold after this pass, each condition's id being "<ask id> <fact>". One is
/// held while its ask is open, read again or not: a page unreadable for one pass would
/// otherwise end it and then say it twice.
fn standing(watch: &Watched, snap: &Snapshot) -> Vec<Standing> {
    let open = |id: &str| {
        id.split_once(' ')
            .is_some_and(|(ask, _)| snap.open.contains(ask))
    };
    let mut held: Vec<Standing> = watch
        .held
        .iter()
        .filter(|h| watch_topics::counted(h).is_none() && open(&h.id))
        .cloned()
        .collect();
    for (ask, fact) in &snap.moot {
        let id = format!("{ask} {fact}");
        if open(&id) && !held.iter().any(|h| h.id == id) {
            held.push(Standing {
                subject: format!("{ask}-{:016x}", fnv1a(fact)),
                line: moot_line(ask, fact),
                id,
            });
        }
    }
    held
}

impl Asks {
    pub fn registration(self) -> Registration {
        Registration::new(NAME, self).with_rows(runtime::row_codec!(STREAM, STATE, ROW_PARTS))
    }

    pub fn boot() -> (&'static str, &'static str, EventKind) {
        ("asks/boot", STREAM, EventKind::new(TICK, ""))
    }
}

impl Handler for Asks {
    fn interests(&self) -> &[EventKindTag] {
        &[TICK, EFFECT_SUCCEEDED, EFFECT_TIMED_OUT]
    }

    fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        if ev.stream.0 != STREAM {
            return vec![];
        }
        let carry = carried::<Carry>(view, &ev.stream, STATE);
        if ev.kind.tag == TICK {
            return vec![
                Command::Probe(EffectSpec::probe(
                    OBSERVE,
                    carry.watch.input(NAME),
                    DEADLINE_MS,
                )),
                Command::Timer {
                    at: ev.at + self.interval_ms,
                    kind: EventKind::new(TICK, ""),
                },
            ];
        }
        if let Some(again) = watch_topics::again(view, ev, &carry.watch.published) {
            return vec![Command::Effect(again)];
        }
        if ev.kind.tag != EFFECT_SUCCEEDED || !answers_observe(view, ev, OBSERVE) {
            return vec![];
        }
        let Ok(snap) = serde_json::from_str::<Snapshot>(&ev.kind.body) else {
            return vec![];
        };
        let mut next = carry.clone();
        let change = next.watch.pass(NAME, standing(&carry.watch, &snap), ev.at);
        ctx.event().set("asks.held", next.watch.held.len() as u64);
        let mut cmds = vec![];
        if next != carry {
            cmds.push(Command::Emit(EventKind::new(
                STATE,
                &serde_json::to_string(&next).unwrap_or_default(),
            )));
        }
        cmds.extend(change.map(Command::Effect));
        cmds
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ITEM: &str = "its item sp-w is LANDED";
    const DESIGN: &str = "its design wiki/projects/zed/designs/alpha.md is status approved";

    fn snap(open: &[&str], moot: &[(&str, &str)]) -> Snapshot {
        Snapshot {
            open: open.iter().map(|i| i.to_string()).collect(),
            moot: moot
                .iter()
                .map(|(i, f)| (i.to_string(), f.to_string()))
                .collect(),
        }
    }

    /// One pass: the lines it newly says.
    fn pass(watch: &mut Watched, s: &Snapshot) -> Vec<String> {
        let next = standing(watch, s);
        let spec = watch.pass(NAME, next, 1000);
        spec.map(|e| {
            serde_json::from_str::<watch_topics::Change>(&e.input)
                .unwrap()
                .set
                .into_values()
                .map(|v| v.text)
                .collect()
        })
        .unwrap_or_default()
    }

    fn line(id: &str, fact: &str) -> String {
        format!("MOOT ASK {id}: resolve {id} \"<what decided it>\" — {fact}")
            .chars()
            .take(170)
            .collect()
    }

    fn said_once_cleared_and_said_again(fact: &str) {
        let mut watch = Watched::default();
        assert!(
            pass(&mut watch, &snap(&["sp-a"], &[])).is_empty(),
            "control: no fact, nothing said"
        );
        let settled = snap(&["sp-a"], &[("sp-a", fact)]);
        assert_eq!(pass(&mut watch, &settled), [line("sp-a", fact)]);
        assert!(pass(&mut watch, &settled).is_empty(), "a second tick");
        assert!(pass(&mut watch, &snap(&[], &[])).is_empty());
        assert!(
            watch.held.is_empty() && watch.published.is_empty(),
            "a closed ask is cleared: {watch:?}"
        );
        assert_eq!(pass(&mut watch, &settled), [line("sp-a", fact)], "reopened");
    }

    #[test_id(tvu4vxy)]
    #[test]
    fn an_ask_whose_item_is_over_is_said_once_until_it_closes() {
        said_once_cleared_and_said_again(ITEM);
    }

    #[test_id(t9qvjxu)]
    #[test]
    fn an_ask_whose_design_is_approved_is_said_once_until_it_closes() {
        said_once_cleared_and_said_again(DESIGN);
    }

    #[test_id(tl8i11n)]
    #[test]
    fn a_fact_already_true_on_the_first_pass_is_said() {
        assert_eq!(
            pass(&mut Watched::default(), &snap(&["sp-a"], &[("sp-a", ITEM)])),
            [line("sp-a", ITEM)]
        );
    }

    #[test_id(t3j27en)]
    #[test]
    fn a_second_fact_on_one_ask_does_not_say_the_first_again() {
        let mut watch = Watched::default();
        pass(&mut watch, &snap(&["sp-a"], &[("sp-a", ITEM)]));
        assert_eq!(
            pass(
                &mut watch,
                &snap(&["sp-a"], &[("sp-a", ITEM), ("sp-a", DESIGN)])
            ),
            [line("sp-a", DESIGN)]
        );
    }

    #[test_id(tuuqh8c)]
    #[test]
    fn a_fact_that_stops_being_read_while_the_ask_is_open_is_not_said_again() {
        let mut watch = Watched::default();
        let settled = snap(&["sp-a"], &[("sp-a", DESIGN)]);
        assert_eq!(pass(&mut watch, &settled).len(), 1, "control");
        assert!(pass(&mut watch, &snap(&["sp-a"], &[])).is_empty());
        assert!(
            pass(&mut watch, &settled).is_empty(),
            "an unreadable page for one tick is not a new fact"
        );
    }

    #[test_id(tfhbaco)]
    #[test]
    fn a_long_line_is_cut_to_170_characters() {
        let fact = "é".repeat(300);
        let said = pass(
            &mut Watched::default(),
            &snap(&["sp-a"], &[("sp-a", &fact)]),
        );
        assert_eq!(said[0].chars().count(), 170);
    }

    #[test_id(tvgrvdt)]
    #[test]
    fn a_moot_mail_only_ask_names_resolve_not_close_ask() {
        let said = pass(&mut Watched::default(), &snap(&["sp-a"], &[("sp-a", ITEM)]));
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(said[0].contains("resolve sp-a \""), "{said:?}");
        assert!(!said[0].contains("close-ask"), "{said:?}");
    }

    #[test_id(td2y2xu)]
    #[test]
    fn the_cut_shortens_the_fact_and_never_the_command() {
        let fact = "é".repeat(300);
        let said = pass(
            &mut Watched::default(),
            &snap(&["sp-a"], &[("sp-a", &fact)]),
        );
        assert!(
            said[0].contains("resolve sp-a \"<what decided it>\""),
            "{said:?}"
        );
        assert_eq!(said[0].chars().count(), 170);
    }

    #[test_id(tajg2eh)]
    #[test]
    fn pairs_past_the_rows_bound_are_counted_and_each_named_once_there_is_room() {
        let ids: Vec<String> = (0..80).map(|n| format!("sp-{n:02}")).collect();
        let all = |open: &[String]| {
            let moot: Vec<(&str, &str)> = open.iter().map(|i| (i.as_str(), ITEM)).collect();
            snap(&open.iter().map(String::as_str).collect::<Vec<_>>(), &moot)
        };
        let mut watch = Watched::default();
        let mut open = ids.clone();
        let mut said = pass(&mut watch, &all(&open));
        let named = said.iter().filter(|l| l.starts_with("MOOT ASK")).count();
        assert!(
            named > 0 && named < ids.len(),
            "control: the pairs pass the bound: {named}"
        );
        assert!(
            said.iter()
                .any(|l| *l == format!("and {} more", ids.len() - named)),
            "{said:?}"
        );
        while !open.is_empty() {
            let held: BTreeSet<String> = watch
                .held
                .iter()
                .filter_map(|h| h.id.split_once(' ').map(|(ask, _)| ask.to_string()))
                .collect();
            open.retain(|i| !held.contains(i));
            said.extend(pass(&mut watch, &all(&open)));
        }
        for id in &ids {
            assert_eq!(
                said.iter().filter(|l| **l == line(id, ITEM)).count(),
                1,
                "{id}"
            );
        }
        assert!(watch.held.is_empty());
    }

    mod on_the_rig {
        use super::*;
        use crate::watchers::WATCH_PUBLISH;
        use runtime::taskrig::{assert_deterministic, assert_silent_tick, TaskRig};
        use std::sync::{Arc, Mutex};

        fn rig_every(interval_ms: u64, seed: u64, world: Arc<Mutex<Snapshot>>) -> TaskRig {
            let (_, stream, kind) = Asks::boot();
            let mut r = TaskRig::new(seed, Asks { interval_ms }.registration())
                .unwrap()
                .double(OBSERVE, move |_| {
                    Ok(serde_json::to_string(&*world.lock().unwrap()).unwrap())
                })
                .double(WATCH_PUBLISH, |l| Ok(l.into()));
            r.tick(stream, kind).unwrap();
            r
        }

        fn moot_world() -> Arc<Mutex<Snapshot>> {
            Arc::new(Mutex::new(snap(&["sp-a"], &[("sp-a", ITEM)])))
        }

        fn carry(r: &TaskRig) -> Carry {
            let journal = r.engine().projection();
            carried::<Carry>(journal, &StreamKey(STREAM.into()), STATE)
        }

        /// The lines the rig has set on its topics, a republish of what is held left out.
        fn said(r: &TaskRig) -> Vec<String> {
            r.requested()
                .iter()
                .filter(|q| q.name == WATCH_PUBLISH && !watch_topics::carries(&q.input))
                .flat_map(|q| {
                    serde_json::from_str::<watch_topics::Change>(&q.input)
                        .unwrap()
                        .set
                        .into_values()
                        .map(|v| v.text)
                })
                .collect()
        }

        #[test_id(t1o4vbe)]
        #[test]
        fn a_moot_ask_is_published_once_across_ticks_and_cleared_when_it_closes() {
            let world = moot_world();
            let mut r = rig_every(60_000, 1, world.clone());
            r.advance(4 * 60_000).unwrap();
            assert!(
                r.requested().iter().filter(|q| q.name == OBSERVE).count() >= 5,
                "five ticks"
            );
            assert_eq!(said(&r), [line("sp-a", ITEM)]);
            assert_eq!(carry(&r).watch.held.len(), 1);
            *world.lock().unwrap() = snap(&[], &[]);
            r.advance(5 * 60_000).unwrap();
            assert!(carry(&r).watch.held.is_empty() && carry(&r).watch.published.is_empty());
            assert_eq!(said(&r).len(), 1, "nothing more is said");
            let cleared: Vec<String> = r
                .requested()
                .iter()
                .filter(|q| q.name == WATCH_PUBLISH)
                .flat_map(|q| {
                    serde_json::from_str::<watch_topics::Change>(&q.input)
                        .unwrap()
                        .clear
                })
                .collect();
            assert_eq!(cleared.len(), 1, "{cleared:?}");
            assert!(cleared[0].starts_with("sp-a-"), "{cleared:?}");
            assert!(r.refused().is_empty());
        }

        #[test_id(t00d91h)]
        #[test]
        fn an_idle_tick_is_silent() {
            let mut r = rig_every(60_000, 1, moot_world());
            assert_silent_tick(&mut r, STREAM);
        }

        #[test_id(tr9vy6s)]
        #[test]
        fn a_day_is_deterministic() {
            assert_deterministic(|seed| rig_every(3_600_000, seed, moot_world()), 1, 1);
        }
    }
}
