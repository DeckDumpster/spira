//! # watch.refusals — contract
//!
//! Replaces `spira-refusal-watch-prod` (`refusal-watch pass --state run/refusal-watch.state --window-secs 86400 --baseline 5 --repeat-secs 86400 --max-files 10`), pattern P1.
//!
//! ## Tick
//!
//! No period; single-flight. A change under `refusals/` wakes it, and so does the time each filed class may be filed again (`filed_at + repeat_secs`) and, after a tally still filling, one cadence later.
//!
//! ## Observe
//!
//! `watch.refusals.observe` returns `{ now, classes: [{actor, event, from_state, refusal, n, first_at, last_at, examples[(bead, at)]}] }`.
//!
//! - The source is the store verb `ops-refusals <window>`, forked before the port as `spira-lc ops-refusals 86400` and parsed by `parse` (`refusal-watch/src/lib.rs:189-215`).
//! - In the task it is the same method over the in-process `LcClient` (S7a). The lifecycle store decides what a refusal is; the task never re-derives it from events.
//! - An unreadable answer is "could not check" (today exit 3, `main.rs:96-102`). The task journals `watch.refusals.blind`, never a green pass.
//!
//! ## Decide
//!
//! - `decide(carry, snap, cfg) -> (Carry, Vec<Filing>)` is `refusal_watch::due` plus the selection: classes over baseline, not filed inside `repeat_secs`, worst first, at most `max_files`.
//! - Carry is `class key → filed_at`. Keys older than 7 × repeat are pruned. It is emitted as `watch.refusals.state`.
//! - A class is recorded only when its filing **succeeded**. The carry update therefore happens on the `effect.succeeded` of each `watch.refusals.file`, not at decide time.
//! - Config: `window_secs` 86400, `baseline` 5, `repeat_secs` 86400, `max_files` 10 (unit argv; defaults at `main.rs:13-18`).
//! - Fixtures: `refusal-watch/src/tests.rs`:
//!   - planted class over baseline filed (`:43`)
//!   - at/under baseline not filed (`:63`)
//!   - once per window (`:73`)
//!   - failed filing retried (`:92`)
//!   - batch bounded worst-first (`:101`)
//!   - malformed answer is an error (`:117`)
//!   - state round-trips (`:125`)
//!
//! ## Act
//!
//! | Effect | Class | Deadline | Idempotency key | Refuses |
//! |---|---|---|---|---|
//! | `watch.refusals.observe` (probe) | store | 5 s (S7 socket deadline) | — | — |
//! | `watch.refusals.file` | store | 120 s | `watch.refusals:<class key>:<now / repeat_secs>` | a class whose key is in carry inside the repeat window |
//!
//! - **`watch.refusals.file`** files an incident with title `refused <event> from <from_state> (<refusal>) by <actor>` (`lib.rs:158-163`). The body is `body()` (`lib.rs:270-280`), ending "…`spira-lc ops-bead <bead>` shows the whole timeline."
//! - Today that is `incident.sh file <title> -` with the body on stdin (`main.rs:58-81`), overridable by `REFUSAL_WATCH_FILER`. It becomes a library call into `incident` (plan §2).
//!
//! No inbox line. The pass summary `refusal-watch: <n> classes, <f> filed, <x> failed, <d> deferred` and `refusal-watch: filed <title>` (`main.rs:110-122`) go to `run/refusal-watch.log` via the unit's stdout, which no watchd row reads. The task drops them; the filings and the journal carry the facts.
//!
//! ## Silence
//!
//! An idle tick (no class due) emits the probe only. No `watch.refusals.state` Emit is made unless pruning changed the carry.
//!
//! Today every pass prints a summary line. That is a behaviour change, and intended (S11).
//!
//! ## Replaces
//!
//! - `spira-refusal-watch-prod.service` and `spira-refusal-watch-prod.timer` (`CPUQuota=25%`, `TimeoutStartSec=300`).
//! - Children: `spira-lc ops-refusals` (`main.rs:43`) and `incident.sh file` (`main.rs:64`).
//! - Keys pinned: the four argv numbers become settings keys `SPIRA_REFUSAL_WINDOW_SECS`, `_BASELINE`, `_REPEAT_SECS`, `_MAX_FILES` (names proposed; unverified that any such key exists today, since the values live only in the unit argv). `REFUSAL_WATCH_FILER` is a test seam and is not carried.
//!
//! The catalogue row matches the code.
//!
//! ## Reverse
//!
//! Release rollback restores the unit. Observe mode shadows `watch.refusals.file`; the carry still advances only on success, so a shadowed filing is retried after the flip.

