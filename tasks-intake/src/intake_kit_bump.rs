//! `intake.kit_bump`: a new release of the kit crate becomes a bump bead per site. Pattern P1.
//! Contract: `wiki/projects/spira/designs/tasks/intake-kit-bump.md`.
//!
//! # Tick
//!
//! Every 10 min (`SPIRA_RUNTIME_INTAKE_KIT_BUMP_SECS`), single-flight, no `world guard`. When
//! `SPIRA_KIT_REGISTRY` is empty the task is unconfigured and a tick does nothing.
//!
//! # Observe
//!
//! `intake.kit_bump.observe` returns a [`Snapshot`]: `release` (`newest_release` over the sparse
//! index, in-process over HTTP as the heartbeat does; a 404 or 410 means nothing is published),
//! `sites` (`git show <ref>:<file>` and the sibling `Cargo.lock`, parsed by `parse_requirement`
//! and `parse_locked`; git stays a class B child) and `open` (the carried bump joined with the
//! `LcClient` show). Sites come from `SPIRA_KIT_SITES` resolved against the repo map.
//!
//! # Decide
//!
//! The pure core is [`decide`] with `kit_bump`'s `site_specs`, `title`, `body` and `semver::admits`.
//! Per site, against the newest release: locked at or past it is current; an open bump at that
//! target is current; an open bump at an older target is amended; otherwise file, breaking when
//! the requirement does not admit the release. Carried state is `intake.kit_bump.state { bumps }`.
//!
//! # Act
//!
//! | Effect | Class | Deadline | Idempotency key | Refuses |
//! |---|---|---|---|---|
//! | `intake.kit_bump.observe` (probe) | host (http) | 30 s | tick id | a registry version that is not semver |
//! | `intake.kit_bump.file` | store | 120 s | `<site>/<release>` | a site whose carry already holds an open bump |
//! | `intake.kit_bump.amend` | store | 120 s | `<site>/<release>` | a bump whose target already equals the release |
//!
//! file: `bead.sh file "<title>" --for <persona> --repo <site>` then the label `kit-bump`; the
//! title is `update <crate> lockfile to <v> in <site>` or `upgrade <crate> to <v> (breaking) in
//! <site>`. amend: `bead.sh amend <id> --replace --note "kit-bump: target moved to <v>"`. Each
//! success is followed by an Emit of the carry. Per-site failures are a wide-event field
//! (`kit_bump.failed`), not an inbox line.
//!
//! # Silence
//!
//! An idle tick (every site current, or no release published) emits the probe only, and no Emit
//! when the bumps map is unchanged.
//!
//! # Replaces
//!
//! The `spira-kit-bump-prod` unit and the `kit-bump` binary, with its rendered conf file and its
//! state file under `$SPIRA_RUN`: all gone, and install removes both files. Its children were
//! `curl`, `git show` ×2 per site, `spira-lc show`, `bead.sh file/amend/label`. Pinned config:
//! [`KEYS`] (`SPIRA_KIT_PERSONA` stands in for the `--persona` flag's `builder` default).
//!
//! # Reverse
//!
//! None for the binary or its files: the carry is the only record and nothing renders it back.
//! Observe mode shadows `file` and `amend`.

use crate::Host;
use std::collections::BTreeMap;
use task_kernel::Settings;

use runtime::event::*;
use serde::{Deserialize, Serialize};

use kit_bump::World;

use super::trigger_groom::walk;
use super::{commands, Cycle, Transition};
use task_kernel::answers::carried;

pub const NAME: &str = "intake.kit_bump";
pub const STREAM: &str = "task.intake.kit_bump";
pub const TICK: EventKindTag = "intake.kit_bump.tick";
pub const STATE: EventKindTag = "intake.kit_bump.state";

pub const OBSERVE: &str = "intake.kit_bump.observe";
pub const FILE: &str = "intake.kit_bump.file";
pub const AMEND: &str = "intake.kit_bump.amend";
pub const EFFECTS: &[&str] = &[OBSERVE, FILE, AMEND];

