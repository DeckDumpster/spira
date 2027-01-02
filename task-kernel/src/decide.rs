//! The scheduler's side of the decider contract: the handler that calls a [`Decider`] with the
//! event, the time and the facts the scheduler fetched, and runs what it answers.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;

pub use decider::Decider;
use decider::{
    Ask, Asked, Decision, Effect, Facts, Input, Outcome, Root, Row, Values, Watch, Wiki,
};
use runtime::event::*;
use runtime::rows::Part;

use crate::answers::{answered_spec, carried, lost_at_restart, spec_of};
use crate::watch_topics;

/// Where a decider's turns and carry live on the journal.
#[derive(Clone, Copy)]
pub struct Wiring {
    pub stream: &'static str,
    /// The tag of the wake the decider's own timer arms and its boot tick carries.
    pub wake: EventKindTag,
    /// The tag its carried state is emitted under.
    pub state: EventKindTag,
    /// The tag a heard event is handed on to the decider's own stream under.
    pub heard: EventKindTag,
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
            interests: [
                wiring.wake,
                wiring.heard,
                EFFECT_SUCCEEDED,
                EFFECT_FAILED,
                EFFECT_TIMED_OUT,
                EFFECT_SHADOWED,
            ]
            .into_iter()
            .chain(D::HEARS.iter().map(|t| interned(t.to_string())))
            .collect(),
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
        if ev.kind.tag == self.wiring.heard {
            let (tag, body) = serde_json::from_str(&ev.kind.body).ok()?;
            return Some(Turn {
                event: decider::Event::Heard { tag, body },
                facts: None,
            });
        }
        if D::HEARS.contains(&ev.kind.tag.as_str()) {
            return Some(Turn {
                event: decider::Event::Heard {
                    tag: ev.kind.tag.clone(),
                    body: ev.kind.body.clone(),
                },
                facts: None,
            });
        }
        let reads = self.reads();
        if ev.kind.tag == self.wiring.wake {
            return reads.is_empty().then_some(Turn {
                event: decider::Event::Woke,
                facts: None,
            });
        }
        if ev.kind.tag == EFFECT_SHADOWED {
            let spec = spec_of(ev).filter(|s| reads.iter().all(|r| r.name != s.name))?;
            return Some(Turn {
                event: decider::Event::Answered {
                    asked: Asked {
                        name: spec.name,
                        input: spec.input,
                    },
                    outcome: Outcome::Shadowed,
                },
                facts: None,
            });
        }
        let spec = answered_spec(view, ev)?;
        if reads.iter().any(|r| r.name == spec.name) {
            return Some(self.answer_to_read(ev, spec));
        }
        let outcome = match ev.kind.tag.as_str() {
            EFFECT_SUCCEEDED => Outcome::Succeeded(ev.kind.body.clone()),
            EFFECT_FAILED => Outcome::Failed(ev.kind.body.clone()),
            _ => Outcome::TimedOut {
                lost_at_restart: lost_at_restart(ev),
            },
        };
        Some(Turn {
            event: decider::Event::Answered {
                asked: Asked {
                    name: spec.name,
                    input: spec.input,
                },
                outcome,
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
            EFFECT_SUCCEEDED if spec.name.ends_with(decider::WIKI_DIRTY) => {
                match serde_json::from_str::<Wiki>(&ev.kind.body) {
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
                }
            }
            EFFECT_SUCCEEDED => {
                let fact = self
                    .wiring
                    .source
                    .and_then(|p| spec.name.strip_prefix(p)?.strip_prefix('.'))
                    .unwrap_or(&spec.name);
                Turn {
                    event: decider::Event::Woke,
                    facts: Some(Ok(Facts {
                        published: [(fact.to_string(), ev.kind.body.clone())].into(),
                        ..Facts::default()
                    })),
                }
            }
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
            let kind = EventKind::new(
                self.wiring.state,
                &serde_json::to_string(&decision.carry).unwrap_or_default(),
            );
            cmds.push(match decision.effects.contains(&Effect::CarryUnjournaled) {
                true => Command::Note(kind),
                false => Command::Emit(kind),
            });
        }
        for effect in &decision.effects {
            cmds.push(match effect {
                Effect::CarryUnjournaled => continue,
                Effect::Publish(change) => Command::Effect(watch_topics::effect(change, at)),
                Effect::Request(r) => {
                    Command::Effect(EffectSpec::keyed(&r.name, &r.key, &r.input, r.deadline_ms))
                }
                Effect::Probe(r) => {
                    Command::Probe(EffectSpec::probe(&r.name, &r.input, r.deadline_ms))
                }
                Effect::Quiet(r) => {
                    Command::Quiet(EffectSpec::keyed(&r.name, &r.key, &r.input, r.deadline_ms))
                }
                Effect::Emit { stream, tag, body }
                    if stream == self.wiring.stream && D::NOTES.contains(&tag.as_str()) =>
                {
                    Command::Note(EventKind::new(interned(tag.clone()), body))
                }
                Effect::Emit { stream, tag, body } => Command::EmitTo {
                    stream: StreamKey(stream.clone()),
                    kind: EventKind::new(interned(tag.clone()), body),
                },
            });
        }
        if let Some(at) = decision.next_wake_ms {
            // The engine drops a timer on the tick of a row with no period and honours only its due.
            cmds.push(Command::Timer {
                at,
                kind: EventKind::new(self.wiring.wake, ""),
            });
            cmds.push(Command::Due { at });
        }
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
            heard: interned(format!("{name}.heard")),
            source: source.map(|s| interned(s.to_string())),
        }
    }
}

impl Wiring {
    /// The same wiring on the stream `stream` and, when `tick` is given, waking with that tag.
    pub fn on(self, stream: Option<&str>, tick: Option<&str>) -> Wiring {
        Wiring {
            stream: stream.map_or(self.stream, |s| interned(s.to_string())),
            wake: tick.map_or(self.wake, |t| interned(t.to_string())),
            ..self
        }
    }
}

/// The tick the decider `name` is woken with at boot: (id, stream, kind).
pub fn boot(name: &str) -> (&'static str, &'static str, EventKind) {
    boot_on(name, None, None)
}

/// [`boot`] for a decider declared on `stream` and `tick` rather than the ones its name gives.
pub fn boot_on(
    name: &str,
    stream: Option<&str>,
    tick: Option<&str>,
) -> (&'static str, &'static str, EventKind) {
    let wiring = Wiring::derived(name, None).on(stream, tick);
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
            Row::Set(name) => Part::Set(name),
        })
        .collect()
}

/// The rows the decider `D` keeps its carry `body` as.
pub fn split<D: Decider>(body: &str) -> BTreeMap<String, String> {
    if let Some(codec) = D::CODEC {
        return (codec.split)(body);
    }
    if D::ROWS.is_empty() {
        return runtime::rows::split_whole(body);
    }
    runtime::rows::split(body, &parts::<D>())
}

/// The carry the decider `D` kept as `rows`.
pub fn join<D: Decider>(rows: &BTreeMap<String, String>) -> String {
    if let Some(codec) = D::CODEC {
        return (codec.join)(rows);
    }
    if D::ROWS.is_empty() {
        return runtime::rows::join_whole(rows);
    }
    runtime::rows::join(rows, &parts::<D>())
}

/// The values of `keys` among `config` handed to the decider's [`Decider::configure`], or why the
/// decider is refused: a key the settings lack or a value it refuses.
fn configured<D: Decider>(
    keys: &[&str],
    config: &BTreeMap<String, String>,
) -> Result<D::Config, String> {
    let mut values = vec![];
    for k in keys {
        let value = config
            .get(*k)
            .ok_or_else(|| format!("{k} is not in the settings — refusing"))?;
        values.push((*k, value.as_str()));
    }
    D::configure(&Values::of(values))
}

/// What a decider whose config is refused registers as: it hears nothing and takes no turn.
struct Refused;

impl Handler for Refused {
    fn interests(&self) -> &[EventKindTag] {
        &[]
    }

    fn handle(&self, _: &Ctx, _: &Projection, _: &Event) -> Vec<Command> {
        vec![]
    }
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
            .unwrap_or_else(|| {
                panic!("{name}: it asks for {fact}, which no declared effect reads — refusing")
            });
        source = Some(program.to_string());
    }
    source
}

/// The registration of the decider `D` declared as `name` with `keys` and `effects`: its config
/// keys' values are taken from `config` and handed to [`Decider::configure`]. A refused config
/// registers the task refused, with the reason, and it takes no turn.
pub fn registration<D: Decider + Default + 'static>(
    name: &str,
    keys: &[&str],
    effects: &[&str],
    config: &BTreeMap<String, String>,
) -> Registration {
    registration_on::<D>(name, None, None, false, keys, effects, config)
}

/// [`registration`] for a decider declared on `stream` and `tick` rather than the ones its name
/// gives, so the state it carried there is the state its first turn is handed.
pub fn registration_on<D: Decider + Default + 'static>(
    name: &str,
    stream: Option<&str>,
    tick: Option<&str>,
    periodic: bool,
    keys: &[&str],
    effects: &[&str],
    config: &BTreeMap<String, String>,
) -> Registration {
    declared_keys::<D>(name, keys);
    let configured = configured::<D>(keys, config).and_then(|c| {
        if periodic && D::period_ms(&c) == 0 {
            return Err(format!(
                "{name}: it declares a period and its length is zero — refusing"
            ));
        }
        Ok(c)
    });
    let decider = configured
        .as_ref()
        .ok()
        .and_then(D::for_config)
        .unwrap_or_default();
    let wiring = Wiring::derived(
        name,
        source_of(name, decider.declares(), effects).as_deref(),
    )
    .on(stream, tick);
    let asks: Vec<Ask> = match &configured {
        Ok(c) => decider.declares_for(c),
        Err(_) => decider.declares().to_vec(),
    }
    .into_iter()
    .filter(|a| a.published().is_none())
    .collect();
    let rows = RowCodec {
        stream: wiring.stream,
        also: &[],
        tag: wiring.state,
        split: split::<D>,
        join: join::<D>,
    };
    match configured {
        Ok(configured) => Registration::new(name, Decides::new(decider, configured, wiring))
            .with_facts(&asks)
            .with_default_carry(default_carry::<D>)
            .with_rows(rows),
        Err(why) => Registration::new(name, Refused)
            .with_refused(Some(why))
            .with_default_carry(default_carry::<D>)
            .with_rows(rows),
    }
}

fn default_carry<D: Decider>() -> Result<String, String> {
    serde_json::to_string(&D::State::default()).map_err(|e| e.to_string())
}

/// The least time between two turns of the decider `D` declared as `name` with `keys`; zero for
/// one whose config is refused, which [`registration`] registers to take no turn.
pub fn min_gap_ms<D: Decider>(keys: &[&str], config: &BTreeMap<String, String>) -> u64 {
    configured::<D>(keys, config).map_or(0, |c| D::min_gap_ms(&c))
}

/// What a refused decider's period is: long enough that it is not woken to take no turn.
pub const REFUSED_PERIOD_MS: u64 = u32::MAX as u64;

/// The period of the decider `D` declared with `keys`.
pub fn period_ms<D: Decider>(keys: &[&str], config: &BTreeMap<String, String>) -> u64 {
    configured::<D>(keys, config)
        .map(|c| D::period_ms(&c))
        .ok()
        .filter(|p| *p > 0)
        .unwrap_or(REFUSED_PERIOD_MS)
}