use std::collections::BTreeMap;

use runtime::event::*;
use serde::{Deserialize, Serialize};

use crate::pattern;
use task_kernel::answers::{answered_spec, carried};

pub const NAME: &str = "watch.refusals";
pub const STREAM: &str = "watch.refusals";
pub const TICK: EventKindTag = "watch.refusals.tick";
pub const STATE: EventKindTag = "watch.refusals.state";
/// An unreadable answer: "could not check", never a green pass.
pub const BLIND: EventKindTag = "watch.refusals.blind";
pub const OBSERVE: &str = "watch.refusals.observe";
pub const FILE: &str = "watch.refusals.file";
pub const EFFECTS: &[&str] = &[OBSERVE, FILE];
/// The four numbers live only in the unit argv today; the contract's proposed keys
/// (`SPIRA_REFUSAL_WINDOW_SECS`, `_BASELINE`, `_REPEAT_SECS`, `_MAX_FILES`) are not registered,
/// so the row reads none and carries the argv as constants until they are.
pub const KEYS: &[&str] = &[];
pub const WINDOW_SECS: u64 = 86_400;
pub const BASELINE: u64 = 5;
pub const REPEAT_SECS: u64 = 86_400;
pub const MAX_FILES: usize = 10;
/// `OnUnitActiveSec=1h`.
pub const CADENCE_MS: u64 = 3_600_000;
const OBSERVE_DEADLINE_MS: u64 = 5_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub window_secs: u64,
    pub baseline: u64,
    pub repeat_secs: u64,
    pub max_files: usize,
}

