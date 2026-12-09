//! `trigger.groom`: files the groomer's scheduled hygiene bead. Replaces `spira-groom-prod`
//! (ExecStartPre `world guard`; ExecStart `spira/groom-trigger.sh`). Pattern P1, stateless.
//! Contract: `wiki/projects/spira/designs/tasks/trigger-groom.md`.
//!
//! # Tick
//!
//! Runs on what its reads and [`files`] name, and when the last pass's cooldown (`SPIRA_RUNTIME_TRIGGER_GROOM_SECS`) ends while the score is over its bound. Single-flight replaces the `flock` on
//! `groom-trigger.lock`. While the world is halted the snapshot carries `halted` and nothing acts.
//!
//! # Observe
//!
//! `trigger.groom.observe` returns a [`Snapshot`]: `open_triggers` (beads labelled
//! `<scope>,<groom label>` whose lifecycle row is neither past the builder nor poisoned: the
//! `content` query plus the `LcClient` list), `lane_admitted` (`lanes::lane_admitted`),
//! `lastpass` (when the pass last heard finished on `persona/groom/pass` ended, carried), `live_owing` (READY, WORKING and REWORK
//! rows, from the S7b projection) and `landings_since_lastpass` (distinct bead ids in `git log`
//! on the home repo, parsed by `mimir_trigger::engine::parse_landing_ids`; git stays a child).
//!
//! # Decide
//!
//! `decide(snap, threshold) -> Decision`, pure and stateless, in the script's order: an
//! unreadable count files nothing and says so; an open trigger skips; an unadmitted lane skips;
//! `live_owing + landings < SPIRA_GROOM_THRESHOLD` skips (an unreadable `live_owing` counts as 0);
//! otherwise file. Fixtures port the groom-trigger shell suite and
//! `the groomer-litter-predicate suite`.
//!
//! # Act
//!
//! | Effect | Class | Deadline | Idempotency key | Refuses |
//! |---|---|---|---|---|
//! | `trigger.groom.observe` (probe) | store | 60 s | tick id | — |
//! | `trigger.groom.file` | store | 60 s | `groom-trigger/<lastpass>` | an open-trigger re-count above 0 ([`may_file`]) |
//!
//! The bead: title `Groomer pass — scheduled graph hygiene`, for `groomer`, repo the home repo,
//! priority 3, labels `delivers:note:<SPIRA_RUN>/groom.log` and `groom-trigger`, the body
//! `groom-trigger.sh` writes; bead and lifecycle row in one call. No inbox line: the skip reason
//! and the score are wide-event fields (`groom.skip`, `groom.score`).
//!
//! # Silence
//!
//! An idle tick (a trigger already open, or the score below threshold) emits only the probe. The
//! one carried state is the last finished pass, emitted when a later one is heard.
//!
//! # Replaces
//!
//! `spira-groom-prod.service` and `.timer` and their `world guard`; children `mimir-trigger` ×2,
//! `spira-lc list`, `python3`, `git log`, `bead.sh file`, `bdq update`, `flock`, `mktemp`, the
//! `lib.sh` bootstrap. Pinned config: [`KEYS`].
//!
//! # Reverse
//!
//! Release rollback restores the unit and timer; Observe mode shadows `trigger.groom.file`. No
//! state to migrate back.

use crate::Host;
use std::collections::BTreeMap;
use task_kernel::dirs::repo_map_files;
use task_kernel::Settings;

use mimir_trigger::observe as obs;
use runtime::event::*;
use serde::{Deserialize, Serialize};
use spira_pub::persona::{self, Pass};
use spira_store::lc_call::LcClient;

use super::{Bead, Cycle, Decision, Transition};
use task_kernel::answers::carried;

pub const NAME: &str = "trigger.groom";
pub const STREAM: &str = "task.trigger.groom";
pub const TICK: EventKindTag = "trigger.groom.tick";
pub const STATE: EventKindTag = "trigger.groom.state";

pub const OBSERVE: &str = "trigger.groom.observe";
pub const FILE: &str = "trigger.groom.file";
pub const EFFECTS: &[&str] = &[OBSERVE, FILE];

