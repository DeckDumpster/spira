//! The scheduler's side of the decider contract: the handler that calls a [`Decider`] with the
//! event, the time and the facts the scheduler fetched, and runs what it answers.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;

use decider::{
    Ask, Asked, Decider, Decision, Effect, Facts, Input, Outcome, Root, Row, Values, Watch, Wiki,
};
use runtime::event::*;
use runtime::rows::Part;

use crate::answers::{answered_spec, carried, lost_at_restart};
use crate::watch_topics;

/// Where a decider's turns and carry live on the journal.
#[derive(Clone, Copy)]
pub struct Wiring {
    pub stream: &'static str,
    /// The tag of the wake the decider's own timer arms and its boot tick carries.
    pub wake: EventKindTag,
    /// The tag its carried state is emitted under.
    pub state: EventKindTag,
    /// The source program that publishes the facts the decider asks for with [`Ask::published`];
    /// none for a decider whose facts the scheduler fetches itself.
    pub source: Option<&'static str>,
}

/// What a message to a source program may wait: the most the scheduler allows.
const READ_DEADLINE_MS: u64 = runtime::programs::DEADLINE_MAX_MS;

pub struct Decides<D: Decider> {
    decider: D,
    config: D::Config,
    wiring: Wiring,
    interests: Vec<EventKindTag>,
}

/// What a turn is called with: the event, and the facts or the reason there are none.
struct Turn {
    event: decider::Event,
    facts: Option<Result<Facts, String>>,
}

impl<D: Decider> Decides<D> {
    pub fn new(decider: D, config: D::Config, wiring: Wiring) -> Self {
        Decides {
            decider,
            config,
            wiring,
            interests: match wiring.source {
                Some(_) => vec![
                    wiring.wake,
                    EFFECT_SUCCEEDED,
                    EFFECT_FAILED,
                    EFFECT_TIMED_OUT,
                ],
                None => vec![wiring.wake, EFFECT_TIMED_OUT],
            },
        }
    }

    /// The effect that asks the source program for the fact `ask` names.
    fn read(&self, ask: &Ask) -> Option<EffectSpec> {
        let (program, fact) = self.wiring.source.zip(ask.published())?;
        Some(EffectSpec::keyed(
            runtime::programs::effect_name(program, fact),
            runtime::programs::effect_name(program, fact),
            "",
            READ_DEADLINE_MS,
        ))
    }

    fn reads(&self) -> Vec<EffectSpec> {
        self.decider
            .declares()
            .iter()
            .filter_map(|a| self.read(a))
            .collect()
    }

    fn turn(&self, view: &Projection, ev: &Event) -> Option<Turn> {
        let reads = self.reads();
        if ev.kind.tag == self.wiring.wake {
            return reads.is_empty().then_some(Turn {
                event: decider::Event::Woke,
                facts: None,
            });
        }
        let spec = answered_spec(view, ev)?;
        if reads.iter().any(|r| r.name == spec.name) {
            return Some(self.answer_to_read(ev, spec));
        }
        (ev.kind.tag == EFFECT_TIMED_OUT).then(|| Turn {
            event: decider::Event::Answered {
                asked: Asked {
                    name: spec.name,
                    input: spec.input,
                },
                outcome: Outcome::TimedOut {
                    lost_at_restart: lost_at_restart(ev),
                },
            },
            facts: None,
        })
    }

    /// A source program's answer is the fact the decider asked for; its failure is the reason
    /// there is none.
    fn answer_to_read(&self, ev: &Event, spec: EffectSpec) -> Turn {
        let failed = |why: String, outcome: Outcome| Turn {
            event: decider::Event::Answered {
                asked: Asked {
                    name: spec.name.clone(),
                    input: spec.input.clone(),
                },
                outcome,
            },
            facts: Some(Err(why)),
        };
        match ev.kind.tag.as_str() {
            EFFECT_SUCCEEDED => match serde_json::from_str::<Wiki>(&ev.kind.body) {
                Ok(wiki) => Turn {
                    event: decider::Event::Woke,
                    facts: Some(Ok(Facts {
                        wiki: Some(wiki),
                        ..Facts::default()
                    })),
                },
                Err(e) => {
                    let why = format!("{} answered {:?}: {e}", spec.name, ev.kind.body);
                    failed(why.clone(), Outcome::Failed(why))
                }
            },
            EFFECT_FAILED => failed(ev.kind.body.clone(), Outcome::Failed(ev.kind.body.clone())),
            _ => failed(
                ev.kind.body.clone(),
                Outcome::TimedOut {
                    lost_at_restart: lost_at_restart(ev),
                },
            ),
        }
    }