impl Config {
    pub fn pinned() -> Result<Config, String> {
        Ok(Config {
            window_secs: WINDOW_SECS,
            baseline: BASELINE,
            repeat_secs: REPEAT_SECS,
            max_files: MAX_FILES,
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Class {
    pub actor: String,
    pub event: String,
    pub from_state: String,
    pub refusal: String,
    pub n: u64,
    pub first_at: u64,
    pub last_at: u64,
    pub examples: Vec<(String, u64)>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub now: u64,
    pub classes: Vec<Class>,
}

/// Today's state file: class key → when its filing succeeded.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub filed: BTreeMap<String, u64>,
}

const FILE_DEADLINE_MS: u64 = 120_000;

/// What `watch.refusals.file` is handed: the class key the carry records on success, and the
/// incident's title and body as `refusal_watch::{title, body}` wrote them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Filing {
    pub key: String,
    pub title: String,
    pub body: String,
}

fn lib_config(cfg: &Config) -> refusal_watch::Config {
    refusal_watch::Config {
        window_secs: cfg.window_secs,
        baseline: cfg.baseline,
        repeat_secs: cfg.repeat_secs,
    }
}

fn signed(n: u64) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

impl Class {
    fn lib(&self) -> refusal_watch::Class {
        refusal_watch::Class {
            actor: self.actor.clone(),
            event: self.event.clone(),
            from_state: self.from_state.clone(),
            refusal: self.refusal.clone(),
            n: self.n,
            first_at: signed(self.first_at),
            last_at: signed(self.last_at),
            examples: self
                .examples
                .iter()
                .map(|(b, at)| (b.clone(), signed(*at)))
                .collect(),
        }
    }

    fn of(c: refusal_watch::Class) -> Class {
        let at = |t: i64| u64::try_from(t).unwrap_or(0);
        Class {
            actor: c.actor,
            event: c.event,
            from_state: c.from_state,
            refusal: c.refusal,
            n: c.n,
            first_at: at(c.first_at),
            last_at: at(c.last_at),
            examples: c.examples.into_iter().map(|(b, t)| (b, at(t))).collect(),
        }
    }
}

/// The carry without keys older than 7 × repeat.
fn pruned(carry: &Carry, now: u64, cfg: &Config) -> Carry {
    let keep = cfg.repeat_secs.saturating_mul(7);
    Carry {
        filed: carry
            .filed
            .iter()
            .filter(|(_, t)| now.saturating_sub(**t) < keep)
            .map(|(k, t)| (k.clone(), *t))
            .collect(),
    }
}

/// `due` plus the selection: the filings to request, worst first, at most
/// `max_files`; the carry changes here only by pruning.
pub fn decide(
    carry: &Carry,
    snap: &Snapshot,
    now_ms: u64,
    cfg: &Config,
) -> (Carry, Vec<EffectSpec>) {
    let now = now_ms / 1000;
    let lcfg = lib_config(cfg);
    let classes: Vec<refusal_watch::Class> = snap.classes.iter().map(Class::lib).collect();
    let state = carry
        .filed
        .iter()
        .map(|(k, t)| (k.clone(), signed(*t)))
        .collect();
    let acts = refusal_watch::due(&classes, &lcfg, &state, signed(now))
        .into_iter()
        .take(cfg.max_files)
        .map(|c| {
            let f = Filing {
                key: c.key(),
                title: c.title(),
                body: refusal_watch::body(c, &lcfg),
            };
            EffectSpec::keyed(
                FILE,
                format!("watch.refusals:{}:{}", f.key, now / cfg.repeat_secs.max(1)),
                serde_json::to_string(&f).unwrap_or_default(),
                FILE_DEADLINE_MS,
            )
        })
        .collect();
    (pruned(carry, now, cfg), acts)
}

/// The carry once the filing `spec` succeeded: a class is recorded only on success.
pub fn filed(carry: &Carry, spec: &EffectSpec, now_ms: u64) -> Carry {
    let mut next = carry.clone();
    if let Ok(f) = serde_json::from_str::<Filing>(&spec.input) {
        next.filed.insert(f.key, now_ms / 1000);
    }
    next
}

/// The probe: the store's `ops-refusals <window>` over `LcClient`, parsed by `refusal_watch::parse`.
pub fn observe(cfg: &Config) -> Result<String, String> {
    let lc = spira_store::lc_call::LcClient::configured()?;
    let (now, classes) = refusal_watch::read_refusals(&lc, cfg.window_secs)
        .and_then(|j| refusal_watch::parse(&j))?;
    let snap = Snapshot {
        now: u64::try_from(now).unwrap_or(0),
        classes: classes.into_iter().map(Class::of).collect(),
    };
    serde_json::to_string(&snap).map_err(|e| e.to_string())
}

/// The filing: an incident, in-process, exactly as `incident file <title> -` files it.
pub fn file(input: &str) -> Result<String, String> {
    let f: Filing = serde_json::from_str(input).map_err(|e| format!("{FILE}: {e}"))?;
    refusal_watch::file(&f.title, &f.body).map(|_| format!("filed {}", f.title))
}

pub struct WatchRefusals {
    pub config: Result<Config, String>,
}

impl WatchRefusals {
    pub fn new(config: Config) -> Self {
        WatchRefusals { config: Ok(config) }
    }

    pub fn pinned() -> Self {
        WatchRefusals {
            config: Config::pinned(),
        }
    }

    pub fn boot() -> (&'static str, &'static str, EventKind) {
        ("watch.refusals/boot", STREAM, EventKind::new(TICK, ""))
    }

    pub fn registration(self) -> Registration {
        let refused = self.config.as_ref().err().cloned();
        Registration::new(NAME, self)
            .with_refused(refused)
            .with_rows(runtime::row_codec!(STREAM, STATE, ROW_PARTS))
    }
}

const ROW_PARTS: &[runtime::rows::Part] = &[runtime::rows::Part::Map {
    name: "filed",
    drop: &[],
}];

impl Handler for WatchRefusals {
    fn interests(&self) -> &[EventKindTag] {
        &[TICK, EFFECT_SUCCEEDED, EFFECT_FAILED]
    }

    fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        if ev.stream.0 != STREAM {
            return vec![];
        }
        if ev.kind.tag == EFFECT_FAILED {
            // An unreadable answer is "could not check", journaled, never a green pass; the store's
            // tally still filling is one, asked again a cadence later.
            return if task_kernel::answers::answers_observe(view, ev, OBSERVE) {
                vec![
                    Command::Emit(EventKind::new(BLIND, &ev.kind.body)),
                    Command::Due {
                        at: ev.at + CADENCE_MS,
                    },
                ]
            } else {
                vec![]
            };
        }
        if ev.kind.tag == TICK {
            return pattern::tick(
                ev,
                OBSERVE,
                String::new(),
                OBSERVE_DEADLINE_MS,
                ev.at + CADENCE_MS,
            );
        }
        if let Some(spec) =
            answered_spec(view, ev).filter(|s| s.name == FILE && ev.kind.tag == EFFECT_SUCCEEDED)
        {
            let carry = carried::<Carry>(view, &ev.stream, STATE);
            let next = filed(&carry, &spec, ev.at);
            let mut out = pattern::commands(STATE, &carry, &next, vec![]);
            out.extend(
                self.config
                    .as_ref()
                    .ok()
                    .and_then(|c| next_repeat(&next, ev.at, c))
                    .map(|at| Command::Due { at }),
            );
            return out;
        }
        pattern::on_answer_due(
            ctx,
            view,
            ev,
            OBSERVE,
            STATE,
            &self.config,
            decide,
            |carry, _: &Snapshot, now, cfg| next_repeat(carry, now, cfg),
        )
    }
}

/// When the earliest class filed and still inside its repeat window may be filed again, in ms.
pub fn next_repeat(carry: &Carry, now_ms: u64, cfg: &Config) -> Option<u64> {
    carry
        .filed
        .values()
        .map(|t| t.saturating_add(cfg.repeat_secs).saturating_mul(1000))
        .filter(|at| *at > now_ms)
        .min()
}

// ---- the task's row ----

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

impl<S: task_kernel::Settings + 'static, E: 'static> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: task_kernel::Reads::Looks {
            wakes: &["refusals/"],
            looks: &[
                "lifecycle/",
                "locks/lifecycle/",
                "planning/",
                "readiness/",
                "incidents/",
            ],
        },
        plane: runtime::Plane::Work,
        signal: &[],
        boot: WatchRefusals::boot,
        cadence_ms: |_| CADENCE_MS,
        files: |_| vec![],
        units: |_| vec![],
        forge: &[],
        topics: &[],
        period: None,
        effects: EFFECTS,
        runners: &[
            (OBSERVE, |_, _, _| observe(&Config::pinned()?)),
            (FILE, |_, _, s| file(&s.input)),
        ],
        keys: &[KEYS],
        wake: task_kernel::wake::keep,
        build: |_| WatchRefusals::pinned().registration(),
    };
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = &[
    ("watch.refusals.file", runtime::pools::EffectClass::Store),
    ("watch.refusals.observe", runtime::pools::EffectClass::Store),
];