pub const CADENCE_KEY: &str = "SPIRA_RUNTIME_TRIGGER_GROOM_SECS";
pub const THRESHOLD_KEY: &str = "SPIRA_GROOM_THRESHOLD";
/// The lane check expands every repo's lanes column, so it reads all six lane labels.
pub const KEYS: &[&str] = &[
    CADENCE_KEY,
    "SPIRA_SCOPE_LABEL",
    "SPIRA_GROOMER_LABEL",
    THRESHOLD_KEY,
    "SPIRA_RUN",
    "SPIRA_DB",
    "SPIRA_HOME_REPO",
    "SPIRA_REPO_MAP",
    "SPIRA_PLAN_LABEL",
    "SPIRA_INCIDENT_LABEL",
    "SPIRA_MIMIR_LABEL",
    "SPIRA_SPIKE_LABEL",
    "SPIRA_CZAR_LABEL",
];

pub const TITLE: &str = "Groomer pass — scheduled graph hygiene";
pub const BODY: &str = "Scheduled trigger: the groomer persona will claim this bead, run a hygiene pass over the open bead graph (splitting unsplittable beads, merging duplicates, closing stale premises, correcting mislabelled lanes), and close this bead when finished. See spira/runes/groomer.md for the pass procedure.";

const DEADLINE_MS: u64 = 60_000;
const CYCLE: Cycle = Cycle {
    stream: STREAM,
    tick: TICK,
    observe: OBSERVE,
    deadline_ms: DEADLINE_MS,
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub halted: bool,
    pub open_triggers: Result<u64, String>,
    pub lane_admitted: bool,
    pub lastpass: i64,
    /// Epoch seconds when the snapshot was read; the cooldown is measured against it.
    #[serde(default)]
    pub now: i64,
    pub live_owing: Result<u64, String>,
    pub landings_since_lastpass: u64,
    pub home_repo: String,
}

/// One tick of a stateless trigger.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Step {
    Observe,
    Skip,
    Filed,
}

pub const TRANSITIONS: &[Transition<Step>] = &[
    Transition {
        from: Step::Observe,
        on: "unreadable",
        to: Step::Skip,
        effects: &[],
    },
    Transition {
        from: Step::Observe,
        on: "open",
        to: Step::Skip,
        effects: &[],
    },
    Transition {
        from: Step::Observe,
        on: "lane",
        to: Step::Skip,
        effects: &[],
    },
    Transition {
        from: Step::Observe,
        on: "score",
        to: Step::Skip,
        effects: &[],
    },
    Transition {
        from: Step::Observe,
        on: "file",
        to: Step::Filed,
        effects: &[FILE],
    },
];

/// The edge of `table` from `from` on `on`, or a refusal naming the state. Shared by the
/// family's stateless triggers.
pub fn walk<S: Copy + PartialEq + std::fmt::Debug>(
    table: &[Transition<S>],
    from: S,
    on: &str,
) -> Result<S, String> {
    table
        .iter()
        .find(|t| t.from == from && t.on == on)
        .map(|t| t.to)
        .ok_or_else(|| format!("no step on {on} from {from:?}"))
}

/// The tick's next step on `on`, or a refusal naming the step it is in.
pub fn step(from: Step, on: &str) -> Result<Step, String> {
    walk(TRANSITIONS, from, on)
}

/// A trigger's file guard over a fresh re-count of its open beads: only a readable 0 files.
pub fn guard(recount: &Result<u64, String>) -> Result<(), String> {
    match recount {
        Ok(0) => Ok(()),
        Ok(n) => Err(format!("{n} trigger bead(s) already open — not filing")),
        Err(e) => Err(format!("cannot count open triggers ({e}) — not filing")),
    }
}

/// The file effect's own guard: the open-trigger count it re-reads before writing.
pub fn may_file(recount: &Result<u64, String>) -> Result<(), String> {
    guard(recount)
}

/// `<scope>,<label>`, or `<label>` with no scope: the labels a trigger is deduplicated on.
pub fn dedup_labels(config: &BTreeMap<String, String>, label_key: &str) -> String {
    let get = |k: &str| config.get(k).cloned().unwrap_or_default();
    mimir_trigger::engine::trigger_labels(&get("SPIRA_SCOPE_LABEL"), &get(label_key))
}