    fn commands(&self, decision: &Decision<D::State>, carried: &D::State, at: u64) -> Vec<Command> {
        let mut cmds = vec![];
        if &decision.carry != carried {
            cmds.push(Command::Emit(EventKind::new(
                self.wiring.state,
                &serde_json::to_string(&decision.carry).unwrap_or_default(),
            )));
        }
        for effect in &decision.effects {
            cmds.push(Command::Effect(match effect {
                Effect::Publish(change) => watch_topics::effect(change, at),
                Effect::Request(r) => EffectSpec::keyed(&r.name, &r.key, &r.input, r.deadline_ms),
            }));
        }
        cmds.extend(decision.next_wake_ms.map(|at| Command::Timer {
            at,
            kind: EventKind::new(self.wiring.wake, ""),
        }));
        cmds
    }
}

/// `text` as a string that lives as long as the process, one for each distinct text.
fn interned(text: String) -> &'static str {
    static POOL: Mutex<BTreeMap<String, &'static str>> = Mutex::new(BTreeMap::new());
    let mut pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
    pool.entry(text)
        .or_insert_with_key(|k| Box::leak(k.clone().into_boxed_str()))
}

impl Wiring {
    /// Where the decider `name` lives: its stream, wake and state tags are derived from the name.
    pub fn derived(name: &str, source: Option<&str>) -> Wiring {
        Wiring {
            stream: interned(format!("watch.{name}")),
            wake: interned(format!("{name}.tick")),
            state: interned(format!("{name}.state")),
            source: source.map(|s| interned(s.to_string())),
        }
    }
}

/// The tick the decider `name` is woken with at boot: (id, stream, kind).
pub fn boot(name: &str) -> (&'static str, &'static str, EventKind) {
    let wiring = Wiring::derived(name, None);
    (
        interned(format!("{name}/boot")),
        wiring.stream,
        EventKind::new(wiring.wake, ""),
    )
}

fn parts<D: Decider>() -> Vec<Part> {
    D::ROWS
        .iter()
        .map(|r| match *r {
            Row::Field(name) => Part::Field(name),
            Row::Map(name) => Part::Map { name, drop: &[] },
        })
        .collect()
}

fn split<D: Decider>(body: &str) -> BTreeMap<String, String> {
    if D::ROWS.is_empty() {
        return runtime::rows::split_whole(body);
    }
    runtime::rows::split(body, &parts::<D>())
}

fn join<D: Decider>(rows: &BTreeMap<String, String>) -> String {
    if D::ROWS.is_empty() {
        return runtime::rows::join_whole(rows);
    }
    runtime::rows::join(rows, &parts::<D>())
}

/// The values of `keys` among `config`, for the decider `name`'s [`Decider::configure`].
fn configured<D: Decider>(name: &str, keys: &[&str], config: &BTreeMap<String, String>) -> D::Config {
    let values = keys.iter().map(|k| {
        let value = config.get(*k).map(String::as_str);
        (
            *k,
            value.unwrap_or_else(|| panic!("{name}: {k} is not in the settings — refusing")),
        )
    });
    D::configure(&Values::of(values)).unwrap_or_else(|e| panic!("{name}: {e}"))
}

/// The source program a decider's reads go to: the program whose message one of its declared
/// `effects` is. A decider asking for a fact no program publishes has none; one asking for a fact
/// no declared effect names is refused.
fn source_of(name: &str, asks: &[Ask], effects: &[&str]) -> Option<String> {
    let mut source = None;
    for fact in asks.iter().filter_map(Ask::published) {
        let program = effects
            .iter()
            .find_map(|e| e.strip_suffix(fact)?.strip_suffix('.'))
            .unwrap_or_else(|| panic!("{name}: it asks for {fact}, which no declared effect reads — refusing"));
        source = Some(program.to_string());
    }
    source
}

/// The registration of the decider `D` declared as `name` with `keys` and `effects`: its config
/// keys' values are taken from `config` and handed to [`Decider::configure`], whose refusal stops
/// the start naming the task.
pub fn registration<D: Decider + Default + 'static>(
    name: &str,
    keys: &[&str],
    effects: &[&str],
    config: &BTreeMap<String, String>,
) -> Registration {
    let configured = configured::<D>(name, keys, config);
    let decider = D::default();
    let asks: Vec<Ask> = decider
        .declares()
        .iter()
        .filter(|a| a.published().is_none())
        .copied()
        .collect();
    let wiring = Wiring::derived(name, source_of(name, decider.declares(), effects).as_deref());
    Registration::new(name, Decides::new(decider, configured, wiring))
        .with_facts(&asks)
        .with_rows(RowCodec {
            stream: wiring.stream,
            also: &[],
            tag: wiring.state,
            split: split::<D>,
            join: join::<D>,
        })
}