#[cfg(test)]
mod tests {
    use super::*;
    use runtime::taskrig::TaskRig;

    fn config() -> Config {
        Config {
            window_secs: 50,
            baseline: 2,
            repeat_secs: 100,
            max_files: 2,
        }
    }

    fn class(actor: &str, n: u64) -> Class {
        Class {
            actor: actor.into(),
            event: "land".into(),
            from_state: "ready".into(),
            refusal: "gate red".into(),
            n,
            first_at: 10,
            last_at: 20,
            examples: vec![("bd-1".into(), 15)],
        }
    }

    fn snap(classes: Vec<Class>) -> Snapshot {
        Snapshot {
            now: 1_000,
            classes,
        }
    }

    fn filing_of(spec: &EffectSpec) -> Filing {
        serde_json::from_str(&spec.input).unwrap()
    }

    #[test_id(tzpf84h)]
    #[test]
    fn a_class_over_the_baseline_is_filed_with_its_key_title_and_body() {
        let c = class("alice", 3);
        let (_, acts) = decide(
            &Carry::default(),
            &snap(vec![c.clone()]),
            1_000_000,
            &config(),
        );
        assert_eq!(acts.len(), 1);
        assert_eq!(acts[0].name, FILE);
        let f = filing_of(&acts[0]);
        assert_eq!(f.key, "alice|land|ready|gate red");
        assert_eq!(f.title, "refused land from ready (gate red) by alice");
        assert!(
            f.body.contains("in the last 50s (baseline 2)"),
            "{}",
            f.body
        );
        assert_eq!(acts[0].key, "watch.refusals:alice|land|ready|gate red:10");
    }