/// The pure decision over one snapshot, with `config` the pinned [`KEYS`].
pub fn decide(snap: &Snapshot, config: &BTreeMap<String, String>) -> Decision {
    if snap.halted {
        return Decision::Skip("halted".into());
    }
    match snap.open_triggers {
        Err(_) => return Decision::Skip("unreadable".into()),
        Ok(n) if n > 0 => return Decision::Skip("open".into()),
        Ok(_) => {}
    }
    if !snap.lane_admitted {
        return Decision::Skip("lane".into());
    }
    let Some(threshold) = config
        .get(THRESHOLD_KEY)
        .and_then(|t| t.trim().parse::<u64>().ok())
    else {
        return Decision::Skip("unreadable".into());
    };
    if score(snap) < threshold {
        return Decision::Skip("score".into());
    }
    if snap.lastpass > 0 && snap.now - snap.lastpass < cooldown_s(config) {
        return Decision::Skip("cooldown".into());
    }
    let run = config.get("SPIRA_RUN").cloned().unwrap_or_default();
    let mut labels: Vec<String> = dedup_labels(config, "SPIRA_GROOMER_LABEL")
        .split(',')
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect();
    labels.extend([
        format!("delivers:note:{run}/groom.log"),
        "groom-trigger".into(),
    ]);
    Decision::File(Bead {
        title: TITLE.into(),
        kind: "task".into(),
        priority: 3,
        labels,
        body: BODY.into(),
        persona: Some("groomer".into()),
        repo: Some(snap.home_repo.clone()).filter(|r| !r.is_empty()),
    })
}

/// When the latest pass heard finished on `topic` among `delivered` ended, else `held`.
pub fn heard_pass(held: i64, topic: &str, delivered: &[String]) -> i64 {
    delivered
        .iter()
        .filter_map(|d| TopicChanged::from_delivery(d))
        .filter(|c| c.topic == topic)
        .filter_map(|c| match persona::parse(&c.payload)? {
            Pass::Finished { at, .. } => i64::try_from(at).ok(),
            _ => None,
        })
        .fold(held, i64::max)
}

/// The observe's input: the pinned config and the last pass the handler holds.
#[derive(Serialize, Deserialize)]
pub struct Look {
    pub config: BTreeMap<String, String>,
    pub lastpass: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Carry {
    #[serde(default)]
    pub lastpass: i64,
}

/// The files a trigger decides from: the repository map.
pub fn files(s: &impl Settings) -> Vec<std::path::PathBuf> {
    repo_map_files(s)
}

/// The idempotency key of a filing made from the pass that ended at `lastpass`.
pub fn filing_key(lastpass: i64) -> String {
    format!("groom-trigger/{lastpass}")
}

/// Seconds of cooldown the cadence gives a pass: no new one is filed sooner after `lastpass`.
fn cooldown_s(config: &BTreeMap<String, String>) -> i64 {
    config
        .get(CADENCE_KEY)
        .and_then(|v| v.trim().parse::<i64>().ok())
        .unwrap_or(0)
}

fn score(snap: &Snapshot) -> u64 {
    snap.live_owing.as_ref().copied().unwrap_or(0) + snap.landings_since_lastpass
}

/// While the score is at or over its bound, the moment the last pass's cooldown ends, as a time on the clock `now_ms` reads.
pub fn due(snap: &Snapshot, config: &BTreeMap<String, String>, now_ms: u64) -> Option<u64> {
    let threshold = config
        .get(THRESHOLD_KEY)
        .and_then(|t| t.trim().parse::<u64>().ok())?;
    let left_s = snap.lastpass + cooldown_s(config) - snap.now;
    (snap.lastpass > 0 && score(snap) >= threshold && left_s > 0)
        .then(|| now_ms + left_s as u64 * 1000)
}

/// What a trigger's file effect is handed: the bead, and the labels its guard re-counts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Filing {
    pub bead: Bead,
    pub dedup: String,
}

/// The file effect a trigger asks for when `decide` files.
pub fn file_effect(
    name: &str,
    key: String,
    bead: Bead,
    dedup: String,
    deadline_ms: u64,
) -> Command {
    Command::Effect(EffectSpec::keyed(
        name,
        key,
        serde_json::to_string(&Filing { bead, dedup }).unwrap_or_default(),
        deadline_ms,
    ))
}