pub const CADENCE_KEY: &str = "SPIRA_RUNTIME_INTAKE_KIT_BUMP_SECS";
pub const KEYS: &[&str] = &[
    CADENCE_KEY,
    "SPIRA_KIT_REGISTRY",
    "SPIRA_KIT_CRATE",
    "SPIRA_KIT_SITES",
    "SPIRA_KIT_PERSONA",
    "SPIRA_METRICS_ENDPOINT",
];

const DEADLINE_MS: u64 = 30_000;
const CYCLE: Cycle = Cycle {
    stream: STREAM,
    tick: TICK,
    observe: OBSERVE,
    deadline_ms: DEADLINE_MS,
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Site {
    pub locked: String,
    pub requirement: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Open {
    pub id: String,
    pub target: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub release: Result<Option<String>, String>,
    pub sites: BTreeMap<String, Result<Site, String>>,
    pub open: BTreeMap<String, Result<Option<Open>, String>>,
}

/// `intake.kit_bump.state`: per site, the open bump's bead id and target.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub bumps: BTreeMap<String, (String, String)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SiteState {
    Current,
    BumpOpen,
}

pub const TRANSITIONS: &[Transition<SiteState>] = &[
    Transition {
        from: SiteState::Current,
        on: "file",
        to: SiteState::BumpOpen,
        effects: &[FILE],
    },
    Transition {
        from: SiteState::BumpOpen,
        on: "amend",
        to: SiteState::BumpOpen,
        effects: &[AMEND],
    },
    Transition {
        from: SiteState::BumpOpen,
        on: "landed",
        to: SiteState::Current,
        effects: &[],
    },
];

/// The site's next state on `on`, or a refusal naming the state it is in.
pub fn step(from: SiteState, on: &str) -> Result<SiteState, String> {
    walk(TRANSITIONS, from, on)
}

/// What `intake.kit_bump.file` and `intake.kit_bump.amend` are handed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bump {
    pub site: String,
    pub title: String,
    pub body: String,
    pub target: String,
    pub persona: String,
    /// The open bump an amend retargets.
    pub id: Option<String>,
}

const STORE_DEADLINE_MS: u64 = 120_000;

/// The pure decision, with `config` the pinned [`KEYS`]: the next carry and the acts. Per site,
/// judged against the newest release: locked at or past it is
/// current; an open bump at that target is current; an open bump at an older target is amended
/// (its carried target moves now); otherwise a bump is filed, breaking when the requirement does
/// not admit the release, and carried once the file answers its id. A bump the store reads as
/// closed leaves the carry. A site the probe could not read, or a release that is not semver,
/// acts on nothing.
pub fn decide(
    carry: &Carry,
    snap: &Snapshot,
    config: &BTreeMap<String, String>,
) -> (Carry, Vec<EffectSpec>) {
    let mut next = carry.clone();
    for (site, open) in &snap.open {
        if matches!(open, Ok(None)) {
            next.bumps.remove(site);
        }
    }
    let Ok(Some(release)) = &snap.release else {
        return (next, vec![]);
    };
    let Some(latest) = kit_bump::semver::parse_version(release) else {
        return (next, vec![]);
    };
    let get = |k: &str| config.get(k).cloned().unwrap_or_default();
    let (crate_name, persona) = (get("SPIRA_KIT_CRATE"), get("SPIRA_KIT_PERSONA"));
    let mut acts = vec![];
    for (name, file) in kit_bump::site_specs(&get("SPIRA_KIT_SITES")) {
        let Some(Ok(site)) = snap.sites.get(&name) else {
            continue;
        };
        let open = match snap.open.get(&name) {
            Some(Ok(o)) => o.clone(),
            Some(Err(_)) => continue,
            None => next.bumps.get(&name).map(|(id, target)| Open {
                id: id.clone(),
                target: target.clone(),
            }),
        };
        if kit_bump::semver::parse_version(&site.locked).is_none_or(|v| v >= latest) {
            continue;
        }
        let Some(admits) = kit_bump::semver::admits(&site.requirement, release) else {
            continue;
        };
        let lib = kit_bump::Site {
            name: name.clone(),
            path: String::new(),
            git_ref: String::new(),
            file,
        };
        let body = kit_bump::body(
            &lib,
            &crate_name,
            &site.requirement,
            &site.locked,
            release,
            !admits,
        );
        let bump = |title: String, id: Option<String>| Bump {
            site: name.clone(),
            title,
            body: body.clone(),
            target: release.clone(),
            persona: persona.clone(),
            id,
        };
        match open {
            Some(o) if &o.target == release => {}
            Some(o) => {
                next.bumps
                    .insert(name.clone(), (o.id.clone(), release.clone()));
                acts.push(EffectSpec::keyed(
                    AMEND,
                    format!("{name}/{release}"),
                    serde_json::to_string(&bump(String::new(), Some(o.id))).unwrap_or_default(),
                    STORE_DEADLINE_MS,
                ));
            }
            None => acts.push(EffectSpec::keyed(
                FILE,
                format!("{name}/{release}"),
                serde_json::to_string(&bump(
                    kit_bump::title(&lib, &crate_name, release, !admits),
                    None,
                ))
                .unwrap_or_default(),
                STORE_DEADLINE_MS,
            )),
        }
    }
    (next, acts)
}