/// The least time between two turns of the decider `D` declared as `name` with `keys`.
pub fn min_gap_ms<D: Decider>(name: &str, keys: &[&str], config: &BTreeMap<String, String>) -> u64 {
    D::min_gap_ms(&configured::<D>(name, keys, config))
}

/// The files and directories the decider `D` watches, resolved under the roots `s` knows. A root
/// the settings leave empty names none.
pub fn watched<D: Decider, S: crate::Settings>(s: &S) -> Vec<PathBuf> {
    let root = |root: Root| -> Option<PathBuf> {
        let dir = match root {
            Root::Wiki => s.wiki(),
            Root::Run => s.run_dir(),
            Root::Queue => s.queue_dir(),
        };
        Some(dir.to_path_buf()).filter(|d| !d.as_os_str().is_empty())
    };
    let mut out = vec![];
    for watch in D::WATCHES {
        match *watch {
            Watch::Tree(r) => out.extend(root(r).iter().flat_map(|d| crate::dirs::dirs_under(d))),
            Watch::File(r, path) => out.extend(root(r).map(|d| d.join(path))),
        }
    }
    out
}

impl<D: Decider> Handler for Decides<D> {
    fn interests(&self) -> &[EventKindTag] {
        &self.interests
    }

    fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        if ev.stream.0 != self.wiring.stream {
            return vec![];
        }
        if ev.kind.tag == self.wiring.wake {
            let reads = self.reads();
            if !reads.is_empty() {
                return reads.into_iter().map(Command::Effect).collect();
            }
        }
        let Some(turn) = self.turn(view, ev) else {
            return vec![];
        };
        let event = turn.event;
        let carried_state: D::State = carried(view, &ev.stream, self.wiring.state);
        let none = Facts::default();
        let facts = match (&turn.facts, ctx.facts()) {
            (Some(Ok(facts)), _) => Ok(facts),
            (Some(Err(why)), _) => Err(why.as_str()),
            (None, None) => Ok(&none),
            (None, Some(Ok(facts))) => Ok(facts),
            (None, Some(Err(why))) => Err(why.as_str()),
        };
        let decision = self.decider.decide(&Input {
            event: &event,
            now_ms: ctx.now(),
            facts,
            carried: &carried_state,
            config: &self.config,
        });
        self.commands(&decision, &carried_state, ctx.now())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tqd6012)]
    #[test]
    fn the_program_a_decider_reads_from_is_the_one_whose_message_its_declaration_names() {
        let asks = [Ask::LiveLifecycle, Ask::WikiDirty];
        let effects = ["watch.publish", "source-disk.wiki.dirty"];
        assert_eq!(
            source_of("d", &asks, &effects).as_deref(),
            Some("source-disk")
        );
        assert_eq!(source_of("d", &[Ask::LiveLifecycle], &effects), None);
        let refused = std::panic::catch_unwind(|| source_of("d", &asks, &["watch.publish"]));
        let why = *refused.unwrap_err().downcast::<String>().unwrap();
        assert!(why.contains("wiki.dirty") && why.starts_with("d:"), "{why}");
    }

    #[test_id(twyl67s)]
    #[test]
    fn a_decider_watches_the_paths_it_names_under_the_roots_and_none_under_a_root_left_empty() {
        let pinned = crate::fixture::Pins::of(&[]);
        assert_eq!(
            watched::<Watching, _>(&pinned),
            [PathBuf::from("wiki").join("x")]
        );
        assert!(watched::<Watching, _>(&Unset).is_empty());
    }

    struct Unset;

    impl crate::Settings for Unset {
        fn task_config(&self) -> &BTreeMap<String, String> {
            static NONE: BTreeMap<String, String> = BTreeMap::new();
            &NONE
        }
        fn run_dir(&self) -> &std::path::Path {
            std::path::Path::new("")
        }
        fn queue_dir(&self) -> &std::path::Path {
            std::path::Path::new("")
        }
        fn repo_map(&self) -> &std::path::Path {
            std::path::Path::new("")
        }
        fn wiki(&self) -> &std::path::Path {
            std::path::Path::new("")
        }
        fn observing(&self, _: &str) -> bool {
            false
        }
    }

    #[derive(Default)]
    struct Watching;

    impl Decider for Watching {
        type State = ();
        type Config = ();
        const WATCHES: &'static [Watch] = &[Watch::Tree(Root::Wiki), Watch::File(Root::Wiki, "x")];

        fn configure(_: &Values) -> Result<(), String> {
            Ok(())
        }

        fn declares(&self) -> &[Ask] {
            &[]
        }

        fn decide(&self, _: &Input<'_, (), ()>) -> Decision<()> {
            Decision {
                effects: vec![],
                carry: (),
                next_wake_ms: None,
            }
        }
    }
}