/// The file runner every trigger shares: re-count the open triggers, refuse through `guard`
/// unless none is open, then write the bead and its lifecycle row. Answers the new id.
pub fn run_file_with<E: Host>(
    e: &E,
    s: &EffectSpec,
    guard: fn(&Result<u64, String>) -> Result<(), String>,
) -> Result<String, String> {
    let f: Filing = serde_json::from_str(&s.input).map_err(|e| format!("file input: {e}"))?;
    let lc = LcClient::socket(e.lc_socket());
    guard(&obs::open_trigger_count_on(&lc, &f.dedup))?;
    let b = &f.bead;
    groomer::trigger::file(
        &lc,
        &groomer::trigger::Filing {
            title: &b.title,
            kind: &b.kind,
            priority: b.priority,
            labels: &b.labels,
            body: &b.body,
            persona: b.persona.as_deref(),
            repo: b.repo.as_deref(),
        },
    )
}

/// Whether the world is halted: the one file `world guard` read.
pub fn halted<E: Host>(e: &E) -> bool {
    e.run_dir().join("world.halted").exists()
}

/// The observe's input: the handler's pinned config.
pub fn config_input(config: &BTreeMap<String, String>) -> String {
    serde_json::to_string(config).unwrap_or_default()
}

/// The pinned config an observe was handed.
pub fn config_of(s: &EffectSpec) -> Result<BTreeMap<String, String>, String> {
    serde_json::from_str(&s.input).map_err(|e| format!("observe input: {e}"))
}

/// `trigger.groom.observe`: the snapshot `decide` reads.
pub fn run_observe<E: Host>(e: &E, _key: &str, s: &EffectSpec) -> Result<String, String> {
    let Look { config, lastpass } =
        serde_json::from_str(&s.input).map_err(|e| format!("observe input: {e}"))?;
    let lc = LcClient::socket(e.lc_socket());
    let reg = obs::registry(&config)?;
    let labels = obs::lane_labels(&config)?;
    let lane = obs::pinned(&config, "SPIRA_GROOMER_LABEL")?;
    let live_owing = store_view::call_held(&lc, &["list", "--live"])
        .and_then(|r| {
            if r.code == 0 {
                spira_store::lc_state::parse_rows(&r.out)
            } else {
                Err(r.why())
            }
        })
        .map(|rows| {
            rows.iter()
                .filter(|r| matches!(r.state.as_str(), "READY" | "WORKING" | "REWORK"))
                .count() as u64
        });
    let home_repo = reg.home_repo().to_string();
    let snap = Snapshot {
        halted: halted(e),
        open_triggers: obs::open_trigger_count_on(
            &lc,
            &dedup_labels(&config, "SPIRA_GROOMER_LABEL"),
        ),
        lane_admitted: obs::lane_admitted(&reg, lane, &labels),
        lastpass,
        now: spira_config::vtime::now_epoch() as i64,
        live_owing,
        landings_since_lastpass: obs::landings_since(&reg, &home_repo, lastpass),
        home_repo,
    };
    serde_json::to_string(&snap).map_err(|e| e.to_string())
}

