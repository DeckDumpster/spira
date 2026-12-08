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

use std::collections::BTreeMap;

use mimir_trigger::observe as obs;
use runtime::event::*;
use serde::{Deserialize, Serialize};
use spira_pub::persona::{self, Pass};
use spira_store::lc_call::LcClient;

use super::{Bead, Cycle, Decision, Transition};
use crate::watchers::carried;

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

/// The files a trigger decides from: the halt and the repository map.
pub fn files(s: &crate::Settings) -> Vec<std::path::PathBuf> {
    let mut files = vec![s.world.run_dir.join("world.halted")];
    files.extend(crate::tasks::repo_map_files(s));
    files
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
pub fn run_file_with(
    e: &crate::Effects,
    s: &EffectSpec,
    guard: fn(&Result<u64, String>) -> Result<(), String>,
) -> Result<String, String> {
    let f: Filing = serde_json::from_str(&s.input).map_err(|e| format!("file input: {e}"))?;
    let lc = LcClient::socket(&e.world.lc_socket);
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
pub fn halted(e: &crate::Effects) -> bool {
    e.world.run_dir.join("world.halted").exists()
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
pub fn run_observe(e: &crate::Effects, _key: &str, s: &EffectSpec) -> Result<String, String> {
    let Look { config, lastpass } =
        serde_json::from_str(&s.input).map_err(|e| format!("observe input: {e}"))?;
    let lc = LcClient::socket(&e.world.lc_socket);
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
pub fn run_file(e: &crate::Effects, _key: &str, s: &EffectSpec) -> Result<String, String> {
    run_file_with(e, s, may_file)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TriggerGroom {
    pub interval_ms: u64,
    pub config: BTreeMap<String, String>,
}

impl TriggerGroom {
    pub fn from_settings(settings: &crate::Settings) -> Result<Self, String> {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tasks::f::{asked, boot, swept, TASKS};

    const NOW: i64 = 1_800_000_000;

    fn number(s: &crate::Settings, key: &str) -> i64 {
        s.task_config[key].trim().parse().unwrap()
    }

    fn snapshot(lastpass: i64, owing: u64) -> Snapshot {
        Snapshot {
            halted: false,
            open_triggers: Ok(0),
            lane_admitted: true,
            lastpass,
            now: NOW,
            live_owing: Ok(owing),
            landings_since_lastpass: 0,
            home_repo: String::new(),
        }
    }

    fn observing(s: &crate::Settings, snap: &Snapshot) -> runtime::taskrig::TaskRig {
        let body = serde_json::to_string(snap).unwrap();
        let rig = swept(NAME, s)
            .double(OBSERVE, move |_| Ok(body.clone()))
            .double(FILE, |_| Ok(String::new()));
        boot(TASKS.iter().find(|t| t.name == NAME).unwrap(), rig)
    }

    #[test_id(tmvocjc)]
    #[test]
    fn an_owing_graph_inside_the_last_passes_cooldown_arms_a_due_at_lastpass_plus_the_cadence() {
        let s = crate::settings::fixture();
        let (cadence, threshold) = (number(&s, CADENCE_KEY), number(&s, THRESHOLD_KEY) as u64);
        let lastpass = NOW - cadence + 3;
        let mut rig = observing(&s, &snapshot(lastpass, threshold));
        assert_eq!(asked(&rig, FILE), 0, "the cooldown holds the filing");
        rig.advance(2_999).unwrap();
        assert_eq!(asked(&rig, OBSERVE), 1);
        rig.advance(1).unwrap();
        assert_eq!(
            asked(&rig, OBSERVE),
            2,
            "the observe runs when the cooldown ends"
        );
        let mut rig = observing(&s, &snapshot(lastpass, threshold - 1));
        rig.advance(120_000).unwrap();
        assert_eq!(
            asked(&rig, OBSERVE),
            1,
            "a graph under its bound arms nothing"
        );
    }

    #[test_id(tu3zl46)]
    #[test]
    fn the_filing_key_is_the_last_pass_it_was_made_from() {
        let s = crate::settings::fixture();
        let (cadence, threshold) = (number(&s, CADENCE_KEY), number(&s, THRESHOLD_KEY) as u64);
        let lastpass = NOW - cadence - 1;
        let keys = |rig: &runtime::taskrig::TaskRig| -> Vec<String> {
            rig.requested()
                .iter()
                .filter(|q| q.name == FILE)
                .map(|q| q.key.clone())
                .collect()
        };
        assert_eq!(
            keys(&observing(&s, &snapshot(lastpass, threshold))),
            [filing_key(lastpass)]
        );
        assert_eq!(
            keys(&observing(&s, &snapshot(lastpass, threshold))),
            keys(&observing(&s, &snapshot(lastpass, threshold))),
            "two passes over one input share a key"
        );
        assert_eq!(
            keys(&observing(&s, &snapshot(lastpass + 1, threshold))),
            [filing_key(lastpass + 1)],
            "a moved input is a new key"
        );
        assert_ne!(filing_key(lastpass), filing_key(lastpass + 1));
    }
}