/// The spec of the request `ev` answers, read back from the stream.
fn requested_spec(view: &Projection, ev: &Event) -> Option<EffectSpec> {
    #[derive(Deserialize)]
    struct Body {
        spec: EffectSpec,
    }
    let cause = ev.cause.as_ref()?;
    let req = view
        .events(&ev.stream)
        .iter()
        .rev()
        .find(|e| &e.id == cause && e.kind.tag == EFFECT_REQUESTED)?;
    serde_json::from_str::<Body>(&req.kind.body)
        .ok()
        .map(|b| b.spec)
}

/// What the observe is handed: the pinned config and the carried bumps whose openness it reads.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObserveInput {
    pub config: BTreeMap<String, String>,
    pub bumps: BTreeMap<String, (String, String)>,
}

const TERMINAL: [&str; 4] = ["LANDED", "SUPERSEDED", "DROPPED", "DONE"];

fn real<E: Host>(e: &E, persona: &str) -> kit_bump::real::Real {
    let lc = spira_store::lc_call::LcClient::socket(e.lc_socket());
    kit_bump::real::Real::new(String::new(), persona.into(), lc)
}

/// `intake.kit_bump.observe`: the newest release over HTTP, each site's requirement and locked
/// version from its base ref, and whether each carried bump is still open. An empty
/// `SPIRA_KIT_REGISTRY` is an unconfigured kit: nothing is published.
pub fn run_observe<E: Host>(e: &E, _key: &str, s: &EffectSpec) -> Result<String, String> {
    let input: ObserveInput =
        serde_json::from_str(&s.input).map_err(|e| format!("observe input: {e}"))?;
    let get = |k: &str| input.config.get(k).cloned().unwrap_or_default();
    let (registry, crate_name) = (get("SPIRA_KIT_REGISTRY"), get("SPIRA_KIT_CRATE"));
    if registry.is_empty() {
        return serde_json::to_string(&Snapshot {
            release: Ok(None),
            sites: BTreeMap::new(),
            open: BTreeMap::new(),
        })
        .map_err(|e| e.to_string());
    }
    let release = kit_bump::real::fetch_release(&registry, &crate_name);
    let home = spira_config::resolve::locate_home_for_process()?;
    let reg = spira_config::repos::Registry::from_env(BTreeMap::new(), &home);
    let mut w = real(e, "");
    w.crate_name = crate_name;
    let sites = kit_bump::site_specs(&get("SPIRA_KIT_SITES"))
        .into_iter()
        .map(|(name, file)| {
            let site = kit_bump::real::resolve_site(&reg, &name, &file).and_then(|site| {
                Ok(Site {
                    locked: w.site_locked(&site)?,
                    requirement: w.site_requirement(&site)?,
                })
            });
            (name, site)
        })
        .collect();
    let lc = spira_store::lc_call::LcClient::socket(e.lc_socket());
    let open = input
        .bumps
        .iter()
        .map(|(site, (id, target))| {
            let open = lc
                .call(&["show", id])
                .map_err(String::from)
                .and_then(|r| match r.code {
                    1 => Ok(None),
                    0 => {
                        let doc: serde_json::Value = serde_json::from_str(&r.out)
                            .map_err(|e| format!("{id}: not JSON: {e}"))?;
                        let state = doc["bead"]["state"]
                            .as_str()
                            .ok_or_else(|| format!("{id}: no state"))?;
                        Ok((!TERMINAL.contains(&state)).then(|| Open {
                            id: id.clone(),
                            target: target.clone(),
                        }))
                    }
                    _ => Err(format!("cannot tell whether {id} is open: {}", r.why())),
                });
            (site.clone(), open)
        })
        .collect();
    serde_json::to_string(&Snapshot {
        release,
        sites,
        open,
    })
    .map_err(|e| e.to_string())
}