/// `trigger.groom.file`.
pub fn run_file<E: Host>(e: &E, _key: &str, s: &EffectSpec) -> Result<String, String> {
    run_file_with(e, s, may_file)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TriggerGroom {
    pub interval_ms: u64,
    pub config: BTreeMap<String, String>,
}

impl TriggerGroom {
    pub fn from_settings(settings: &impl Settings) -> Result<Self, String> {
        Ok(TriggerGroom {
            interval_ms: super::cadence_ms(settings, CADENCE_KEY)?,
            config: super::pinned(settings, KEYS)?,
        })
    }

    pub fn boot() -> (&'static str, &'static str, EventKind) {
        ("trigger.groom/boot", STREAM, EventKind::new(TICK, ""))
    }

    pub fn registration(self) -> Registration {
        Registration::new(NAME, self).with_rows(runtime::row_codec!(STREAM, STATE, ROW_PARTS))
    }
}

const ROW_PARTS: &[runtime::rows::Part] = &[runtime::rows::Part::Field("lastpass")];

impl Handler for TriggerGroom {
    fn interests(&self) -> &[EventKindTag] {
        &[TICK, EFFECT_SUCCEEDED]
    }

    fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        let carry = carried::<Carry>(view, &ev.stream, STATE);
        let lastpass = heard_pass(carry.lastpass, persona::GROOM_TOPIC, ctx.delivered());
        let mut out = CYCLE.handle_due(
            self.interval_ms,
            view,
            ev,
            || {
                let config = self.config.clone();
                serde_json::to_string(&Look { config, lastpass }).unwrap_or_default()
            },
            |body| {
                let Ok(snap) = serde_json::from_str::<Snapshot>(body) else {
                    return vec![];
                };
                ctx.event().set("groom.score", score(&snap) as i64);
                match decide(&snap, &self.config) {
                    Decision::Skip(why) => {
                        ctx.event().set("groom.skip", why.as_str());
                        vec![]
                    }
                    Decision::File(bead) => vec![file_effect(
                        FILE,
                        filing_key(snap.lastpass),
                        bead,
                        dedup_labels(&self.config, "SPIRA_GROOMER_LABEL"),
                        DEADLINE_MS,
                    )],
                }
            },
            |body| {
                serde_json::from_str::<Snapshot>(body)
                    .ok()
                    .and_then(|snap| due(&snap, &self.config, ev.at))
            },
        );
        if ev.stream.0 == STREAM && ev.kind.tag == TICK {
            out.extend(super::commands(&carry, &Carry { lastpass }, STATE, vec![]));
        }
        out
    }
}

// ---- the task's row ----

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

