//! The scheduler's side of the decider contract: the handler that calls a [`Decider`] with the
//! event, the time and the facts the scheduler fetched, and runs what it answers.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;

use decider::{Ask, Asked, Decider, Decision, Effect, Facts, Input, Outcome, Row, Values, Wiki};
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

/// The registration of the decider `D` declared as `name` with `keys`: its config keys' values are
/// taken from `config` and handed to [`Decider::configure`], whose refusal stops the start naming
/// the task. `source` is the program that publishes the facts it asks of one.
pub fn registration<D: Decider + Default + 'static>(
    name: &str,
    keys: &[&str],
    source: Option<&str>,
    config: &BTreeMap<String, String>,
) -> Registration {
    let values = keys.iter().map(|k| {
        let value = config.get(*k).map(String::as_str);
        (*k, value.unwrap_or_else(|| panic!("{name}: {k} is not in the settings — refusing")))
    });
    let configured = D::configure(&Values::of(values)).unwrap_or_else(|e| panic!("{name}: {e}"));
    let decider = D::default();
    let asks: Vec<Ask> = decider
        .declares()
        .iter()
        .filter(|a| a.published().is_none())
        .copied()
        .collect();
    let wiring = Wiring::derived(name, source);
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

/// The files a decider's declaration names, each under one of the roots `settings` knows, and
/// every directory outside `.git` under each of `trees`. A root the settings leave empty names none.
pub fn files<S: crate::Settings>(s: &S, files: &[(&str, &str)], trees: &[&str]) -> Vec<PathBuf> {
    let root = |name: &str| -> Option<PathBuf> {
        let dir = match name {
            "wiki" => s.wiki(),
            "run" => s.run_dir(),
            "queue" => s.queue_dir(),
            other => panic!("{other} is not a root a declaration may name"),
        };
        Some(dir.to_path_buf()).filter(|d| !d.as_os_str().is_empty())
    };
    let mut out: Vec<PathBuf> = trees
        .iter()
        .filter_map(|t| root(t))
        .flat_map(|dir| crate::dirs::dirs_under(&dir))
        .collect();
    out.extend(
        files
            .iter()
            .filter_map(|(r, rel)| root(r).map(|dir| dir.join(rel))),
    );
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