    #[test_id(tx7s27g)]
    #[test]
    fn a_class_at_the_baseline_is_not_filed() {
        let (_, acts) = decide(
            &Carry::default(),
            &snap(vec![class("alice", 2)]),
            1_000_000,
            &config(),
        );
        assert!(acts.is_empty());
    }

    #[test_id(t7jac89)]
    #[test]
    fn the_worst_classes_are_filed_first_and_no_more_than_the_file_cap() {
        let classes = vec![class("a", 3), class("b", 9), class("c", 5)];
        let (_, acts) = decide(&Carry::default(), &snap(classes), 1_000_000, &config());
        let actors: Vec<String> = acts.iter().map(|a| filing_of(a).key).collect();
        assert_eq!(actors, ["b|land|ready|gate red", "c|land|ready|gate red"]);
    }

    #[test_id(t06piql)]
    #[test]
    fn a_class_filed_inside_the_repeat_window_is_not_filed_again_and_is_after_it() {
        let c = class("alice", 3);
        let mut carry = Carry::default();
        carry.filed.insert(c.lib().key(), 1_000);
        let s = snap(vec![c]);
        assert!(decide(&carry, &s, 1_099_000, &config()).1.is_empty());
        assert_eq!(decide(&carry, &s, 1_100_000, &config()).1.len(), 1);
    }

    #[test_id(td3kx94)]
    #[test]
    fn the_idempotency_key_changes_with_the_repeat_window_so_a_refile_is_a_new_request() {
        let s = snap(vec![class("alice", 3)]);
        let key_at = |ms| {
            decide(&Carry::default(), &s, ms, &config()).1[0]
                .key
                .clone()
        };
        assert_eq!(key_at(1_000_000), key_at(1_099_000));
        assert_ne!(key_at(1_000_000), key_at(1_100_000));
    }

    #[test_id(t4v4tew)]
    #[test]
    fn filed_keys_older_than_seven_repeat_windows_are_dropped_from_the_carry() {
        let mut carry = Carry::default();
        carry.filed.insert("old".into(), 1_000);
        carry.filed.insert("edge".into(), 1_001);
        carry.filed.insert("new".into(), 1_700);
        let (next, _) = decide(&carry, &snap(vec![]), 1_700_000, &config());
        let kept: Vec<&str> = next.filed.keys().map(String::as_str).collect();
        assert_eq!(kept, ["edge", "new"]);
    }

    #[test_id(t1gz8uc)]
    #[test]
    fn deciding_alone_never_records_a_class_as_filed() {
        let (next, acts) = decide(
            &Carry::default(),
            &snap(vec![class("alice", 3)]),
            1_000_000,
            &config(),
        );
        assert_eq!(acts.len(), 1);
        assert!(next.filed.is_empty());
    }

    #[test_id(ttwi0zr)]
    #[test]
    fn a_succeeded_filing_records_its_class_at_the_answer_time_in_seconds() {
        let (_, acts) = decide(
            &Carry::default(),
            &snap(vec![class("alice", 3)]),
            0,
            &config(),
        );
        let next = filed(&Carry::default(), &acts[0], 123_456);
        assert_eq!(next.filed.get("alice|land|ready|gate red"), Some(&123));
    }