impl<S: task_kernel::Settings + 'static, E: crate::Host> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: task_kernel::Reads::Looks {
            wakes: &["planning/", "lifecycle/"],
            looks: &["readiness/", "locks/lifecycle/"],
        },
        plane: runtime::Plane::Work,
        signal: &[],
        boot: TriggerGroom::boot,
        cadence_ms: |s| crate::cadence(s, CADENCE_KEY),
        files: files,
        units: |_| vec![],
        forge: &[],
        topics: &[
            task_kernel::topics::LAND_REF_TOPICS,
            spira_pub::topics::WORLD_STATE,
            spira_pub::persona::GROOM_TOPIC,
        ],
        period: None,
        effects: EFFECTS,
        runners: &[(OBSERVE, run_observe), (FILE, run_file)],
        keys: &[KEYS],
        wake: task_kernel::wake::keep,
        build: |s| crate::refuse(NAME, TriggerGroom::from_settings(s)).registration(),
    };
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = &[
    ("trigger.groom.file", runtime::pools::EffectClass::Store),
    ("trigger.groom.observe", runtime::pools::EffectClass::Store),
];

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> BTreeMap<String, String> {
        [
            (CADENCE_KEY, "3600"),
            (THRESHOLD_KEY, "5"),
            ("SPIRA_SCOPE_LABEL", "scope-x"),
            ("SPIRA_GROOMER_LABEL", "groom-x"),
            ("SPIRA_RUN", "run-x"),
        ]
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .into()
    }

    fn snap() -> Snapshot {
        Snapshot {
            halted: false,
            open_triggers: Ok(0),
            lane_admitted: true,
            lastpass: 0,
            now: 10_000,
            live_owing: Ok(3),
            landings_since_lastpass: 2,
            home_repo: "home-x".into(),
        }
    }

    fn skip(s: &Snapshot) -> String {
        match decide(s, &config()) {
            Decision::Skip(why) => why,
            Decision::File(_) => "file".into(),
        }
    }

    #[test_id(t1yh9m3)]
    #[test]
    fn a_halted_world_skips_before_anything_else_is_read() {
        let s = Snapshot {
            halted: true,
            open_triggers: Err("x".into()),
            ..snap()
        };
        assert_eq!(skip(&s), "halted");
    }

    #[test_id(tck2ukk)]
    #[test]
    fn an_unreadable_or_open_trigger_count_skips() {
        let unreadable = Snapshot {
            open_triggers: Err("down".into()),
            ..snap()
        };
        assert_eq!(skip(&unreadable), "unreadable");
        let open = Snapshot {
            open_triggers: Ok(1),
            ..snap()
        };
        assert_eq!(skip(&open), "open");
    }

    #[test_id(tgi661y)]
    #[test]
    fn a_lane_that_is_not_admitted_skips() {
        let s = Snapshot {
            lane_admitted: false,
            ..snap()
        };
        assert_eq!(skip(&s), "lane");
    }

    #[test_id(thycics)]
    #[test]
    fn a_threshold_the_config_lacks_or_garbles_skips_as_unreadable() {
        let mut c = config();
        c.remove(THRESHOLD_KEY);
        assert_eq!(decide(&snap(), &c), Decision::Skip("unreadable".into()));
        c.insert(THRESHOLD_KEY.into(), "many".into());
        assert_eq!(decide(&snap(), &c), Decision::Skip("unreadable".into()));
    }

    #[test_id(t1fvnrr)]
    #[test]
    fn a_score_under_the_threshold_skips_and_one_at_it_files() {
        let under = Snapshot {
            live_owing: Ok(2),
            ..snap()
        };
        assert_eq!(skip(&under), "score");
        assert_eq!(skip(&snap()), "file");
    }

    #[test_id(txgwu6c)]
    #[test]
    fn an_unreadable_owing_count_scores_as_zero_so_only_landings_count() {
        let s = Snapshot {
            live_owing: Err("x".into()),
            landings_since_lastpass: 5,
            ..snap()
        };
        assert_eq!(score(&s), 5);
        assert_eq!(skip(&s), "file");
    }

    #[test_id(twcecmw)]
    #[test]
    fn a_pass_inside_the_cooldown_skips_and_one_exactly_a_cooldown_ago_does_not() {
        let inside = Snapshot {
            lastpass: 10_000 - 3599,
            ..snap()
        };
        assert_eq!(skip(&inside), "cooldown");
        let ended = Snapshot {
            lastpass: 10_000 - 3600,
            ..snap()
        };
        assert_eq!(skip(&ended), "file");
    }

    #[test_id(tguu2g0)]
    #[test]
    fn a_filing_carries_the_labels_persona_and_home_repo_the_config_names() {
        let Decision::File(bead) = decide(&snap(), &config()) else {
            panic!("expected a filing");
        };
        assert_eq!(bead.title, TITLE);
        assert_eq!(bead.kind, "task");
        assert_eq!(bead.priority, 3);
        assert_eq!(
            bead.labels,
            [
                "scope-x",
                "groom-x",
                "delivers:note:run-x/groom.log",
                "groom-trigger"
            ]
        );
        assert_eq!(bead.persona.as_deref(), Some("groomer"));
        assert_eq!(bead.repo.as_deref(), Some("home-x"));
        let none = Snapshot {
            home_repo: String::new(),
            ..snap()
        };
        let Decision::File(bead) = decide(&none, &config()) else {
            panic!("expected a filing");
        };
        assert_eq!(bead.repo, None);
    }

    #[test_id(tz1dx4q)]
    #[test]
    fn dedup_labels_drop_an_empty_scope() {
        let mut c = config();
        assert_eq!(dedup_labels(&c, "SPIRA_GROOMER_LABEL"), "scope-x,groom-x");
        c.insert("SPIRA_SCOPE_LABEL".into(), String::new());
        assert_eq!(dedup_labels(&c, "SPIRA_GROOMER_LABEL"), "groom-x");
    }

    #[test_id(t7kbvwe)]
    #[test]
    fn the_step_table_allows_each_skip_and_the_file_and_refuses_the_rest() {
        for on in ["unreadable", "open", "lane", "score"] {
            assert_eq!(step(Step::Observe, on), Ok(Step::Skip), "{on}");
        }
        assert_eq!(step(Step::Observe, "file"), Ok(Step::Filed));
        assert_eq!(
            step(Step::Observe, "cooldown"),
            Err("no step on cooldown from Observe".into())
        );
        assert_eq!(
            step(Step::Filed, "file"),
            Err("no step on file from Filed".into())
        );
        assert_eq!(
            step(Step::Skip, "open"),
            Err("no step on open from Skip".into())
        );
    }

    #[test_id(t9yzzv9)]
    #[test]
    fn the_file_guard_passes_only_a_readable_zero() {
        assert_eq!(guard(&Ok(0)), Ok(()));
        assert!(guard(&Ok(2)).unwrap_err().starts_with("2 trigger bead(s)"));
        assert!(guard(&Err("down".into()))
            .unwrap_err()
            .contains("cannot count open triggers (down)"));
        assert_eq!(may_file(&Ok(0)), Ok(()));
        assert!(may_file(&Ok(1)).is_err());
    }

    #[test_id(tu55bgb)]
    #[test]
    fn the_idempotency_key_names_the_pass_it_follows() {
        assert_eq!(filing_key(1234), "groom-trigger/1234");
    }

    #[test_id(tcjbgi2)]
    #[test]
    fn the_cooldown_end_is_asked_for_only_while_a_pass_exists_and_the_score_holds() {
        let held = Snapshot {
            lastpass: 9_000,
            ..snap()
        };
        assert_eq!(due(&held, &config(), 500), Some(500 + 2_600 * 1000));
        let never = Snapshot {
            lastpass: 0,
            ..snap()
        };
        assert_eq!(due(&never, &config(), 500), None);
        let low = Snapshot {
            lastpass: 9_000,
            live_owing: Ok(0),
            ..snap()
        };
        assert_eq!(due(&low, &config(), 500), None);
        let ended = Snapshot {
            lastpass: 6_400,
            ..snap()
        };
        assert_eq!(due(&ended, &config(), 500), None);
        let mut c = config();
        c.remove(THRESHOLD_KEY);
        assert_eq!(due(&held, &c, 500), None);
    }

    fn finished(topic: &str, at: u64) -> String {
        let payload = serde_json::to_string(&Pass::Finished {
            at,
            session: "s".into(),
        })
        .unwrap();
        TopicChanged {
            topic: topic.into(),
            payload,
        }
        .delivery()
    }

    #[test_id(t6mquf4)]
    #[test]
    fn the_latest_finished_pass_on_the_topic_is_the_last_pass_and_never_moves_it_back() {
        let topic = persona::GROOM_TOPIC;
        let heard = [
            finished(topic, 50),
            finished(topic, 90),
            finished(topic, 70),
        ];
        assert_eq!(heard_pass(10, topic, &heard), 90);
        assert_eq!(heard_pass(200, topic, &heard), 200);
    }

    #[test_id(tobwhbk)]
    #[test]
    fn a_pass_on_another_topic_or_one_not_finished_is_not_heard() {
        let topic = persona::GROOM_TOPIC;
        let wanted = TopicChanged {
            topic: topic.into(),
            payload: serde_json::to_string(&Pass::Wanted {
                at: 99,
                prompt: "p".into(),
            })
            .unwrap(),
        }
        .delivery();
        let heard = [
            finished(persona::MIMIR_TOPIC, 80),
            wanted,
            "not a topic".into(),
        ];
        assert_eq!(heard_pass(7, topic, &heard), 7);
    }

    #[test_id(t9mqehc)]
    #[test]
    fn the_file_effect_is_keyed_and_carries_the_bead_and_the_labels_its_guard_counts() {
        let Decision::File(bead) = decide(&snap(), &config()) else {
            panic!("expected a filing");
        };
        let Command::Effect(spec) = file_effect(FILE, "k/1".into(), bead.clone(), "a,b".into(), 77)
        else {
            panic!("expected an effect");
        };
        assert_eq!(spec.name, FILE);
        assert_eq!(spec.key, "k/1");
        assert_eq!(spec.deadline_ms, 77);
        let filing: Filing = serde_json::from_str(&spec.input).unwrap();
        assert_eq!(
            filing,
            Filing {
                bead,
                dedup: "a,b".into()
            }
        );
    }

    #[test_id(tekc7lc)]
    #[test]
    fn the_observe_input_round_trips_the_config_the_runner_reads_back() {
        let input = config_input(&config());
        assert_eq!(
            config_of(&EffectSpec::keyed(OBSERVE, "k", input, 1)),
            Ok(config())
        );
    }
}