fn lib_site(b: &Bump) -> kit_bump::Site {
    kit_bump::Site {
        name: b.site.clone(),
        path: String::new(),
        git_ref: String::new(),
        file: String::new(),
    }
}

/// `intake.kit_bump.file`: the bump bead for the site, labelled `kit-bump`; answers its id.
pub fn run_file<E: Host>(e: &E, _key: &str, s: &EffectSpec) -> Result<String, String> {
    let b: Bump = serde_json::from_str(&s.input).map_err(|e| format!("file input: {e}"))?;
    real(e, &b.persona).file_bump(&lib_site(&b), &b.title, &b.body)
}

/// `intake.kit_bump.amend`: the open bump retargeted at the release.
pub fn run_amend<E: Host>(e: &E, _key: &str, s: &EffectSpec) -> Result<String, String> {
    let b: Bump = serde_json::from_str(&s.input).map_err(|e| format!("amend input: {e}"))?;
    let id = b.id.clone().ok_or("an amend names no bump")?;
    real(e, &b.persona)
        .amend_bump(&kit_bump::Open { id: id.clone() }, &b.body, &b.target)
        .map(|()| id)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IntakeKitBump {
    pub interval_ms: u64,
    pub config: BTreeMap<String, String>,
}

impl IntakeKitBump {
    pub fn from_settings(settings: &impl Settings) -> Result<Self, String> {
        Ok(IntakeKitBump {
            interval_ms: super::cadence_ms(settings, CADENCE_KEY)?,
            config: super::pinned(settings, KEYS)?,
        })
    }

    pub fn boot() -> (&'static str, &'static str, EventKind) {
        ("intake.kit_bump/boot", STREAM, EventKind::new(TICK, ""))
    }

    pub fn registration(self) -> Registration {
        Registration::new(NAME, self).with_rows(runtime::row_codec!(STREAM, STATE, ROW_PARTS))
    }
}

const ROW_PARTS: &[runtime::rows::Part] = &[runtime::rows::Part::Map {
    name: "bumps",
    drop: &[],
}];

impl Handler for IntakeKitBump {
    fn interests(&self) -> &[EventKindTag] {
        &[TICK, EFFECT_SUCCEEDED]
    }

    fn handle(&self, _: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        if ev.stream.0 == STREAM && ev.kind.tag == EFFECT_SUCCEEDED {
            if let Some(spec) = requested_spec(view, ev).filter(|s| s.name == FILE) {
                let Ok(b) = serde_json::from_str::<Bump>(&spec.input) else {
                    return vec![];
                };
                let carry = carried::<Carry>(view, &ev.stream, STATE);
                let mut next = carry.clone();
                next.bumps
                    .insert(b.site, (ev.kind.body.trim().to_string(), b.target));
                return commands(&carry, &next, STATE, vec![]);
            }
        }
        let input = || {
            serde_json::to_string(&ObserveInput {
                config: self.config.clone(),
                bumps: carried::<Carry>(view, &ev.stream, STATE).bumps,
            })
            .unwrap_or_default()
        };
        CYCLE.handle(self.interval_ms, view, ev, input, |body| {
            let Ok(snap) = serde_json::from_str::<Snapshot>(body) else {
                return vec![];
            };
            let carry = carried::<Carry>(view, &ev.stream, STATE);
            let (next, acts) = decide(&carry, &snap, &self.config);
            commands(&carry, &next, STATE, acts)
        })
    }
}

// ---- the task's row ----

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

impl<S: task_kernel::Settings + 'static, E: crate::Host> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: task_kernel::Reads::Only(&["lifecycle/"]),
        plane: runtime::Plane::Work,
        signal: &[],
        boot: IntakeKitBump::boot,
        cadence_ms: |s| crate::cadence(s, CADENCE_KEY),
        files: task_kernel::dirs::repo_map_files,
        units: |_| vec![],
        forge: &[],
        topics: &[task_kernel::topics::LAND_REF_TOPICS],
        period: Some(task_kernel::Period::new(
            task_kernel::Duty::Poll,
            "the crates index is read over HTTP",
            |s| crate::cadence(s, CADENCE_KEY),
        )),
        effects: EFFECTS,
        runners: &[(OBSERVE, run_observe), (FILE, run_file), (AMEND, run_amend)],
        keys: &[KEYS],
        wake: task_kernel::wake::keep,
        build: |s| crate::refuse(NAME, IntakeKitBump::from_settings(s)).registration(),
    };
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = &[
    ("intake.kit_bump.amend", runtime::pools::EffectClass::Store),
    ("intake.kit_bump.file", runtime::pools::EffectClass::Store),
    ("intake.kit_bump.observe", runtime::pools::EffectClass::Host),
];

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> BTreeMap<String, String> {
        [
            ("SPIRA_KIT_CRATE", "kit"),
            ("SPIRA_KIT_SITES", "alpha beta:sub/Cargo.toml"),
            ("SPIRA_KIT_PERSONA", "who"),
        ]
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .into()
    }

    fn site(locked: &str, requirement: &str) -> Result<Site, String> {
        Ok(Site {
            locked: locked.into(),
            requirement: requirement.into(),
        })
    }

    fn snap(release: &str, sites: &[(&str, Result<Site, String>)]) -> Snapshot {
        Snapshot {
            release: Ok(Some(release.into())),
            sites: sites
                .iter()
                .map(|(n, s)| (n.to_string(), s.clone()))
                .collect(),
            open: BTreeMap::new(),
        }
    }

    fn open(id: &str, target: &str) -> Result<Option<Open>, String> {
        Ok(Some(Open {
            id: id.into(),
            target: target.into(),
        }))
    }

    fn carrying(site: &str, id: &str, target: &str) -> Carry {
        Carry {
            bumps: [(site.to_string(), (id.to_string(), target.to_string()))].into(),
        }
    }

    fn event(tag: &str, body: &str, at: u64, id: &str, cause: Option<&str>) -> Event {
        Event {
            id: EventId(id.into()),
            stream: StreamKey(STREAM.into()),
            kind: EventKind::new(tag, body),
            at,
            cause: cause.map(|c| EventId(c.into())),
            correlation: CorrelationId("c".into()),
        }
    }

    fn requested(id: &str, spec: &EffectSpec) -> Event {
        let body = serde_json::json!({ "stream": STREAM, "spec": spec }).to_string();
        event(EFFECT_REQUESTED, &body, 1, id, None)
    }

    fn task() -> IntakeKitBump {
        IntakeKitBump {
            interval_ms: 60_000,
            config: cfg(),
        }
    }

    fn handled(events: &[Event], ev: &Event) -> Vec<Command> {
        let mut view = Projection::default();
        events.iter().for_each(|e| view.push(e));
        view.push(ev);
        task().handle(&Ctx::new(ev.at, 1), &view, ev)
    }

    fn bump_of(spec: &EffectSpec) -> Bump {
        serde_json::from_str(&spec.input).unwrap()
    }

    #[test_id(t9wci5g)]
    #[test]
    fn a_site_files_once_and_amends_while_open_and_a_landed_bump_makes_it_current_again() {
        assert_eq!(step(SiteState::Current, "file"), Ok(SiteState::BumpOpen));
        assert_eq!(step(SiteState::BumpOpen, "amend"), Ok(SiteState::BumpOpen));
        assert_eq!(step(SiteState::BumpOpen, "landed"), Ok(SiteState::Current));
        assert!(step(SiteState::BumpOpen, "file")
            .unwrap_err()
            .contains("no step on file from BumpOpen"));
        assert!(step(SiteState::Current, "amend").is_err());
    }

    #[test_id(tu8uj91)]
    #[test]
    fn a_site_behind_the_release_gets_one_bump_filed_keyed_by_site_and_release() {
        let s = snap("1.2.0", &[("alpha", site("1.0.0", "^1.0"))]);
        let (next, acts) = decide(&Carry::default(), &s, &cfg());
        assert_eq!(next, Carry::default());
        assert_eq!(acts.len(), 1);
        assert_eq!(
            (acts[0].name.as_str(), acts[0].key.as_str()),
            (FILE, "alpha/1.2.0")
        );
        assert_eq!(acts[0].deadline_ms, STORE_DEADLINE_MS);
        let b = bump_of(&acts[0]);
        assert_eq!(
            (b.site.as_str(), b.target.as_str(), b.persona.as_str()),
            ("alpha", "1.2.0", "who")
        );
        assert_eq!(b.id, None);
        assert_eq!(b.title, "update kit lockfile to 1.2.0 in alpha");
    }

    #[test_id(typvqc7)]
    #[test]
    fn a_requirement_that_does_not_admit_the_release_files_a_breaking_bump() {
        let s = snap("2.0.0", &[("alpha", site("1.0.0", "^1.0"))]);
        let (_, acts) = decide(&Carry::default(), &s, &cfg());
        assert_eq!(
            bump_of(&acts[0]).title,
            "upgrade kit to 2.0.0 (breaking) in alpha"
        );
    }

    #[test_id(t34v2ko)]
    #[test]
    fn a_site_at_or_past_the_release_or_unreadable_asks_for_nothing() {
        let sites = [
            ("alpha", site("1.2.0", "^1.0")),
            ("beta", site("1.3.0", "^1.0")),
        ];
        assert!(decide(&Carry::default(), &snap("1.2.0", &sites), &cfg())
            .1
            .is_empty());
        let unreadable = [
            ("alpha", Err("no file".to_string())),
            ("beta", site("x", "^1")),
        ];
        assert!(
            decide(&Carry::default(), &snap("1.2.0", &unreadable), &cfg())
                .1
                .is_empty()
        );
    }

    #[test_id(tbej7r0)]
    #[test]
    fn a_release_that_is_unreadable_absent_or_not_semver_acts_on_nothing() {
        let sites = [("alpha", site("1.0.0", "^1.0"))];
        for release in [
            Err("down".to_string()),
            Ok(None),
            Ok(Some("main".to_string())),
        ] {
            let mut s = snap("1.2.0", &sites);
            s.release = release;
            assert_eq!(
                decide(&Carry::default(), &s, &cfg()),
                (Carry::default(), vec![])
            );
        }
    }

    #[test_id(t8ucuep)]
    #[test]
    fn an_open_bump_at_an_older_target_is_amended_and_its_carried_target_moves_now() {
        let mut s = snap("1.2.0", &[("alpha", site("1.0.0", "^1.0"))]);
        s.open.insert("alpha".into(), open("bd-7", "1.1.0"));
        let (next, acts) = decide(&Carry::default(), &s, &cfg());
        assert_eq!(next, carrying("alpha", "bd-7", "1.2.0"));
        assert_eq!(
            (acts[0].name.as_str(), acts[0].key.as_str()),
            (AMEND, "alpha/1.2.0")
        );
        let b = bump_of(&acts[0]);
        assert_eq!((b.id.as_deref(), b.title.as_str()), (Some("bd-7"), ""));
    }

    #[test_id(t0wosqt)]
    #[test]
    fn an_open_bump_already_at_the_release_is_left_alone() {
        let mut s = snap("1.2.0", &[("alpha", site("1.0.0", "^1.0"))]);
        s.open.insert("alpha".into(), open("bd-7", "1.2.0"));
        assert!(decide(&Carry::default(), &s, &cfg()).1.is_empty());
    }

    #[test_id(trpa6w7)]
    #[test]
    fn a_bump_the_store_reads_as_closed_leaves_the_carry_and_a_new_one_is_filed() {
        let mut s = snap("1.2.0", &[("alpha", site("1.0.0", "^1.0"))]);
        s.open.insert("alpha".into(), Ok(None));
        let (next, acts) = decide(&carrying("alpha", "bd-7", "1.2.0"), &s, &cfg());
        assert!(next.bumps.is_empty());
        assert_eq!(acts[0].name, FILE);
    }

    #[test_id(t2bl4hv)]
    #[test]
    fn a_carried_bump_stands_in_for_a_site_the_probe_did_not_look_at_and_an_unreadable_one_is_skipped(
    ) {
        let s = snap("1.2.0", &[("alpha", site("1.0.0", "^1.0"))]);
        let carry = carrying("alpha", "bd-7", "1.1.0");
        let (next, acts) = decide(&carry, &s, &cfg());
        assert_eq!(acts[0].name, AMEND);
        assert_eq!(next.bumps["alpha"].1, "1.2.0");
        let mut s = s;
        s.open.insert("alpha".into(), Err("store down".into()));
        assert_eq!(decide(&carry, &s, &cfg()), (carry, vec![]));
    }

    #[test_id(tg3qwew)]
    #[test]
    fn the_tick_probes_with_the_config_and_carried_bumps_and_rearms_a_period_on() {
        let carried = event(
            STATE,
            &serde_json::to_string(&carrying("alpha", "bd-7", "1.1.0")).unwrap(),
            5,
            "st",
            None,
        );
        let out = handled(&[carried], &event(TICK, "", 1_000, "t", None));
        let Command::Probe(p) = &out[0] else {
            panic!("unexpected commands")
        };
        assert_eq!((p.name.as_str(), p.deadline_ms), (OBSERVE, DEADLINE_MS));
        let input: ObserveInput = serde_json::from_str(&p.input).unwrap();
        assert_eq!(input.config, cfg());
        assert_eq!(input.bumps, carrying("alpha", "bd-7", "1.1.0").bumps);
        assert!(matches!(&out[1], Command::Timer { at: 61_000, kind } if kind.tag == TICK));
    }

    #[test_id(tknpcbn)]
    #[test]
    fn an_observe_answer_asks_for_the_bump_and_a_filed_bump_is_carried_by_its_id() {
        let probe = requested("req", &EffectSpec::probe(OBSERVE, "", DEADLINE_MS));
        let s = snap("1.2.0", &[("alpha", site("1.0.0", "^1.0"))]);
        let answer = event(
            EFFECT_SUCCEEDED,
            &serde_json::to_string(&s).unwrap(),
            9,
            "a",
            Some("req"),
        );
        let out = handled(&[probe], &answer);
        assert!(
            matches!(&out[..], [Command::Effect(e)] if e.name == FILE && e.key == "alpha/1.2.0")
        );
        let Command::Effect(spec) = &out[0] else {
            unreachable!()
        };

        let filing = requested("file", spec);
        let filed = event(EFFECT_SUCCEEDED, " bd-9\n", 20, "f", Some("file"));
        let out = handled(&[filing], &filed);
        let [Command::Emit(k)] = &out[..] else {
            panic!("unexpected commands")
        };
        assert_eq!(k.tag, STATE);
        let carry: Carry = serde_json::from_str(&k.body).unwrap();
        assert_eq!(carry, carrying("alpha", "bd-9", "1.2.0"));
    }

    #[test_id(tam7dv7)]
    #[test]
    fn an_answer_that_is_not_a_snapshot_or_an_event_on_another_stream_is_ignored() {
        let probe = requested("req", &EffectSpec::probe(OBSERVE, "", DEADLINE_MS));
        let junk = event(EFFECT_SUCCEEDED, "not json", 9, "a", Some("req"));
        assert!(handled(&[probe], &junk).is_empty());
        let mut other = event(TICK, "", 1, "t", None);
        other.stream = StreamKey("other".into());
        assert!(handled(&[], &other).is_empty());
    }
}