    #[test_id(tiv0oxe)]
    #[test]
    fn a_filing_with_unreadable_input_records_nothing() {
        let spec = EffectSpec::keyed(FILE, "k", "not json", 1);
        assert_eq!(filed(&Carry::default(), &spec, 5_000), Carry::default());
    }

    #[test_id(tsmdqfj)]
    #[test]
    fn the_next_repeat_is_the_earliest_future_expiry_in_milliseconds() {
        let mut carry = Carry::default();
        carry.filed.insert("a".into(), 10);
        carry.filed.insert("b".into(), 40);
        assert_eq!(next_repeat(&carry, 0, &config()), Some(110_000));
        assert_eq!(next_repeat(&carry, 110_000, &config()), Some(140_000));
        assert_eq!(next_repeat(&carry, 140_000, &config()), None);
        assert_eq!(next_repeat(&Carry::default(), 0, &config()), None);
    }

    #[test_id(tdz08wg)]
    #[test]
    fn a_filing_with_unreadable_input_is_refused() {
        let err = file("{").unwrap_err();
        assert!(err.starts_with(FILE), "{err}");
    }

    fn rig(classes: Vec<Class>) -> TaskRig {
        let raw = serde_json::to_string(&snap(classes)).unwrap();
        let mut rig = TaskRig::new(5, WatchRefusals::new(config()).registration())
            .unwrap()
            .double(OBSERVE, move |_| Ok(raw.clone()))
            .double(FILE, |_| Ok("filed".into()));
        rig.tick(STREAM, EventKind::new(TICK, "")).unwrap();
        rig
    }

    fn asked(rig: &TaskRig, name: &str) -> usize {
        rig.requested().iter().filter(|r| r.name == name).count()
    }

    fn carry_journaled(rig: &TaskRig) -> Option<Carry> {
        rig.journaled()
            .iter()
            .rev()
            .find(|e| e.kind.tag == STATE)
            .and_then(|e| serde_json::from_str(&e.kind.body).ok())
    }

    #[test_id(t13k2yj)]
    #[test]
    fn a_tick_probes_once_and_rearms_a_cadence_later() {
        let mut rig = rig(vec![]);
        assert_eq!(asked(&rig, OBSERVE), 1);
        rig.advance(CADENCE_MS).unwrap();
        assert_eq!(asked(&rig, OBSERVE), 2);
    }

    #[test_id(ta125f2)]
    #[test]
    fn a_succeeded_filing_is_recorded_in_the_carry_at_the_virtual_time() {
        let mut rig = rig(vec![class("alice", 3)]);
        assert_eq!(asked(&rig, FILE), 1);
        rig.advance(0).unwrap();
        let carry = carry_journaled(&rig).unwrap();
        assert_eq!(carry.filed.get("alice|land|ready|gate red"), Some(&0));
    }

    #[test_id(tcxk69z)]
    #[test]
    fn a_failed_filing_is_not_recorded_so_the_class_is_filed_again_next_tick() {
        let raw = serde_json::to_string(&snap(vec![class("alice", 3)])).unwrap();
        let mut rig = TaskRig::new(5, WatchRefusals::new(config()).registration())
            .unwrap()
            .double(OBSERVE, move |_| Ok(raw.clone()))
            .double(FILE, |_| Err("store down".into()));
        rig.tick(STREAM, EventKind::new(TICK, "")).unwrap();
        assert!(carry_journaled(&rig).is_none_or(|c| c.filed.is_empty()));
        rig.advance(CADENCE_MS).unwrap();
        assert_eq!(asked(&rig, FILE), 2);
    }

    #[test_id(te3nel9)]
    #[test]
    fn a_class_filed_is_filed_again_only_after_its_repeat_window_has_passed() {
        let mut rig = rig(vec![class("alice", 3)]);
        assert_eq!(asked(&rig, FILE), 1);
        rig.advance(CADENCE_MS).unwrap();
        assert_eq!(asked(&rig, OBSERVE), 2);
        assert_eq!(asked(&rig, FILE), 2);
    }