/// The files and directories the decider `D` watches, resolved under the roots `s` knows. A root
/// the settings leave empty names none, and neither does a config key they leave empty or lack:
/// [`registration`] is what refuses a key the settings lack.
pub fn watched<D: Decider, S: crate::Settings>(s: &S) -> Vec<PathBuf> {
    let reg = D::WATCHES
        .iter()
        .chain(D::ARRIVALS)
        .any(|w| matches!(w, Watch::Worktrees | Watch::EachRepo(..)))
        .then(crate::topics::registry)
        .flatten();
    watched_in::<D, S>(s, reg.as_ref())
}

/// The files and directories of the decider `D` whose removal wakes nothing.
pub fn arrivals<D: Decider, S: crate::Settings>(s: &S) -> Vec<PathBuf> {
    let reg = D::ARRIVALS
        .iter()
        .any(|w| matches!(w, Watch::Worktrees | Watch::EachRepo(..)))
        .then(crate::topics::registry)
        .flatten();
    resolve(D::ARRIVALS, s, reg.as_ref())
}

fn watched_in<D: Decider, S: crate::Settings>(
    s: &S,
    reg: Option<&spira_config::repos::Registry>,
) -> Vec<PathBuf> {
    let mut out = resolve(D::WATCHES, s, reg);
    out.extend(resolve(D::ARRIVALS, s, reg));
    let config = s.task_config();
    let values = Values::of(config.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    if let Ok(config) = D::configure(&values) {
        out.extend(D::watched_paths(&config));
    }
    out
}

fn resolve<S: crate::Settings>(
    watches: &[Watch],
    s: &S,
    reg: Option<&spira_config::repos::Registry>,
) -> Vec<PathBuf> {
    let root = |root: Root| -> Option<PathBuf> {
        let dir = match root {
            Root::Wiki => s.wiki().to_path_buf(),
            Root::Run => s.run_dir().to_path_buf(),
            Root::Queue => s.queue_dir().to_path_buf(),
            Root::Home => spira_config::resolve::locate_home_for_process().unwrap_or_default(),
        };
        Some(dir).filter(|d| !d.as_os_str().is_empty())
    };
    let keyed = |key: &str| -> Option<PathBuf> {
        let value = s.task_config().get(key)?;
        Some(PathBuf::from(value)).filter(|p| !p.as_os_str().is_empty())
    };
    let mut out = vec![];
    for watch in watches {
        match *watch {
            Watch::Tree(r) => out.extend(root(r).iter().flat_map(|d| crate::dirs::dirs_under(d))),
            Watch::TreeTo(r, depth) => out.extend(
                root(r)
                    .iter()
                    .flat_map(|d| crate::dirs::dirs_to_depth(d, depth)),
            ),
            Watch::UnderTo(r, under, depth) => out.extend(
                root(r)
                    .iter()
                    .flat_map(|d| crate::dirs::dirs_to_depth(&d.join(under), depth)),
            ),
            Watch::PersonaTreeTo(under, depth) => {
                let personas = spira_config::process::spec()
                    .and_then(|spec| spira_config::load(std::path::Path::new(&spec)))
                    .map(|doc| doc.persona)
                    .unwrap_or_default();
                let roots: std::collections::BTreeSet<PathBuf> = personas
                    .iter()
                    .filter(|(rune, _)| !rune.is_empty() && !rune.contains('/'))
                    .flat_map(|(_, p)| p.claude_config_dirs())
                    .map(|d| d.join(under))
                    .collect();
                out.extend(
                    roots
                        .iter()
                        .flat_map(|d| crate::dirs::dirs_to_depth(d, depth)),
                );
            }
            Watch::File(r, path) => out.extend(root(r).map(|d| d.join(path))),
            Watch::Path(key) => out.extend(keyed(key)),
            Watch::PathUnder(key, under) => out.extend(keyed(key).map(|d| d.join(under))),
            Watch::ConfigLayers => out.extend(
                spira_config::process::spec()
                    .unwrap_or_default()
                    .split(':')
                    .filter(|l| !l.is_empty())
                    .map(PathBuf::from),
            ),
            Watch::TmuxSocketDir => out.push(spira_config::cockpit_hooks::socket_dir()),
            Watch::PathTree(key) => {
                out.extend(keyed(key).iter().flat_map(|d| crate::dirs::dirs_under(d)))
            }
            Watch::PathTreeTo(key, depth) => out.extend(
                keyed(key)
                    .iter()
                    .flat_map(|d| crate::dirs::dirs_to_depth(d, depth)),
            ),
            Watch::EachPathUnder(key, under) => out.extend(
                s.task_config()
                    .get(key)
                    .into_iter()
                    .flat_map(|v| v.split_whitespace())
                    .map(|p| std::path::Path::new(p).join(under)),
            ),
            Watch::PathList(key) => out.extend(
                s.task_config()
                    .get(key)
                    .into_iter()
                    .flat_map(|v| v.split_whitespace().map(PathBuf::from)),
            ),
            Watch::Numbered(r, under, key) => {
                let count: usize = s
                    .task_config()
                    .get(key)
                    .and_then(|v| v.trim().parse().ok())
                    .unwrap_or(1);
                out.extend(root(r).iter().flat_map(|d| {
                    (0..count)
                        .map(|n| d.join(under).join(n.to_string()))
                        .collect::<Vec<_>>()
                }))
            }
            Watch::Home(path) => out.extend(
                std::env::var_os("HOME")
                    .filter(|h| !h.is_empty())
                    .map(|h| PathBuf::from(h).join(path)),
            ),
            Watch::System(path) => out.push(PathBuf::from(system_paths::ETC).join(path)),
            Watch::EachWord {
                key,
                root: r,
                under,
            } => {
                let base = root(r).map(|d| d.join(under));
                let words = s.task_config().get(key).cloned().unwrap_or_default();
                out.extend(base.iter().flat_map(|b| {
                    words
                        .split_whitespace()
                        .map(|w| b.join(w))
                        .collect::<Vec<_>>()
                }))
            }
            Watch::IfSet { key, root: r, path } => {
                if s.task_config().get(key).is_some_and(|v| !v.is_empty()) {
                    out.extend(root(r).map(|d| d.join(path)))
                }
            }
            Watch::EachDirFile(r, name) => out.extend(
                root(r)
                    .iter()
                    .flat_map(|d| crate::dirs::subdirs(d))
                    .map(|d| d.join(name)),
            ),
            Watch::EachDirFileUnder(r, under, name) => out.extend(
                root(r)
                    .iter()
                    .flat_map(|d| crate::dirs::subdirs(&d.join(under)))
                    .map(|d| d.join(name)),
            ),
            Watch::PathOrTreeTo {
                key,
                root: r,
                under,
                depth,
            } => out.extend(
                keyed(key)
                    .or_else(|| root(r).map(|d| d.join(under)))
                    .iter()
                    .flat_map(|d| crate::dirs::dirs_to_depth(d, depth)),
            ),
            Watch::PathOrBelow {
                key,
                root: r,
                under,
                below,
            } => {
                let base = keyed(key).or_else(|| root(r).map(|d| d.join(under)));
                out.extend(base.iter().flat_map(|d| below.iter().map(|b| d.join(b))));
            }
            Watch::FirstPathOrUnder {
                keys,
                root: r,
                under,
            } => out.extend(
                keys.iter()
                    .find_map(|k| keyed(k))
                    .or_else(|| root(r).map(|d| d.join(under))),
            ),
            Watch::ObjectDirs => out.extend(crate::dirs::object_dirs(s)),
            Watch::RepoMap => out.extend(
                crate::dirs::repo_map_files(s)
                    .into_iter()
                    .filter(|p| !p.as_os_str().is_empty()),
            ),
            Watch::Worktrees => {
                out.extend(reg.iter().flat_map(|r| crate::dirs::worktree_dirs_in(r)))
            }
            Watch::AgentDirs => {
                let own = spira_config::process::spec()
                    .and_then(|spec| spira_config::load(std::path::Path::new(&spec)))
                    .map(|doc| doc.persona)
                    .unwrap_or_default();
                let programs = own
                    .values()
                    .filter_map(|p| p.agent.clone())
                    .chain(s.task_config().get("SPIRA_AGENT").cloned());
                out.extend(programs.filter(|a| a.starts_with('/')).filter_map(|a| {
                    PathBuf::from(a)
                        .ancestors()
                        .skip(1)
                        .find(|d| d.is_dir())
                        .map(PathBuf::from)
                }));
            }
            Watch::RunesDir => out.extend(
                spira_config::resolve::locate_home_for_process()
                    .ok()
                    .map(|home| spira_config::runes::runes_dir(&home)),
            ),
            Watch::ReleaseDirs => out.extend(crate::dirs::release_dirs(s)),
            Watch::BuildBases(depth) => out.extend(
                spira_config::build_dir::configured_bases()
                    .iter()
                    .flat_map(|b| crate::dirs::dirs_to_depth(b, depth)),
            ),
            Watch::UnderKeyTo {
                key,
                root: r,
                depth,
            } => {
                if let Some(rel) = s.task_config().get(key).filter(|v| !v.is_empty()) {
                    out.extend(
                        root(r)
                            .iter()
                            .flat_map(|d| crate::dirs::dirs_to_depth(&d.join(rel), depth)),
                    )
                }
            }
            Watch::EachRepo(r, under) => {
                let base = root(r).map(|d| if under.is_empty() { d } else { d.join(under) });
                out.extend(base.iter().flat_map(|b| {
                    reg.iter()
                        .flat_map(|r| r.all())
                        .map(|name| b.join(name))
                        .collect::<Vec<_>>()
                }))
            }
        }
    }
    out
}

/// The installed units whose end wakes the decider `D`: those named by the value of the config key
/// that declares each, and those it names itself.
pub fn units<D: Decider, S: crate::Settings>(s: &S) -> Vec<String> {
    D::UNIT_KEYS
        .iter()
        .filter_map(|k| s.task_config().get(*k))
        .filter(|u| !u.is_empty())
        .cloned()
        .chain(D::UNITS.iter().map(|u| u.to_string()))
        .collect()
}

/// What the decider `D` adds to the wake its other declarations make: the arrivals, the keys it is
/// delivered and the unit ends it hears without waiting out its gap.
pub fn wake_of<D: Decider, S: crate::Settings>(s: &S, wake: runtime::Wake) -> runtime::Wake {
    runtime::Wake {
        arrivals: arrivals::<D, S>(s),
        keys: D::DELIVERS_KEYS,
        units_past_gap: D::UNITS_PAST_GAP,
        ..wake
    }
}

/// How many forge kinds the decider `D` declares.
pub const fn forge_len<D: Decider>() -> usize {
    D::FORGE.len()
}

/// The forge kinds the decider `D` declares, as the scheduler's wake names them.
pub const fn forge_kinds<D: Decider, const N: usize>() -> [runtime::ForgeKind; N] {
    let mut out = [runtime::ForgeKind::Issue; N];
    let mut i = 0;
    while i < N {
        out[i] = match D::FORGE[i] {
            decider::ForgeKind::Issue => runtime::ForgeKind::Issue,
            decider::ForgeKind::PullRequest => runtime::ForgeKind::PullRequest,
            decider::ForgeKind::Check => runtime::ForgeKind::Check,
            decider::ForgeKind::Push => runtime::ForgeKind::Push,
            decider::ForgeKind::JobQueued => runtime::ForgeKind::JobQueued,
            decider::ForgeKind::JobLeftQueue => runtime::ForgeKind::JobLeftQueue,
        };
        i += 1;
    }
    out
}

/// The forge kinds of the decider type `$d`, as a static slice of the row's kind.
#[macro_export]
macro_rules! forge_of {
    ($d:ty) => {{
        const N: usize = $crate::decide::forge_len::<$d>();
        const KINDS: [runtime::ForgeKind; N] = $crate::decide::forge_kinds::<$d, N>();
        &KINDS as &'static [runtime::ForgeKind]
    }};
}

/// Refuses, naming the task and the key, a config key the decider `D` uses to name a unit or a
/// path that its declaration does not list among its `keys`.
fn declared_keys<D: Decider>(name: &str, keys: &[&str]) {
    let paths = D::WATCHES.iter().filter_map(|w| match w {
        Watch::Path(k)
        | Watch::PathUnder(k, _)
        | Watch::PathTree(k)
        | Watch::PathTreeTo(k, _)
        | Watch::PathList(k)
        | Watch::EachPathUnder(k, _)
        | Watch::Numbered(_, _, k) => Some(*k),
        Watch::EachWord { key, .. } | Watch::IfSet { key, .. } | Watch::PathOrBelow { key, .. } => {
            Some(*key)
        }
        _ => None,
    });
    let firsts = D::WATCHES.iter().flat_map(|w| match w {
        Watch::FirstPathOrUnder { keys, .. } => keys.to_vec(),
        _ => vec![],
    });
    for key in D::UNIT_KEYS.iter().copied().chain(paths).chain(firsts) {
        if !keys.contains(&key) {
            panic!("{name}: {key} names a unit or a path and is not among its declared keys — refusing");
        }
    }
}

impl<D: Decider> Handler for Decides<D> {
    fn interests(&self) -> &[EventKindTag] {
        &self.interests
    }

    fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        if ev.stream.0 != self.wiring.stream {
            if !D::HEARS.contains(&ev.kind.tag.as_str()) {
                return vec![];
            }
            let heard = (&ev.kind.tag, &ev.kind.body);
            return vec![Command::EmitTo {
                stream: StreamKey(self.wiring.stream.to_string()),
                kind: EventKind::new(
                    self.wiring.heard,
                    &serde_json::to_string(&heard).unwrap_or_default(),
                ),
            }];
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
        let merged;
        let facts = match (&turn.facts, ctx.facts()) {
            (Some(Ok(published)), Some(Ok(fetched))) => {
                merged = Facts {
                    published: published.published.clone(),
                    wiki: published.wiki.clone().or_else(|| fetched.wiki.clone()),
                    ..fetched.clone()
                };
                Ok(&merged)
            }
            (Some(Ok(_)), Some(Err(why))) => Err(why.as_str()),
            (Some(Ok(facts)), None) => Ok(facts),
            (Some(Err(why)), _) => Err(why.as_str()),
            (None, None) => Ok(&none),
            (None, Some(Ok(facts))) => Ok(facts),
            (None, Some(Err(why))) => Err(why.as_str()),
        };
        let decision = decider::in_turn(self.wiring.stream, || {
            self.decider.decide(&Input {
                event: &event,
                now_ms: ctx.now(),
                facts,
                delivered: ctx.delivered(),
                carried: &carried_state,
                config: &self.config,
            })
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

    fn answered(tag: &str, body: &str) -> Event {
        Event {
            id: EventId("e".into()),
            stream: StreamKey("s".into()),
            kind: EventKind::new(tag, body),
            at: 0,
            cause: None,
            correlation: CorrelationId("c".into()),
        }
    }

    fn reading(name: &str) -> EffectSpec {
        EffectSpec::keyed(name.to_string(), name.to_string(), "", 1_000)
    }

    #[test_id(tpb4k2m)]
    #[test]
    fn a_sources_answer_reaches_the_decider_as_the_fact_named_without_the_program_and_a_wiki_answer_as_the_wiki(
    ) {
        let decides = Decides::new(
            Scripted::<Plain>::default(),
            (),
            Wiring::derived("d", Some("src")),
        );
        let published = decides.answer_to_read(
            &answered(EFFECT_SUCCEEDED, "{\"n\":1}"),
            reading("src.sweep.drain"),
        );
        let facts = published.facts.unwrap().unwrap();
        assert_eq!(
            facts.published.get("sweep.drain").map(String::as_str),
            Some("{\"n\":1}")
        );
        assert!(facts.wiki.is_none());
        let wiki = decides.answer_to_read(
            &answered(EFFECT_SUCCEEDED, "not a wiki"),
            reading("src.wiki.dirty"),
        );
        let why = wiki.facts.unwrap().unwrap_err();
        assert!(why.contains("src.wiki.dirty"), "{why}");
        let down =
            decides.answer_to_read(&answered(EFFECT_FAILED, "gone"), reading("src.sweep.drain"));
        assert_eq!(down.facts.unwrap().unwrap_err(), "gone");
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

    use decider::{Arg, Event as DEvent, Request};
    use runtime::taskrig::TaskRig;
    use std::marker::PhantomData;
    use std::sync::{Arc, Mutex};

    #[derive(Default, PartialEq, serde::Serialize, serde::Deserialize)]
    struct Log {
        turns: Vec<String>,
        through: u64,
    }

    trait Plan: Send + Sync + 'static {
        const HEARS: &'static [&'static str] = &[];
        const TOPICS: &'static [&'static str] = &[];
        const UNIT_KEYS: &'static [&'static str] = &[];
        const FORGE: &'static [decider::ForgeKind] = &[];
        const WATCHES: &'static [Watch] = &[];
        fn asks() -> Vec<Ask> {
            vec![]
        }
        fn acts(_: &DEvent, _: &Log) -> Vec<Effect> {
            vec![]
        }
        fn keeps_unjournaled(_: &DEvent, _: &Log) -> bool {
            false
        }
        fn wakes_at(_: &Input<'_, Log, ()>) -> Option<u64> {
            None
        }
    }

    struct Scripted<P> {
        asks: Vec<Ask>,
        plan: PhantomData<P>,
    }

    impl<P: Plan> Default for Scripted<P> {
        fn default() -> Self {
            Scripted {
                asks: P::asks(),
                plan: PhantomData,
            }
        }
    }

    fn say(input: &Input<'_, Log, ()>) -> String {
        let event = match input.event {
            DEvent::Woke => "woke".to_string(),
            DEvent::Answered { asked, outcome } => match decider::store_argv(&asked.input) {
                Some(argv) => format!("{} {outcome:?} argv={argv:?}", asked.name),
                None => format!("{} {outcome:?}", asked.name),
            },
            DEvent::Heard { tag, body } => format!("heard {tag} {body}"),
        };
        let facts = match input.facts {
            Ok(f) => format!(
                " reads={:?} peer={:?}{}",
                f.reads,
                f.carry::<Log>("peer").map(|c| c.map(|l| l.turns)),
                if f.published.is_empty() {
                    String::new()
                } else {
                    format!(" published={:?}", f.published)
                }
            ),
            Err(why) => format!(" facts-err={why}"),
        };
        format!("{event} delivered={:?}{facts}", input.delivered)
    }

    impl<P: Plan> Decider for Scripted<P> {
        type State = Log;
        type Config = ();
        const HEARS: &'static [&'static str] = P::HEARS;
        const TOPICS: &'static [&'static str] = P::TOPICS;
        const UNIT_KEYS: &'static [&'static str] = P::UNIT_KEYS;
        const FORGE: &'static [decider::ForgeKind] = P::FORGE;
        const WATCHES: &'static [Watch] = P::WATCHES;

        fn configure(_: &Values) -> Result<(), String> {
            Ok(())
        }

        fn declares(&self) -> &[Ask] {
            &self.asks
        }

        fn decide(&self, input: &Input<'_, Log, ()>) -> Decision<Log> {
            let mut turns = input.carried.turns.clone();
            turns.push(say(input));
            let mut effects = P::acts(input.event, input.carried);
            if P::keeps_unjournaled(input.event, input.carried) {
                effects.push(Effect::CarryUnjournaled);
            }
            Decision {
                effects,
                carry: Log {
                    turns,
                    through: input.carried.through + 1,
                },
                next_wake_ms: P::wakes_at(input),
            }
        }
    }

    fn rig_of<P: Plan>(name: &str, effects: &[&str]) -> (Registration, &'static str, EventKind) {
        let reg = registration::<Scripted<P>>(name, &[], effects, &BTreeMap::new());
        let (_, stream, tick) = boot(name);
        (reg, stream, tick)
    }

    fn turns(rig: &TaskRig, name: &str) -> Vec<String> {
        let tag = format!("{name}.state");
        rig.journaled()
            .iter()
            .rev()
            .find(|e| e.kind.tag == tag)
            .map(|e| serde_json::from_str::<Log>(&e.kind.body).unwrap().turns)
            .unwrap_or_default()
    }

    fn ask(name: &str) -> Effect {
        Effect::Request(Request {
            name: name.into(),
            key: format!("{name}:k"),
            input: "in".into(),
            deadline_ms: 1_000,
        })
    }

    #[derive(Default)]
    struct Stepped;

    impl Decider for Stepped {
        type State = Log;
        type Config = u64;

        fn configure(values: &Values) -> Result<u64, String> {
            values.positive("STEP_MS")
        }

        fn declares(&self) -> &[Ask] {
            &[]
        }

        fn decide(&self, input: &Input<'_, Log, u64>) -> Decision<Log> {
            Decision {
                effects: match input.event {
                    DEvent::Woke => vec![ask("stepped.write")],
                    _ => vec![],
                },
                carry: Log {
                    turns: vec!["turned".into()],
                    through: *input.config,
                },
                next_wake_ms: None,
            }
        }
    }

    fn stepped(name: &str, config: &[(&str, &str)]) -> Registration {
        let config = config
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        registration::<Stepped>(name, &["STEP_MS"], &["stepped.write"], &config)
    }

    #[test_id(tqqotiz)]
    #[test]
    fn a_value_configure_refuses_or_a_key_the_settings_lack_registers_the_task_refused_naming_it() {
        let rig = TaskRig::among(
            1,
            vec![
                stepped("zero", &[("STEP_MS", "0")]),
                stepped("absent", &[]),
                stepped("fine", &[("STEP_MS", "5")]),
            ],
        )
        .unwrap();
        let refused: BTreeMap<String, Option<String>> = rig
            .engine()
            .status()
            .tasks
            .into_iter()
            .map(|t| (t.name, t.refused))
            .collect();
        assert_eq!(
            refused["zero"].as_deref(),
            Some("STEP_MS must be a positive integer, got \"0\"")
        );
        assert_eq!(
            refused["absent"].as_deref(),
            Some("STEP_MS is not in the settings — refusing")
        );
        assert_eq!(refused["fine"], None);
        assert_eq!(min_gap_ms::<Stepped>(&["STEP_MS"], &BTreeMap::new()), 0);
    }

    #[test_id(tjo44qp)]
    #[test]
    fn a_decider_whose_config_is_refused_takes_no_turn_while_the_others_take_theirs() {
        let mut rig = TaskRig::among(
            1,
            vec![
                stepped("refused", &[("STEP_MS", "0")]),
                stepped("fine", &[("STEP_MS", "5")]),
            ],
        )
        .unwrap()
        .double("stepped.write", |_| Ok("written".into()));
        for name in ["refused", "fine"] {
            let (_, stream, tick) = boot(name);
            rig.tick(stream, tick).unwrap();
        }
        rig.advance(60_000).unwrap();
        rig.run_until_idle().unwrap();
        assert_eq!(turns(&rig, "fine"), ["turned"]);
        assert_eq!(states(&rig, "refused"), 0);
        let asked: Vec<&str> = rig.requested().iter().map(|q| q.key.as_str()).collect();
        assert_eq!(asked, ["stepped.write:k"]);
        let written = |stream: &str| -> Vec<String> {
            rig.journaled()
                .iter()
                .filter(|e| e.stream.0 == stream && !e.kind.tag.ends_with(".tick"))
                .map(|e| e.kind.tag.clone())
                .collect()
        };
        assert!(!written("watch.fine").is_empty());
        assert_eq!(written("watch.refused"), Vec::<String>::new());
    }

    struct Asks;

    impl Plan for Asks {
        fn acts(event: &DEvent, _: &Log) -> Vec<Effect> {
            match event {
                DEvent::Woke => vec![ask("t.write")],
                _ => vec![],
            }
        }
    }

    #[test_id(tcyummg)]
    #[test]
    fn a_request_that_succeeded_reaches_the_decider_with_the_answers_body() {
        let (reg, stream, tick) = rig_of::<Asks>("t", &["t.write"]);
        let mut rig = TaskRig::new(1, reg)
            .unwrap()
            .double("t.write", |_| Ok("the body".into()));
        rig.tick(stream, tick).unwrap();
        assert_eq!(
            turns(&rig, "t"),
            [
                "woke delivered=[] reads={} peer=Ok(None)",
                "t.write Succeeded(\"the body\") delivered=[] reads={} peer=Ok(None)"
            ]
        );
    }

    #[test_id(ts7ri5p)]
    #[test]
    fn a_request_that_failed_reaches_the_decider_with_the_reason() {
        let (reg, stream, tick) = rig_of::<Asks>("t", &["t.write"]);
        let mut rig = TaskRig::new(1, reg)
            .unwrap()
            .double("t.write", |_| Err("disk full".into()));
        rig.tick(stream, tick).unwrap();
        assert_eq!(
            turns(&rig, "t")[1],
            "t.write Failed(\"disk full\") delivered=[] reads={} peer=Ok(None)"
        );
    }

    const CREATE: [&str; 5] = ["create", "--title", "t", "--body-file", "-"];
    const BODY: &str = "first line\nsecond line\n";

    struct Files;

    impl Plan for Files {
        fn acts(event: &DEvent, _: &Log) -> Vec<Effect> {
            match event {
                DEvent::Woke => vec![Effect::Request(Request::store_call_with_body(
                    "row:1", &CREATE, BODY, 1_000,
                ))],
                _ => vec![],
            }
        }
    }

    #[test_id(ts808b3)]
    #[test]
    fn a_store_call_with_a_body_reaches_the_store_with_its_argv_and_body_and_its_answer_names_the_argv(
    ) {
        let (reg, stream, tick) = rig_of::<Files>("t", &[decider::STORE_CALL]);
        let reached = Arc::new(Mutex::new(vec![]));
        let seen = reached.clone();
        let mut rig = TaskRig::new(1, reg)
            .unwrap()
            .double(decider::STORE_CALL, move |input| {
                seen.lock()
                    .unwrap()
                    .push((decider::store_argv(input), decider::store_body(input)));
                Ok("sp-new".into())
            });
        rig.tick(stream, tick).unwrap();
        let argv: Vec<String> = CREATE.map(String::from).to_vec();
        assert_eq!(
            *reached.lock().unwrap(),
            [(Some(argv.clone()), Some(BODY.to_string()))]
        );
        assert_eq!(
            turns(&rig, "t")[1],
            format!("store.call Succeeded(\"sp-new\") argv={argv:?} delivered=[] reads={{}} peer=Ok(None)")
        );
    }

    struct Looks;

    impl Plan for Looks {
        fn acts(event: &DEvent, _: &Log) -> Vec<Effect> {
            match event {
                DEvent::Woke => vec![Effect::Probe(Request {
                    name: "t.look".into(),
                    key: String::new(),
                    input: String::new(),
                    deadline_ms: 1_000,
                })],
                _ => vec![],
            }
        }
    }

    #[test_id(ti2ve3p)]
    #[test]
    fn a_probes_answer_reaches_the_decider_and_is_not_journaled() {
        let (reg, stream, tick) = rig_of::<Looks>("t", &["t.look"]);
        let mut rig = TaskRig::new(1, reg)
            .unwrap()
            .double("t.look", |_| Ok("seen".into()));
        rig.tick(stream, tick).unwrap();
        assert_eq!(
            turns(&rig, "t")[1],
            "t.look Succeeded(\"seen\") delivered=[] reads={} peer=Ok(None)"
        );
        assert!(
            rig.journaled()
                .iter()
                .all(|e| e.kind.tag != EFFECT_SUCCEEDED),
            "{:?}",
            rig.journaled()
        );
    }

    /// Asks for `t.write` once when woken with nothing carried, carrying a marker; records each
    /// turn's event beside the marker that turn was handed.
    #[derive(Default)]
    struct Remembers;

    #[derive(Default, PartialEq, serde::Serialize, serde::Deserialize)]
    struct Remembered {
        marker: Option<String>,
        turns: Vec<(String, Option<String>)>,
    }

    impl Decider for Remembers {
        type State = Remembered;
        type Config = ();

        fn configure(_: &Values) -> Result<(), String> {
            Ok(())
        }

        fn declares(&self) -> &[Ask] {
            &[]
        }

        fn decide(&self, input: &Input<'_, Remembered, ()>) -> Decision<Remembered> {
            let mut turns = input.carried.turns.clone();
            turns.push((format!("{:?}", input.event), input.carried.marker.clone()));
            let first = matches!(input.event, DEvent::Woke) && input.carried.marker.is_none();
            Decision {
                effects: if first { vec![ask("t.write")] } else { vec![] },
                carry: Remembered {
                    marker: Some("in flight".into()),
                    turns,
                },
                next_wake_ms: None,
            }
        }
    }

    fn remembered(rig: &TaskRig) -> Vec<(String, Option<String>)> {
        rig.journaled()
            .iter()
            .rev()
            .find(|e| e.kind.tag == "t.state")
            .map(|e| {
                serde_json::from_str::<Remembered>(&e.kind.body)
                    .unwrap()
                    .turns
            })
            .unwrap_or_default()
    }

    fn remembering(mode: Mode) -> (TaskRig, &'static str, EventKind) {
        let reg =
            registration::<Remembers>("t", &[], &["t.write"], &BTreeMap::new()).with_mode(mode);
        let (_, stream, tick) = boot("t");
        (TaskRig::new(1, reg).unwrap(), stream, tick)
    }

    #[test_id(toohigs)]
    #[test]
    fn a_request_shadowed_under_observe_is_answered_shadowed_once_with_the_carry_intact() {
        let (mut rig, stream, tick) = remembering(Mode::Observe);
        rig.tick(stream, tick).unwrap();
        let shadowed = rig.shadowed();
        assert_eq!(
            shadowed
                .iter()
                .map(|s| (s.name.as_str(), s.input.as_str()))
                .collect::<Vec<_>>(),
            [("t.write", "in")]
        );
        assert!(rig.requested().is_empty(), "{:?}", rig.requested());
        let answered = DEvent::Answered {
            asked: Asked {
                name: "t.write".into(),
                input: "in".into(),
            },
            outcome: Outcome::Shadowed,
        };
        assert_eq!(
            remembered(&rig),
            [
                (format!("{:?}", DEvent::Woke), None),
                (format!("{answered:?}"), Some("in flight".to_string())),
            ]
        );
    }

    #[test_id(t639l43)]
    #[test]
    fn a_request_held_by_a_halt_under_act_is_not_answered_shadowed() {
        let (mut rig, stream, tick) = remembering(Mode::Act);
        rig.deliver(HALT_STREAM, EventKind::new(SCHEDULER_HALTED, "test"))
            .unwrap();
        rig.tick(stream, tick).unwrap();
        assert!(rig.requested().is_empty(), "{:?}", rig.requested());
        assert!(rig.shadowed().is_empty());
        assert!(rig.journaled().iter().any(|e| e.kind.tag == EFFECT_HELD));
        assert_eq!(remembered(&rig), [(format!("{:?}", DEvent::Woke), None)]);
    }

    struct AsksAgainOnce;

    impl Plan for AsksAgainOnce {
        fn acts(event: &DEvent, log: &Log) -> Vec<Effect> {
            match event {
                DEvent::Woke => vec![ask("t.write")],
                DEvent::Answered { .. } if log.turns.len() == 1 => vec![ask("t.write")],
                _ => vec![],
            }
        }
    }

    #[test_id(tt047ml)]
    #[test]
    fn a_request_asked_on_a_shadowed_turn_is_shadowed_and_answered_in_turn_until_none_is_asked() {
        let (reg, stream, tick) = rig_of::<AsksAgainOnce>("t", &["t.write"]);
        let mut rig = TaskRig::new(1, reg.with_mode(Mode::Observe)).unwrap();
        rig.tick(stream, tick).unwrap();
        assert_eq!(rig.shadowed().len(), 2, "{:?}", rig.shadowed());
        let shadowed = "t.write Shadowed delivered=[] reads={} peer=Ok(None)";
        assert_eq!(
            turns(&rig, "t"),
            [
                "woke delivered=[] reads={} peer=Ok(None)",
                shadowed,
                shadowed
            ]
        );
    }

    struct ReadsDrain;

    impl Plan for ReadsDrain {
        fn asks() -> Vec<Ask> {
            vec![Ask::Published {
                fact: "sweep.drain",
            }]
        }
    }

    #[test_id(t7qqvug)]
    #[test]
    fn a_source_read_shadowed_under_observe_is_not_answered_to_the_decider() {
        let (reg, stream, tick) = rig_of::<ReadsDrain>("t", &["src.sweep.drain"]);
        let mut rig = TaskRig::new(1, reg.with_mode(Mode::Observe)).unwrap();
        rig.tick(stream, tick).unwrap();
        let shadowed = rig.shadowed();
        assert_eq!(
            shadowed.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
            ["src.sweep.drain"]
        );
        assert!(turns(&rig, "t").is_empty(), "{:?}", turns(&rig, "t"));
    }

    struct Hears;

    impl Plan for Hears {
        const HEARS: &'static [&'static str] = &["mail.arrived"];
    }

    #[test_id(tark30p)]
    #[test]
    fn an_event_of_a_declared_tag_on_another_stream_reaches_the_decider_with_its_body_and_others_do_not(
    ) {
        let (reg, _, _) = rig_of::<Hears>("t", &[]);
        let mut rig = TaskRig::new(1, reg).unwrap();
        rig.deliver("mail", EventKind::new("mail.arrived", "from-a"))
            .unwrap();
        rig.deliver("mail", EventKind::new("mail.read", "ignored"))
            .unwrap();
        assert_eq!(
            turns(&rig, "t"),
            ["heard mail.arrived from-a delivered=[] reads={} peer=Ok(None)"]
        );
    }

    #[test_id(tcakkdk)]
    #[test]
    fn a_topic_payload_a_tick_was_delivered_reaches_the_decider_with_the_wake() {
        let (reg, stream, tick) = rig_of::<Plain>("t", &[]);
        let reg = reg.with_wake(runtime::event::Wake {
            topics: vec!["a/+".into()],
            ..Default::default()
        });
        let mut rig = TaskRig::new(1, reg).unwrap().with_sweep();
        rig.tick(stream, tick).unwrap();
        let delivery = runtime::event::TopicChanged {
            topic: "a/b".into(),
            payload: "p1".into(),
        };
        rig.deliver(runtime::event::TOPIC_STREAM, delivery.kind())
            .unwrap();
        rig.advance(120_000).unwrap();
        let wanted = format!(
            "woke delivered={:?} reads={{}} peer=Ok(None)",
            [delivery.delivery()]
        );
        assert_eq!(turns(&rig, "t").last(), Some(&wanted));
    }

    /// The row the build composes for a decider of type `$d` declared with `$keys`.
    macro_rules! composed {
        ($d:ty, $keys:expr) => {
            crate::Task::<crate::fixture::Pins, ()> {
                name: "t",
                reads: crate::Reads::None,
                plane: runtime::Plane::Work,
                signal: &[],
                boot: || crate::decide::boot("t"),
                cadence_ms: |_| 0,
                files: crate::decide::watched::<$d, crate::fixture::Pins>,
                units: crate::decide::units::<$d, crate::fixture::Pins>,
                forge: crate::forge_of!($d),
                topics: <$d as Decider>::TOPICS,
                period: None,
                wake: crate::wake::keep,
                effects: &[],
                runners: &[],
                keys: &[$keys],
                build: |s| registration::<$d>("t", $keys, &[], crate::Settings::task_config(s)),
            }
        };
    }

    fn heard_by(
        row: &crate::Task<crate::fixture::Pins, ()>,
        pins: &crate::fixture::Pins,
        reg: Option<&spira_config::repos::Registry>,
    ) -> TaskRig {
        let wake = crate::wake::of_in(row, pins, vec![], vec![], reg);
        let mut rig = TaskRig::new(1, (row.build)(pins).with_wake(wake))
            .unwrap()
            .with_sweep();
        let (_, stream, tick) = (row.boot)();
        rig.tick(stream, tick).unwrap();
        rig
    }

    fn delivered_topic(rig: &mut TaskRig, topic: &str, payload: &str) -> usize {
        let before = turns(rig, "t").len();
        let delivery = runtime::event::TopicChanged {
            topic: topic.into(),
            payload: payload.into(),
        };
        rig.deliver(runtime::event::TOPIC_STREAM, delivery.kind())
            .unwrap();
        rig.advance(120_000).unwrap();
        turns(rig, "t").len() - before
    }

    struct OnTopic;

    impl Plan for OnTopic {
        const TOPICS: &'static [&'static str] = &["a/+"];
    }

    #[test_id(tf5ejm3)]
    #[test]
    fn a_decider_declaring_a_topic_filter_is_woken_by_a_matching_message_with_its_payload() {
        let pins = crate::fixture::Pins::of(&[]);
        let row = composed!(Scripted<OnTopic>, &[]);
        let mut rig = heard_by(&row, &pins, None);
        assert_eq!(delivered_topic(&mut rig, "a/b", "p1"), 1);
        let delivery = runtime::event::TopicChanged {
            topic: "a/b".into(),
            payload: "p1".into(),
        };
        let wanted = format!(
            "woke delivered={:?} reads={{}} peer=Ok(None)",
            [delivery.delivery()]
        );
        assert_eq!(turns(&rig, "t").last(), Some(&wanted));
        assert_eq!(delivered_topic(&mut rig, "z/b", "p2"), 0);
    }

    struct OnLand;

    impl Plan for OnLand {
        const TOPICS: &'static [&'static str] = &[crate::topics::LAND_REF_TOPICS];
    }

    #[test_id(tqsbg1f)]
    #[test]
    fn a_decider_declaring_the_land_ref_is_woken_by_either_of_two_registered_repositories() {
        let dir = testkit::TempDir::new("decide-land-ref");
        let mut rows = vec![];
        for name in ["one", "two"] {
            let root = dir.path().join(name);
            std::fs::create_dir_all(&root).unwrap();
            testkit::git(&root, &["init", "-q", "-b", "main"]);
            testkit::git(&root, &["commit", "-q", "--allow-empty", "-m", "x"]);
            rows.push(format!("{name} | {} | push | main | | | ", root.display()));
        }
        let reg = spira_config::repos::Registry::new(
            Some(&rows.join("\n")),
            &BTreeMap::new(),
            dir.path(),
        );
        let pins = crate::fixture::Pins::of(&[]);
        let row = composed!(Scripted<OnLand>, &[]);
        let mut rig = heard_by(&row, &pins, Some(&reg));
        for repo in ["one", "two"] {
            let topic = spira_pub::refs::topic(repo, "refs/heads/main");
            assert_eq!(delivered_topic(&mut rig, &topic, "p"), 1, "{topic}");
        }
        let other = spira_pub::refs::topic("three", "refs/heads/main");
        assert_eq!(delivered_topic(&mut rig, &other, "p"), 0);
    }

    struct OnUnit;

    impl Plan for OnUnit {
        const UNIT_KEYS: &'static [&'static str] = &["UNIT_KEY"];
    }

    #[test_id(te0hugx)]
    #[test]
    fn a_decider_declaring_a_unit_by_config_key_is_woken_by_that_units_end_and_no_others() {
        let pins = crate::fixture::Pins::of(&[("UNIT_KEY", "u")]);
        let row = composed!(Scripted<OnUnit>, &["UNIT_KEY"]);
        assert_eq!((row.units)(&pins), ["u"]);
        let mut rig = heard_by(&row, &pins, None);
        assert_eq!(
            delivered_topic(&mut rig, &spira_pub::units::topic("u"), "ended"),
            1
        );
        assert_eq!(
            delivered_topic(&mut rig, &spira_pub::units::topic("v"), "ended"),
            0
        );
    }

    #[test_id(thsgffg)]
    #[test]
    fn a_unit_key_the_settings_lack_refuses_the_row_and_one_the_declaration_omits_stops_it_naming_the_key(
    ) {
        let row = composed!(Scripted<OnUnit>, &["UNIT_KEY"]);
        let why = (row.build)(&crate::fixture::Pins::of(&[])).refused.unwrap();
        assert!(why.contains("UNIT_KEY"), "{why}");
        let undeclared = composed!(Scripted<OnUnit>, &[]);
        let why = std::panic::catch_unwind(|| {
            (undeclared.build)(&crate::fixture::Pins::of(&[("UNIT_KEY", "u")]))
        })
        .err()
        .map(|e| *e.downcast::<String>().unwrap())
        .unwrap();
        assert!(why.starts_with("t:") && why.contains("UNIT_KEY"), "{why}");
    }

    struct OnPullRequest;

    impl Plan for OnPullRequest {
        const FORGE: &'static [decider::ForgeKind] = &[decider::ForgeKind::PullRequest];
    }

    #[test_id(tym2nt7)]
    #[test]
    fn a_decider_declaring_a_forge_kind_is_woken_by_that_kind_and_not_by_another() {
        let pins = crate::fixture::Pins::of(&[]);
        let row = composed!(Scripted<OnPullRequest>, &[]);
        assert_eq!(row.forge, [runtime::ForgeKind::PullRequest]);
        let mut rig = heard_by(&row, &pins, None);
        let mut forge = |kind| {
            let before = turns(&rig, "t").len();
            let change = runtime::event::ForgeChanged {
                repository: "r".into(),
                kind,
                number: Some(1),
                action: None,
                made_ms: None,
            };
            rig.deliver(runtime::event::FORGE_STREAM, change.kind())
                .unwrap();
            rig.advance(120_000).unwrap();
            turns(&rig, "t").len() - before
        };
        assert_eq!(forge(runtime::ForgeKind::PullRequest), 1);
        assert_eq!(forge(runtime::ForgeKind::Push), 0);
    }

    struct OnPath;

    impl Plan for OnPath {
        const WATCHES: &'static [Watch] = &[Watch::Path("WATCH_KEY")];
    }

    #[test_id(t6rzhqz)]
    #[test]
    fn a_decider_watching_the_path_of_a_config_key_is_woken_by_a_change_to_it_and_refused_without_the_key(
    ) {
        let pins = crate::fixture::Pins::of(&[("WATCH_KEY", "watched/file")]);
        let row = composed!(Scripted<OnPath>, &["WATCH_KEY"]);
        assert_eq!((row.files)(&pins), [PathBuf::from("watched/file")]);
        let mut rig = heard_by(&row, &pins, None);
        let before = turns(&rig, "t").len();
        rig.deliver_files(&["watched/file"]).unwrap();
        rig.advance(120_000).unwrap();
        assert_eq!(turns(&rig, "t").len() - before, 1);
        rig.deliver_files(&["elsewhere/file"]).unwrap();
        rig.advance(120_000).unwrap();
        assert_eq!(turns(&rig, "t").len() - before, 1);
        let why = (row.build)(&crate::fixture::Pins::of(&[])).refused.unwrap();
        assert!(why.contains("WATCH_KEY"), "{why}");
    }

    struct Rooted;

    impl Decider for Rooted {
        type State = u32;
        type Config = String;

        const WATCHES: &'static [Watch] = &[
            Watch::PathUnder("DIR_KEY", "bin"),
            Watch::ConfigLayers,
            Watch::TmuxSocketDir,
        ];
        const ARRIVALS: &'static [Watch] = &[Watch::EachPathUnder("BASES_KEY", ".marks")];

        fn watched_paths(config: &String) -> Vec<PathBuf> {
            vec![PathBuf::from(config).join("named")]
        }

        fn configure(values: &Values) -> Result<String, String> {
            values.get("NAME_KEY").map(str::to_string)
        }

        fn declares(&self) -> &[Ask] {
            &[]
        }

        fn decide(&self, input: &Input<'_, u32, String>) -> Decision<u32> {
            Decision {
                effects: vec![],
                carry: *input.carried,
                next_wake_ms: None,
            }
        }
    }

    #[test_id(t9g7er9)]
    #[test]
    fn a_decider_watches_under_a_keys_directory_the_config_layers_the_tmux_socket_directory_and_the_paths_its_config_names(
    ) {
        let _env = testkit::env(&[
            ("SPIRA_TOML", Some("a.toml:b.toml")),
            ("TMUX_TMPDIR", Some("tmx")),
        ]);
        let pins = crate::fixture::Pins::of(&[
            ("DIR_KEY", "rel"),
            ("NAME_KEY", "boxes"),
            ("BASES_KEY", "one two"),
        ]);
        assert_eq!(
            arrivals::<Rooted, _>(&pins),
            [PathBuf::from("one/.marks"), PathBuf::from("two/.marks")]
        );
        let files = watched::<Rooted, _>(&pins);
        let socket = files
            .iter()
            .find(|f| f.starts_with("tmx"))
            .expect("the socket directory");
        assert!(
            socket
                .file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with("tmux-")),
            "{files:?}"
        );
        let others: Vec<_> = files.iter().filter(|f| *f != socket).cloned().collect();
        assert_eq!(
            others,
            [
                PathBuf::from("rel/bin"),
                PathBuf::from("a.toml"),
                PathBuf::from("b.toml"),
                PathBuf::from("one/.marks"),
                PathBuf::from("two/.marks"),
                PathBuf::from("boxes/named"),
            ]
        );
        let unset = watched::<Rooted, _>(&crate::fixture::Pins::of(&[
            ("DIR_KEY", ""),
            ("NAME_KEY", "boxes"),
        ]));
        assert!(!unset.contains(&PathBuf::from("bin")), "{unset:?}");
        let refused = watched::<Rooted, _>(&crate::fixture::Pins::of(&[("DIR_KEY", "rel")]));
        assert!(!refused.iter().any(|f| f.ends_with("named")), "{refused:?}");
    }

    struct PerWord;

    impl Plan for PerWord {
        const WATCHES: &'static [Watch] = &[
            Watch::EachWord {
                key: "WORDS_KEY",
                root: Root::Run,
                under: "each",
            },
            Watch::IfSet {
                key: "MAYBE_KEY",
                root: Root::Run,
                path: "maybe",
            },
        ];
    }

    #[test_id(ttwsfjj)]
    #[test]
    fn a_decider_watches_a_directory_for_each_word_of_a_key_and_a_path_only_while_another_key_is_set(
    ) {
        let row = composed!(Scripted<PerWord>, &["WORDS_KEY", "MAYBE_KEY"]);
        let files = |words: &str, maybe: &str| {
            (row.files)(&crate::fixture::Pins::of(&[
                ("WORDS_KEY", words),
                ("MAYBE_KEY", maybe),
            ]))
        };
        assert_eq!(
            files("a b", ""),
            [PathBuf::from("run/each/a"), PathBuf::from("run/each/b")]
        );
        assert_eq!(
            files(" a ", "x"),
            [PathBuf::from("run/each/a"), PathBuf::from("run/maybe")]
        );
        assert!(files("", "").is_empty());
    }

    struct Beneath;

    impl Plan for Beneath {
        const WATCHES: &'static [Watch] = &[Watch::UnderTo(Root::Run, "sub", 1)];
    }

    #[test_id(tqzu8io)]
    #[test]
    fn a_decider_watches_the_directory_under_a_root_it_names() {
        let row = composed!(Scripted<Beneath>, &[]);
        assert_eq!(
            (row.files)(&crate::fixture::Pins::of(&[])),
            [PathBuf::from("run/sub")]
        );
    }

    struct Deep;

    impl Plan for Deep {
        const WATCHES: &'static [Watch] = &[Watch::PathTreeTo("TREE_KEY", 1), Watch::RepoMap];
    }

    struct Integrations;

    impl Plan for Integrations {
        const WATCHES: &'static [Watch] = &[Watch::EachDirFile(Root::Queue, "integrations")];
    }

    #[test_id(t10hhde)]
    #[test]
    fn a_file_in_each_directory_under_the_root_is_watched_and_a_file_beside_them_is_not() {
        let dir = testkit::TempDir::new("decide-each-dir-file");
        std::fs::create_dir_all(dir.path().join("a")).unwrap();
        std::fs::create_dir_all(dir.path().join("b")).unwrap();
        std::fs::write(dir.path().join("loose"), "").unwrap();
        struct Queued(
            std::path::PathBuf,
            std::collections::BTreeMap<String, String>,
        );
        impl crate::Settings for Queued {
            fn task_config(&self) -> &std::collections::BTreeMap<String, String> {
                &self.1
            }
            fn run_dir(&self) -> &std::path::Path {
                std::path::Path::new("")
            }
            fn queue_dir(&self) -> &std::path::Path {
                &self.0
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
        let pins = Queued(dir.path().to_path_buf(), Default::default());
        let mut watched = watched::<Scripted<Integrations>, _>(&pins);
        watched.sort();
        assert_eq!(
            watched,
            [
                dir.path().join("a/integrations"),
                dir.path().join("b/integrations")
            ]
        );
    }

    #[test_id(tmhew72)]
    #[test]
    fn a_tree_to_a_depth_holds_the_root_and_its_children_and_the_repository_map_wakes_it() {
        let dir = testkit::TempDir::new("decide-tree-depth");
        let root = dir.path().join("root");
        std::fs::create_dir_all(root.join("child/grandchild")).unwrap();
        let pins = crate::fixture::Pins::of(&[("TREE_KEY", root.to_str().unwrap())]);
        let row = composed!(Scripted<Deep>, &["TREE_KEY"]);
        let files = (row.files)(&pins);
        assert!(
            files.contains(&root) && files.contains(&root.join("child")),
            "{files:?}"
        );
        assert!(!files.contains(&root.join("child/grandchild")), "{files:?}");
        assert!(files.contains(&PathBuf::from("map")), "{files:?}");
        let mut rig = heard_by(&row, &pins, None);
        for (changed, turned) in [
            (root.join("child"), 1),
            (root.join("child/grandchild/f"), 0),
            (PathBuf::from("map"), 1),
        ] {
            let before = turns(&rig, "t").len();
            rig.deliver_files(&[changed.to_str().unwrap()]).unwrap();
            rig.advance(120_000).unwrap();
            assert_eq!(turns(&rig, "t").len() - before, turned, "{changed:?}");
        }
    }

    struct Under;

    impl Plan for Under {
        const WATCHES: &'static [Watch] = &[
            Watch::UnderTo(Root::Run, "sub", 1),
            Watch::PathOrTreeTo {
                key: "OR_KEY",
                root: Root::Run,
                under: "fallback",
                depth: 1,
            },
        ];
    }

    #[test_id(tnk4wy9)]
    #[test]
    fn a_tree_under_a_root_is_watched_to_its_depth_and_one_named_by_a_key_replaces_its_default() {
        let dir = testkit::TempDir::new("decide-under");
        let set = dir.path().join("set");
        std::fs::create_dir_all(set.join("child/deep")).unwrap();
        let row = composed!(Scripted<Under>, &["OR_KEY"]);
        let files = |key: &str| (row.files)(&crate::fixture::Pins::of(&[("OR_KEY", key)]));
        let unset = files("");
        assert!(unset.contains(&PathBuf::from("run/sub")), "{unset:?}");
        assert!(unset.contains(&PathBuf::from("run/fallback")), "{unset:?}");
        let named = files(set.to_str().unwrap());
        assert!(
            named.contains(&set) && named.contains(&set.join("child")),
            "{named:?}"
        );
        assert!(!named.contains(&set.join("child/deep")), "{named:?}");
        assert!(!named.contains(&PathBuf::from("run/fallback")), "{named:?}");
    }

    struct Below;

    impl Plan for Below {
        const WATCHES: &'static [Watch] = &[Watch::PathOrBelow {
            key: "DIR_KEY",
            root: Root::Run,
            under: "ship",
            below: &["queue/a", "queue/b"],
        }];
    }

    #[test_id(tchmpn1)]
    #[test]
    fn paths_below_the_directory_a_key_names_replace_the_same_paths_below_its_default() {
        let files = |dir: &str| {
            resolve(
                <Below as Plan>::WATCHES,
                &crate::fixture::Pins::of(&[("DIR_KEY", dir)]),
                None,
            )
        };
        assert_eq!(
            files(""),
            [
                PathBuf::from("run/ship/queue/a"),
                PathBuf::from("run/ship/queue/b")
            ]
        );
        assert_eq!(
            files("far/dir"),
            [
                PathBuf::from("far/dir/queue/a"),
                PathBuf::from("far/dir/queue/b")
            ]
        );
        let refused = std::panic::catch_unwind(|| declared_keys::<Scripted<Below>>("t", &[]));
        assert!(
            refused.is_err(),
            "the key is among those a declaration must name"
        );
    }

    struct First;

    impl Plan for First {
        const WATCHES: &'static [Watch] = &[Watch::FirstPathOrUnder {
            keys: &["A_KEY", "B_KEY"],
            root: Root::Run,
            under: "cache",
        }];
    }

    #[test_id(tfp7ou2)]
    #[test]
    fn the_first_key_holding_a_value_names_the_directory_else_the_one_under_the_root() {
        let files = |a: &str, b: &str| {
            let pins = crate::fixture::Pins::of(&[("A_KEY", a), ("B_KEY", b)]);
            resolve(<First as Plan>::WATCHES, &pins, None)
        };
        assert_eq!(files("a/dir", "b/dir"), [PathBuf::from("a/dir")]);
        assert_eq!(files("", "b/dir"), [PathBuf::from("b/dir")]);
        assert_eq!(files("", ""), [PathBuf::from("run/cache")]);
        let refused =
            std::panic::catch_unwind(|| declared_keys::<Scripted<First>>("t", &["A_KEY"]));
        assert!(
            refused.is_err(),
            "every key it reads is among those a declaration must name"
        );
    }

    struct Personas;

    impl Plan for Personas {
        const WATCHES: &'static [Watch] = &[Watch::PersonaTreeTo("projects", 1)];
    }

    #[test_id(temoifp)]
    #[test]
    fn a_path_under_each_persona_configuration_directory_is_watched_with_the_directories_below_it()
    {
        let dir = testkit::TempDir::new("decide-persona");
        let account = dir.path().join("account");
        std::fs::create_dir_all(account.join("projects/p1")).unwrap();
        let complete = spira_config::resolve::locate_home_for_process()
            .unwrap()
            .join("testlib/complete.toml");
        let doc = std::fs::read_to_string(complete).unwrap().replacen(
            "[persona.builder]\n",
            &format!(
                "[persona.builder]\nsign_ins = \"claude:{}\"\n",
                account.display()
            ),
            1,
        );
        let toml = dir.path().join("personas.toml");
        std::fs::write(&toml, doc).unwrap();
        let _env = testkit::env(&[("SPIRA_TOML", Some(toml.to_str().unwrap()))]);
        let files = resolve(
            <Personas as Plan>::WATCHES,
            &crate::fixture::Pins::of(&[]),
            None,
        );
        assert_eq!(
            files,
            [account.join("projects"), account.join("projects/p1")]
        );
    }

    struct Listed;

    impl Plan for Listed {
        const WATCHES: &'static [Watch] = &[
            Watch::PathList("ROOTS_KEY"),
            Watch::UnderTo(Root::Run, "cache", 1),
            Watch::Numbered(Root::Run, "legs", "SLOTS_KEY"),
        ];
    }

    #[test_id(tgiumfa)]
    #[test]
    fn a_list_a_subtree_and_numbered_directories_of_a_key_are_each_watched_and_the_keys_are_declared(
    ) {
        let dir = testkit::TempDir::new("decide-watch-forms");
        let cache = dir.path().join("run/cache");
        std::fs::create_dir_all(cache.join("repo/runs")).unwrap();
        let pins = crate::fixture::Pins::of(&[("ROOTS_KEY", "a/one  b/two"), ("SLOTS_KEY", "3")]);
        let files = resolve(<Listed as Plan>::WATCHES, &pins, None);
        for path in ["a/one", "b/two"] {
            assert!(files.contains(&PathBuf::from(path)), "{path} in {files:?}");
        }
        let legs: Vec<PathBuf> = (0..3)
            .map(|n| PathBuf::from("run/legs").join(n.to_string()))
            .collect();
        assert!(legs.iter().all(|l| files.contains(l)), "{files:?}");
        assert!(!files.contains(&PathBuf::from("run/legs/3")), "{files:?}");
        let none = resolve(
            <Listed as Plan>::WATCHES,
            &crate::fixture::Pins::of(&[]),
            None,
        );
        assert!(
            none.contains(&PathBuf::from("run/legs/0"))
                && !none.contains(&PathBuf::from("run/legs/1")),
            "{none:?}"
        );
        let refused =
            std::panic::catch_unwind(|| declared_keys::<Scripted<Listed>>("t", &["ROOTS_KEY"]));
        let why = *refused.unwrap_err().downcast::<String>().unwrap();
        assert!(why.contains("SLOTS_KEY"), "{why}");
    }

    struct Placed;

    impl Plan for Placed {
        const WATCHES: &'static [Watch] = &[Watch::Home("a/b"), Watch::System("ufw/ufw.conf")];
    }

    #[test_id(tm2jxdh)]
    #[test]
    fn a_path_under_the_system_directory_and_one_under_home_are_each_watched() {
        let files = resolve(
            <Placed as Plan>::WATCHES,
            &crate::fixture::Pins::of(&[]),
            None,
        );
        assert!(
            files.contains(&PathBuf::from(system_paths::ETC).join("ufw/ufw.conf")),
            "{files:?}"
        );
        let home = std::env::var_os("HOME").filter(|h| !h.is_empty());
        assert_eq!(
            files.contains(&PathBuf::from(home.clone().unwrap_or_default()).join("a/b")),
            home.is_some(),
            "{files:?}"
        );
    }

    struct Worktrees;

    impl Plan for Worktrees {
        const WATCHES: &'static [Watch] = &[Watch::Worktrees];
    }

    #[test_id(t2d0clx)]
    #[test]
    fn each_registered_repositorys_worktrees_directory_is_watched() {
        let dir = testkit::TempDir::new("decide-worktrees");
        let mut rows = vec![];
        for name in ["one", "two"] {
            let root = dir.path().join(name);
            std::fs::create_dir_all(&root).unwrap();
            testkit::git(&root, &["init", "-q", "-b", "main"]);
            rows.push(format!("{name} | {} | push | main | | | ", root.display()));
        }
        let reg = spira_config::repos::Registry::new(
            Some(&rows.join("\n")),
            &BTreeMap::new(),
            dir.path(),
        );
        let pins = crate::fixture::Pins::of(&[]);
        let files = watched_in::<Scripted<Worktrees>, _>(&pins, Some(&reg));
        let wanted: Vec<PathBuf> = ["one", "two"]
            .iter()
            .map(|n| dir.path().join(n).join(".git/worktrees"))
            .collect();
        assert_eq!(files, wanted);
    }

    struct OnTree;

    impl Plan for OnTree {
        const WATCHES: &'static [Watch] = &[Watch::PathTree("TREE_KEY")];
    }

    #[test_id(tybci7b)]
    #[test]
    fn a_tree_at_a_config_keys_path_wakes_the_decider_and_its_key_must_be_declared() {
        let dir = testkit::TempDir::new("decide-path-tree");
        let root = dir.path().join("root");
        std::fs::create_dir_all(root.join("a/b")).unwrap();
        let pins = crate::fixture::Pins::of(&[("TREE_KEY", root.to_str().unwrap())]);
        let row = composed!(Scripted<OnTree>, &["TREE_KEY"]);
        let mut rig = heard_by(&row, &pins, None);
        let before = turns(&rig, "t").len();
        rig.deliver_files(&[root.join("a/b").to_str().unwrap()])
            .unwrap();
        rig.advance(120_000).unwrap();
        assert_eq!(turns(&rig, "t").len() - before, 1);
        let undeclared = composed!(Scripted<OnTree>, &[]);
        let why = std::panic::catch_unwind(|| (undeclared.build)(&pins))
            .err()
            .map(|e| *e.downcast::<String>().unwrap())
            .unwrap();
        assert!(why.starts_with("t:") && why.contains("TREE_KEY"), "{why}");
    }

    struct EveryForge;

    impl Plan for EveryForge {
        const FORGE: &'static [decider::ForgeKind] = &decider::ForgeKind::ALL;
    }

    #[test_id(tqs6qhb)]
    #[test]
    fn the_forge_kinds_a_decider_can_declare_are_the_ones_the_scheduler_delivers() {
        let row = composed!(Scripted<EveryForge>, &[]);
        assert_eq!(row.forge, runtime::ForgeKind::ALL);
    }

    struct Plain;

    impl Plan for Plain {}

    struct Pings;

    impl Plan for Pings {
        fn acts(event: &DEvent, _: &Log) -> Vec<Effect> {
            match event {
                DEvent::Woke => vec![Effect::Emit {
                    stream: "watch.peer".into(),
                    tag: "x.ping".into(),
                    body: "hello".into(),
                }],
                _ => vec![],
            }
        }
    }

    struct Listens;

    impl Plan for Listens {
        const HEARS: &'static [&'static str] = &["x.ping"];
    }

    #[test_id(t6ne4n4)]
    #[test]
    fn an_event_a_decider_emits_onto_another_tasks_stream_reaches_the_decider_that_declares_its_tag(
    ) {
        let (sender, stream, tick) = rig_of::<Pings>("t", &[]);
        let (peer, _, _) = rig_of::<Listens>("peer", &[]);
        let mut rig = TaskRig::among(1, vec![sender, peer]).unwrap();
        rig.tick(stream, tick).unwrap();
        assert_eq!(
            turns(&rig, "peer"),
            ["heard x.ping hello delivered=[] reads={} peer=Ok(None)"]
        );
    }

    struct Reads;

    impl Plan for Reads {
        fn asks() -> Vec<Ask> {
            vec![
                Ask::read(
                    "seq",
                    vec![
                        Arg::text("event-seq"),
                        Arg::text("--since"),
                        Arg::carried("/through", "0"),
                    ], // not a path: a JSON pointer into the carry
                ),
                Ask::carry("peer"),
            ]
        }
    }

    struct Source(Mutex<Vec<Vec<Ask>>>);

    impl runtime::facts::FactSource for Source {
        fn fetch(&self, _: &str, asks: &[Ask]) -> Result<Facts, String> {
            self.0.lock().unwrap().push(asks.to_vec());
            let mut facts = Facts::default();
            for ask in asks {
                if let Ask::Read { fact, argv } = ask {
                    facts.reads.insert(fact.clone(), format!("{argv:?}"));
                }
            }
            Ok(facts)
        }
    }

    #[test_id(ta2zsfy)]
    #[test]
    fn a_read_declared_with_an_argument_from_the_carry_is_made_with_the_carry_as_it_stands() {
        let (reg, stream, tick) = rig_of::<Reads>("t", &[]);
        let source = Arc::new(Source(Mutex::new(vec![])));
        let mut rig = TaskRig::new(1, reg).unwrap().with_facts(source.clone());
        rig.tick(stream, tick.clone()).unwrap();
        rig.boot_again().unwrap();
        let seen = source.0.lock().unwrap().clone();
        let argv = |n: usize| match &seen[n][0] {
            Ask::Read { argv, .. } => argv.clone(),
            other => panic!("{other:?}"),
        };
        let with = |through: &str| {
            vec![
                Arg::text("event-seq"),
                Arg::text("--since"),
                Arg::text(through),
            ]
        };
        assert_eq!(
            (seen.len(), argv(0), argv(1)),
            (2, with("0"), with("1")),
            "{seen:?}"
        );
        assert!(
            seen.iter().all(|asks| asks.len() == 1),
            "a peer's carry is read from the scheduler, not the source: {seen:?}"
        );
    }

    #[test_id(tc9o24e)]
    #[test]
    fn another_tasks_carry_is_handed_over_as_that_task_last_carried_it() {
        let (reader, stream, tick) = rig_of::<Reads>("t", &[]);
        let (peer, peer_stream, peer_tick) = rig_of::<Plain>("peer", &[]);
        let mut rig = TaskRig::among(1, vec![reader, peer])
            .unwrap()
            .with_facts(Arc::new(Source(Mutex::new(vec![]))));
        rig.tick(stream, tick.clone()).unwrap();
        rig.tick(peer_stream, peer_tick).unwrap();
        rig.boot_again().unwrap();
        let last = turns(&rig, "t").pop().unwrap();
        assert!(
            last.ends_with("peer=Ok(Some([\"woke delivered=[] reads={} peer=Ok(None)\", \"woke delivered=[] reads={} peer=Ok(None)\"]))"),
            "{last}"
        );
        assert!(
            turns(&rig, "t")[0].ends_with("peer=Ok(None)"),
            "before the peer has carried anything there is none, and after two turns of it, both"
        );
    }

    struct ReadsAndPublished;

    impl Plan for ReadsAndPublished {
        fn asks() -> Vec<Ask> {
            vec![
                Ask::read("seq", vec![Arg::text("event-seq")]),
                Ask::Published {
                    fact: "landing.read",
                },
            ]
        }
    }

    #[test_id(tuc65kb)]
    #[test]
    fn a_turn_woken_by_a_sources_answer_is_also_given_the_reads_the_decider_declared() {
        let (reg, stream, tick) = rig_of::<ReadsAndPublished>("t", &["src.landing.read"]);
        let mut rig = TaskRig::new(1, reg)
            .unwrap()
            .with_facts(Arc::new(Source(Mutex::new(vec![]))))
            .double("src.landing.read", |_| Ok("{\"n\":1}".into()));
        rig.tick(stream, tick).unwrap();
        let turn = turns(&rig, "t").pop().unwrap();
        assert!(turn.starts_with("woke "), "{turn}");
        assert!(turn.contains("reads={\"seq\""), "{turn}");
        assert!(
            turn.contains("published={\"landing.read\": \"{\\\"n\\\":1}\"}"),
            "{turn}"
        );
    }

    struct Quiets;

    impl Plan for Quiets {
        fn acts(event: &DEvent, _: &Log) -> Vec<Effect> {
            match event {
                DEvent::Woke => vec![
                    Effect::Quiet(Request {
                        name: "t.quiet".into(),
                        key: "t.quiet:k".into(),
                        input: "in".into(),
                        deadline_ms: 1_000,
                    }),
                    ask("t.write"),
                    Effect::Probe(Request {
                        name: "t.look".into(),
                        key: String::new(),
                        input: String::new(),
                        deadline_ms: 1_000,
                    }),
                ],
                _ => vec![],
            }
        }
    }

    fn quiets_rig(reg: Registration) -> TaskRig {
        TaskRig::new(1, reg)
            .unwrap()
            .double("t.quiet", |_| Ok("t.quiet done".into()))
            .double("t.write", |_| Ok("t.write done".into()))
            .double("t.look", |_| Ok("t.look done".into()))
    }

    fn quiets_registration() -> (Registration, &'static str, EventKind) {
        rig_of::<Quiets>("t", &["t.quiet", "t.write", "t.look"])
    }

    fn requests_of(rig: &TaskRig, name: &str) -> Vec<bool> {
        rig.requested()
            .iter()
            .filter(|r| r.name == name)
            .map(|r| r.journaled)
            .collect()
    }

    fn journaled_effects_naming(rig: &TaskRig, name: &str) -> Vec<String> {
        rig.journaled()
            .iter()
            .filter(|e| e.kind.tag.starts_with("effect.") && e.kind.body.contains(name))
            .map(|e| e.kind.tag.to_string())
            .collect()
    }

    fn answer_turns_of(rig: &TaskRig, name: &str) -> Vec<String> {
        turns(rig, "t")
            .into_iter()
            .filter(|t| t.starts_with(&format!("{name} ")))
            .collect()
    }

    #[test_id(tngzyxa)]
    #[test]
    fn a_quiet_write_under_act_runs_once_and_its_answer_reaches_the_decider_unjournaled() {
        let (reg, stream, tick) = quiets_registration();
        let mut rig = quiets_rig(reg);
        rig.tick(stream, tick).unwrap();
        assert_eq!(requests_of(&rig, "t.quiet"), [false]);
        assert_eq!(
            answer_turns_of(&rig, "t.quiet"),
            ["t.quiet Succeeded(\"t.quiet done\") delivered=[] reads={} peer=Ok(None)"]
        );
        assert_eq!(
            journaled_effects_naming(&rig, "t.write"),
            [EFFECT_REQUESTED, EFFECT_SUCCEEDED]
        );
        assert_eq!(
            journaled_effects_naming(&rig, "t.quiet"),
            Vec::<String>::new()
        );
    }

    #[test_id(t3cnq80)]
    #[test]
    fn a_quiet_write_under_observe_is_withheld_unanswered_and_unjournaled_while_a_request_is_shadowed(
    ) {
        let (reg, stream, tick) = quiets_registration();
        let mut rig = quiets_rig(reg.with_mode(Mode::Observe));
        rig.tick(stream, tick).unwrap();
        assert_eq!(requests_of(&rig, "t.look"), [false]);
        assert_eq!(answer_turns_of(&rig, "t.look").len(), 1);
        assert_eq!(journaled_effects_naming(&rig, "t.write"), [EFFECT_SHADOWED]);
        assert_eq!(requests_of(&rig, "t.quiet"), Vec::<bool>::new());
        assert_eq!(answer_turns_of(&rig, "t.quiet"), Vec::<String>::new());
        assert_eq!(
            journaled_effects_naming(&rig, "t.quiet"),
            Vec::<String>::new()
        );
    }

    #[test_id(tcn865h)]
    #[test]
    fn a_quiet_work_write_under_a_halt_is_withheld_unanswered_and_unjournaled_while_a_probe_runs() {
        let (reg, stream, tick) = quiets_registration();
        let mut rig = quiets_rig(reg);
        rig.deliver(HALT_STREAM, EventKind::new(SCHEDULER_HALTED, "test"))
            .unwrap();
        rig.tick(stream, tick).unwrap();
        assert_eq!(requests_of(&rig, "t.look"), [false]);
        assert_eq!(
            answer_turns_of(&rig, "t.look"),
            ["t.look Succeeded(\"t.look done\") delivered=[] reads={} peer=Ok(None)"]
        );
        assert_eq!(journaled_effects_naming(&rig, "t.write"), [EFFECT_HELD]);
        assert_eq!(requests_of(&rig, "t.quiet"), Vec::<bool>::new());
        assert_eq!(answer_turns_of(&rig, "t.quiet"), Vec::<String>::new());
        assert_eq!(
            journaled_effects_naming(&rig, "t.quiet"),
            Vec::<String>::new()
        );
    }

    fn states(rig: &TaskRig, name: &str) -> usize {
        let tag = format!("{name}.state");
        rig.journaled().iter().filter(|e| e.kind.tag == tag).count()
    }

    fn first_words(turns: Vec<String>) -> Vec<String> {
        turns
            .iter()
            .map(|t| t.split(' ').take(2).collect::<Vec<_>>().join(" "))
            .collect()
    }

    struct AsksKeepingWhileAsking;

    impl Plan for AsksKeepingWhileAsking {
        fn acts(event: &DEvent, carried: &Log) -> Vec<Effect> {
            Asks::acts(event, carried)
        }
        fn keeps_unjournaled(event: &DEvent, _: &Log) -> bool {
            matches!(event, DEvent::Woke)
        }
    }

    #[test_id(t1s7azo)]
    #[test]
    fn a_carry_kept_unjournaled_is_handed_to_the_next_turn_and_journals_no_state() {
        let (reg, stream, tick) = rig_of::<AsksKeepingWhileAsking>("t", &["t.write"]);
        let mut rig = TaskRig::new(1, reg)
            .unwrap()
            .double("t.write", |_| Ok("the body".into()));
        rig.tick(stream, tick).unwrap();
        assert_eq!(
            first_words(turns(&rig, "t")),
            ["woke delivered=[]", "t.write Succeeded(\"the"],
            "the answered turn was handed the woken turn's kept carry"
        );
        assert_eq!(
            states(&rig, "t"),
            1,
            "only the answered turn journals: {:?}",
            rig.journaled()
        );
    }

    #[test_id(ttwzmji)]
    #[test]
    fn a_changed_carry_a_turn_does_not_ask_to_keep_unjournaled_is_journaled_as_its_state() {
        let (reg, stream, tick) = rig_of::<Asks>("t", &["t.write"]);
        let mut rig = TaskRig::new(1, reg)
            .unwrap()
            .double("t.write", |_| Ok("the body".into()));
        rig.tick(stream, tick).unwrap();
        assert_eq!(states(&rig, "t"), 2, "{:?}", rig.journaled());
    }

    struct ReadsKeepingAlways;

    impl Plan for ReadsKeepingAlways {
        fn asks() -> Vec<Ask> {
            Reads::asks()
        }
        fn keeps_unjournaled(_: &DEvent, _: &Log) -> bool {
            true
        }
    }

    #[test_id(tdk2ktc)]
    #[test]
    fn a_read_declared_with_an_argument_from_the_carry_is_made_with_the_carry_kept_unjournaled() {
        let (reg, stream, tick) = rig_of::<ReadsKeepingAlways>("t", &[]);
        let source = Arc::new(Source(Mutex::new(vec![])));
        let mut rig = TaskRig::new(1, reg).unwrap().with_facts(source.clone());
        rig.tick(stream, tick).unwrap();
        rig.boot_again().unwrap();
        let through = |n: usize| match &source.0.lock().unwrap()[n][0] {
            Ask::Read { argv, .. } => argv[2].clone(),
            other => panic!("{other:?}"),
        };
        assert_eq!((through(0), through(1)), (Arg::text("0"), Arg::text("1")));
        assert_eq!(states(&rig, "t"), 0, "{:?}", rig.journaled());
    }

    struct KeepsTheSecondWake;

    impl Plan for KeepsTheSecondWake {
        const HEARS: &'static [&'static str] = &["x.poke"];
        fn keeps_unjournaled(event: &DEvent, carried: &Log) -> bool {
            matches!(event, DEvent::Woke) && carried.through == 1
        }
    }

    #[test_id(tvh7133)]
    #[test]
    fn a_restart_hands_the_decider_the_last_carry_it_journaled_not_one_kept_unjournaled() {
        let (reg, stream, tick) = rig_of::<KeepsTheSecondWake>("t", &[]);
        let mut rig = TaskRig::new(1, reg).unwrap();
        rig.tick(stream, tick).unwrap();
        rig.boot_again().unwrap();
        assert_eq!(states(&rig, "t"), 1);
        rig.reopen(rig_of::<KeepsTheSecondWake>("t", &[]).0)
            .unwrap();
        rig.boot_again().unwrap();
        rig.deliver(stream, EventKind::new("x.poke", "p")).unwrap();
        assert_eq!(
            first_words(turns(&rig, "t")),
            ["woke delivered=[]", "woke delivered=[]", "heard x.poke"],
            "the woken turn after the restart was handed the one journaled turn and kept its own"
        );
    }

    struct WakesOnceAMinuteOn;

    impl Plan for WakesOnceAMinuteOn {
        fn wakes_at(input: &Input<'_, Log, ()>) -> Option<u64> {
            (input.carried.through == 0).then_some(input.now_ms + 60_000)
        }
    }

    #[test_id(tvu27co)]
    #[test]
    fn a_decider_that_asks_to_wake_later_is_woken_then_by_a_sweeping_scheduler() {
        let (reg, stream, tick) = rig_of::<WakesOnceAMinuteOn>("t", &[]);
        let reg = reg.with_wake(runtime::event::Wake::default());
        let mut rig = TaskRig::new(1, reg).unwrap().with_sweep();
        rig.tick(stream, tick).unwrap();
        rig.advance(120_000).unwrap();
        assert_eq!(turns(&rig, "t").len(), 2, "{:?}", rig.journaled());
    }

    struct HearsAndAsks;

    impl Plan for HearsAndAsks {
        const HEARS: &'static [&'static str] = &["x.ping"];
        fn acts(event: &DEvent, _: &Log) -> Vec<Effect> {
            match event {
                DEvent::Heard { .. } => vec![ask("t.write")],
                _ => vec![],
            }
        }
    }

    #[test_id(t3l0hrd)]
    #[test]
    fn a_heard_turn_on_another_stream_keeps_its_carry_and_requests_on_the_deciders_own_stream() {
        let (reg, _, _) = rig_of::<HearsAndAsks>("t", &["t.write"]);
        let (peer, _, _) = rig_of::<Plain>("peer", &[]);
        let mut rig = TaskRig::among(1, vec![reg, peer])
            .unwrap()
            .double("t.write", |_| Ok("done".into()));
        rig.deliver("watch.peer", EventKind::new("x.ping", "hello"))
            .unwrap();
        let turns = turns(&rig, "t");
        assert_eq!(
            first_words(turns.clone()),
            ["heard x.ping", "t.write Succeeded(\"done\")"],
            "{:?}",
            rig.journaled()
        );
        let journal = rig.journaled();
        let own = |tag: &str, stream: &str| {
            journal
                .iter()
                .filter(|e| e.kind.tag == tag && e.stream.0 == stream)
                .count()
        };
        assert_eq!(own("t.state", "watch.t"), states(&rig, "t"));
        assert_eq!(states(&rig, "t"), 2);
        assert_eq!(own("t.state", "watch.peer"), 0);
        assert_eq!(own(EFFECT_REQUESTED, "watch.peer"), 0);
        assert_eq!(own(EFFECT_REQUESTED, "watch.t"), 1);
        assert_eq!(states(&rig, "peer"), 0);
    }

    struct HearsAndWakes;

    impl Plan for HearsAndWakes {
        const HEARS: &'static [&'static str] = &["x.poke"];
        fn wakes_at(input: &Input<'_, Log, ()>) -> Option<u64> {
            matches!(input.event, DEvent::Heard { .. }).then_some(input.now_ms + 60_000)
        }
    }

    #[test_id(t3l0hwk)]
    #[test]
    fn a_heard_turn_on_another_stream_that_asks_to_wake_later_is_woken_then() {
        let (reg, _, _) = rig_of::<HearsAndWakes>("t", &[]);
        let reg = reg.with_wake(runtime::event::Wake::default());
        let (peer, _, _) = rig_of::<Plain>("peer", &[]);
        let mut rig = TaskRig::among(1, vec![reg, peer]).unwrap().with_sweep();
        rig.deliver("watch.peer", EventKind::new("x.poke", "p"))
            .unwrap();
        rig.advance(120_000).unwrap();
        assert_eq!(
            first_words(turns(&rig, "t")),
            ["heard x.poke", "woke delivered=[]"],
            "{:?}",
            rig.journaled()
        );
    }

    #[derive(Default)]
    struct WatchingHome;

    impl Decider for WatchingHome {
        type State = ();
        type Config = ();
        const WATCHES: &'static [Watch] = &[Watch::File(Root::Home, "runes/x.rune")];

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

    #[test_id(thm3f7a)]
    #[test]
    fn a_decider_watches_a_file_under_the_harness_home_and_none_where_no_home_is_named() {
        let home = testkit::TempDir::new("decider-home");
        let named = testkit::env(&[
            ("SPIRA_HOME", Some(&home.path().to_string_lossy())),
            ("SPIRA_RELEASE", None),
        ]);
        assert_eq!(
            watched::<WatchingHome, _>(&Unset),
            [home.path().join("runes").join("x.rune")]
        );
        drop(named);
        let _unnamed = testkit::env(&[("SPIRA_HOME", None), ("SPIRA_RELEASE", None)]);
        assert!(watched::<WatchingHome, _>(&Unset).is_empty());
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