    #[test_id(tt4te4x)]
    #[test]
    fn a_filed_class_wakes_the_task_when_its_repeat_window_ends() {
        let reg = WatchRefusals::new(config())
            .registration()
            .with_wake(Wake::default());
        let raw = serde_json::to_string(&snap(vec![class("alice", 3)])).unwrap();
        let mut rig = TaskRig::new(5, reg)
            .unwrap()
            .with_sweep()
            .double(OBSERVE, move |_| Ok(raw.clone()))
            .double(FILE, |_| Ok("filed".into()));
        rig.tick(STREAM, EventKind::new(TICK, "")).unwrap();
        assert_eq!(asked(&rig, OBSERVE), 1);
        rig.advance(99_999).unwrap();
        assert_eq!(asked(&rig, OBSERVE), 1);
        rig.advance(1).unwrap();
        assert_eq!(asked(&rig, OBSERVE), 2);
    }

    #[test_id(tno0pow)]
    #[test]
    fn an_idle_answer_files_nothing_and_journals_nothing() {
        let mut rig = rig(vec![class("alice", 1)]);
        rig.advance(CADENCE_MS * 2).unwrap();
        assert_eq!(asked(&rig, FILE), 0);
        assert!(rig.journaled().iter().all(|e| e.kind.tag != STATE));
    }

    #[test_id(tbawtpf)]
    #[test]
    fn a_failed_observe_is_journaled_blind_with_its_reason_and_asked_again_a_cadence_later() {
        let mut rig = TaskRig::new(5, WatchRefusals::new(config()).registration())
            .unwrap()
            .double(OBSERVE, |_| Err("tally still filling".into()));
        rig.tick(STREAM, EventKind::new(TICK, "")).unwrap();
        let blind: Vec<_> = rig
            .journaled()
            .into_iter()
            .filter(|e| e.kind.tag == BLIND)
            .collect();
        assert_eq!(blind.len(), 1);
        assert!(blind[0].kind.body.contains("tally still filling"));
        assert_eq!(asked(&rig, FILE), 0);
        rig.advance(CADENCE_MS).unwrap();
        assert_eq!(asked(&rig, OBSERVE), 2);
    }

    #[test_id(tjsqbyn)]
    #[test]
    fn a_failed_filing_is_not_journaled_blind() {
        let raw = serde_json::to_string(&snap(vec![class("alice", 3)])).unwrap();
        let mut rig = TaskRig::new(5, WatchRefusals::new(config()).registration())
            .unwrap()
            .double(OBSERVE, move |_| Ok(raw.clone()))
            .double(FILE, |_| Err("store down".into()));
        rig.tick(STREAM, EventKind::new(TICK, "")).unwrap();
        assert!(rig.journaled().iter().all(|e| e.kind.tag != BLIND));
    }

    #[test_id(tgoiwt4)]
    #[test]
    fn a_timed_out_observe_files_nothing() {
        let mut rig = TaskRig::new(5, WatchRefusals::new(config()).registration())
            .unwrap()
            .timing_out();
        rig.tick(STREAM, EventKind::new(TICK, "")).unwrap();
        assert_eq!(asked(&rig, FILE), 0);
    }

    #[test_id(tauvzlj)]
    #[test]
    fn an_unresolved_config_files_nothing_even_over_the_baseline() {
        let raw = serde_json::to_string(&snap(vec![class("alice", 99)])).unwrap();
        let task = WatchRefusals {
            config: Err("unset".into()),
        };
        let mut rig = TaskRig::new(5, task.registration())
            .unwrap()
            .double(OBSERVE, move |_| Ok(raw.clone()))
            .double(FILE, |_| Ok("filed".into()));
        rig.tick(STREAM, EventKind::new(TICK, "")).unwrap();
        assert_eq!(asked(&rig, FILE), 0);
    }
}
