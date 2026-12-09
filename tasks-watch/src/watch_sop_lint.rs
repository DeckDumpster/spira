//! # watch.sop_lint — contract
//!
//! Replaces `spira-sop-lint-prod`. That unit runs `ExecStartPre=world guard`, then a shell script as `ExecStart`, with stdout and stderr appended to `run/sop-lint.log` and TimeoutStartSec=300. Pattern P1. Part of [[scheduler-consolidation-2026-11-03]].
//!
//! ## Tick
//!
//! - No period. It lints at boot and on each `world/state` message. The shelf has no event source, so a shelf that changes between those is read at the next one.
//! - Single-flight.
//! - **World halt.** Today `world guard` exits 1 when the halt stamp is present (`spira-world/src/bin/world.rs:1098-1107`), so the pass is skipped. The task instead reads the halt as a snapshot field and decides nothing while the world is halted.
//!
//! ## Observe
//!
//! `watch.sop_lint.observe` returns a `Snapshot { halted: bool, shelf: Option<BTreeMap<key, text>>, word_cap }`.
//!
//! - **`shelf`.** `None` means the shelf could not be read, which is not the same as an empty shelf (law-a-control-that-cannot-check-must-refuse; `sop/src/logic.rs:470-475`). Today `sop lint` reads it with `bdjson memories` under `bash -c '. lib.sh'` (`sop/src/real.rs:91-103` via the seam at `:20-31`). That read is retried 4 times, with backoff of 1, 2, 4 and 8 s. The target is the store's `content memories` verb through `LcClient` (S7a). `bd` is not called from this task.
//! - **`word_cap`.** It comes from `sop`'s `build_env` (`sop/src/main.rs:428`). The key name is unverified.
//! - **`halted`.** This is the world halt stamp (`spira_world::halt_stamp_in`).
//!
//! ## Decide
//!
//! `decide(snap) -> Vec<Act>` is pure, and there is no carry. It reuses `sop::logic::lint` (`sop/src/logic.rs:470-503`) over the shelf map, together with `validate` per SOP.
//!
//! The decision follows the script:
//!
//! | Snapshot | Act | Today's exit |
//! |---|---|---|
//! | `halted` | nothing | the pass is skipped by ExecStartPre |
//! | `shelf = None` | file the incident `sop lint could not read the shelf (control cannot check)`, with the lint output as its body | 3 |
//! | lint code ≠ 0 | file the incident `sop lint finding on production shelf`, with the `FAIL  {key}: {violation}` lines plus `sop: {n} of {total} SOP(s) failed — …` as its body (`logic.rs:488-494`) | 1 |
//! | clean | nothing | 0 |
//!
//! **No carry, by parity.** A standing finding re-files every hour, as it does today. The incident machinery deduplicates by reference: the reference is `incident:<slug of title>` (`incident/src/main.rs:429-432`), and an open or unclosed hit is bumped and noted, not re-filed (`incident/src/run.rs:132-142`).
//!
//! **Fixtures:**
//! - the script's selftest, with its three cases clean, finding and blind
//! - `sop/src/logic/tests.rs:461` (`lint_reports_failures_and_refuses_an_unreadable_shelf`)
//!
//! ## Act
//!
//! | Effect | Class | Deadline | Idempotency key | Refuses |
//! |---|---|---|---|---|
//! | `watch.sop_lint.observe` (probe) | store | 30 s (up to 15 s of read backoff today) | none | — |
//! | `watch.sop_lint.file_incident` | store (library call into `incident`, see §2; today `incident.sh file <title> -`) | 60 s | `watch.sop_lint:incident:<title slug>:<tick at>`. The durable dedup is the incident reference | an activation-skew payload (`run.rs:126-129`). An unreachable store holds the event on its incident row, retried by `incident.file` |
//!
//! No inbox line is written. `run/sop-lint.log` receives only the incident's own stderr. No reader of that log was found: the only hits in the release are the unit file and forensic run listings in `run/concierge-notes/ci-forensics-*`.
//!
//! ## Silence
//!
//! - A clean shelf or a halted world emits the probe only: no Emit and no effect, because the task carries no state.
//!
//! ## Replaces
//!
//! - **Units:** `spira-sop-lint-prod.service` and `spira-sop-lint-prod.timer`. There is no watchd row.
//! - **Children forked today:**
//!   - `world guard` (ExecStartPre)
//!   - `sop lint`, which in turn forks `bash -c . lib.sh; bdjson memories` (`sop/src/real.rs:29-31`)
//!   - `incident.sh file`, which sources `lib.sh` and execs `incident` (`spira/incident.sh:31-36`)
//! - **Config pinned (S10):** `SOP_LINT_SOP` and `SOP_LINT_FILER` are test seams and drop away. Pinned are the sop word cap (key unverified) and the incident filer's `SPIRA_DB`.
//!
//! ## Reverse
//!
//! - Release rollback restores the unit.
//! - Observe mode shadows `file_incident`, and the shadowed spec carries the title and body for parity review.

use std::collections::BTreeMap;

use runtime::event::*;
use serde::{Deserialize, Serialize};
use spira_config::process::cfg;

use crate::{pattern, Host};

pub const NAME: &str = "watch.sop_lint";
pub const STREAM: &str = "watch.sop_lint";
pub const TICK: EventKindTag = "watch.sop_lint.tick";
/// Never emitted: the task carries no state. Named so the shared answer path has a tag.
pub const STATE: EventKindTag = "watch.sop_lint.state";
pub const OBSERVE: &str = "watch.sop_lint.observe";
pub const FILE_INCIDENT: &str = "watch.sop_lint.file_incident";
pub const CLOSE_INCIDENT: &str = "watch.sop_lint.close_incident";
pub const EFFECTS: &[&str] = &[OBSERVE, FILE_INCIDENT, CLOSE_INCIDENT];
/// The incident filer's store. The sop word cap's key is unverified in the contract and not read.
pub const KEYS: &[&str] = &["SPIRA_DB"];
/// `OnUnitActiveSec=1h`.
pub const CADENCE_MS: u64 = 3_600_000;
const OBSERVE_DEADLINE_MS: u64 = 30_000;
pub const BLIND_TITLE: &str = "sop lint could not read the shelf (control cannot check)";
pub const FINDING_TITLE: &str = "sop lint finding on production shelf";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub db: String,
}

impl Config {
    pub fn pinned() -> Result<Config, String> {
        Ok(Config {
            db: cfg("SPIRA_DB")?,
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub halted: bool,
    /// `None` is a shelf that could not be read, not an empty one.
    pub shelf: Option<BTreeMap<String, String>>,
    pub word_cap: u64,
    /// The references of this task's incidents still open; one the store could not list is left out.
    #[serde(default)]
    pub open: Vec<String>,
}

/// What `file_incident` takes: `incident file <title> -` with `body` on stdin, as a library call.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Filing {
    pub title: String,
    pub body: String,
}

const FILE_DEADLINE_MS: u64 = 60_000;

/// The shelf as `sop lint` reads it, from the snapshot: `None` is the unreadable shelf.
struct Shelf<'a>(Option<&'a BTreeMap<String, String>>);

impl sop::ports::Bd for Shelf<'_> {
    fn remember(&self, _: &str, _: &str) -> Result<(), String> {
        Err("watch.sop_lint reads the shelf only".into())
    }
    fn recall(&self, key: &str) -> Option<String> {
        self.0?.get(key).cloned()
    }
    fn forget(&self, _: &str) -> bool {
        false
    }
    fn memories_json(&self) -> Option<String> {
        self.0.and_then(|m| serde_json::to_string(m).ok())
    }
    fn note(&self, _: &str, _: &str) -> bool {
        false
    }
}

/// What `sop lint 2>&1` printed and its exit code, from `sop::logic::lint` over `snap`'s shelf.
pub fn lint(snap: &Snapshot) -> (i32, String) {
    let cap = usize::try_from(snap.word_cap).unwrap_or(usize::MAX);
    let r = sop::logic::lint(&Shelf(snap.shelf.as_ref()), cap);
    (
        r.code,
        r.out
            .iter()
            .chain(&r.err)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n"),
    )
}

/// What `close_incident` takes: the incident's reference and the reading that ended its condition.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Closing {
    pub reference: String,
    pub evidence: String,
}

/// The close of `title`'s incident when the snapshot holds it open.
fn closing(snap: &Snapshot, title: &str, evidence: &str) -> Option<EffectSpec> {
    let reference = incident::intake::title_reference(title);
    snap.open.contains(&reference).then(|| {
        let input = serde_json::to_string(&Closing {
            reference: reference.clone(),
            evidence: format!("moot: {evidence}"),
        })
        .unwrap_or_default();
        EffectSpec::keyed(
            CLOSE_INCIDENT,
            format!("watch.sop_lint:close:{reference}"),
            input,
            FILE_DEADLINE_MS,
        )
    })
}

/// `sop::logic::lint` over the shelf: file(blind) or file(finding), closing the incident each
/// reading ends; nothing while halted. A shelf that could not be read ends nothing.
pub fn decide(snap: &Snapshot, _cfg: &Config) -> Vec<EffectSpec> {
    if snap.halted {
        return vec![];
    }
    let (code, out) = lint(snap);
    // The blind refusal is read from the output, before the code.
    let title = if out.contains("could not read the shelf") {
        BLIND_TITLE
    } else if code != 0 {
        FINDING_TITLE
    } else {
        return [
            closing(
                snap,
                BLIND_TITLE,
                "sop lint read the production shelf again",
            ),
            closing(
                snap,
                FINDING_TITLE,
                "sop lint read the production shelf and found no violation",
            ),
        ]
        .into_iter()
        .flatten()
        .collect();
    };
    let input = serde_json::to_string(&Filing {
        title: title.into(),
        body: out,
    })
    .unwrap_or_default();
    let mut acts = vec![EffectSpec::keyed(
        FILE_INCIDENT,
        format!("watch.sop_lint:incident:{title}"),
        input,
        FILE_DEADLINE_MS,
    )];
    if title == FINDING_TITLE {
        acts.extend(closing(
            snap,
            BLIND_TITLE,
            "sop lint read the production shelf again",
        ));
    }
    acts
}

/// The sop word cap `sop lint` applies when `SOP_WORD_CAP` is unset (`sop/src/main.rs:47`); the
/// key is not registered config, so the default is the one production ran.
pub const WORD_CAP: u64 = 250;

/// The probe: the halt stamp, and the shelf over the store's `content memories --json`. A failed
/// or unparseable read is `shelf: None`, the blind case, never an empty shelf.
pub fn observe<E: Host>(e: &E, _key: &str, _spec: &EffectSpec) -> Result<String, String> {
    let halted = e.run_dir().join("world.halted").exists();
    let shelf = if halted {
        None
    } else {
        spira_store::lc_call::LcClient::socket(e.lc_socket())
            .answer(&["content", "memories", "--json"])
            .ok()
            .and_then(|raw| sop::shelf::parse(&raw))
    };
    let open = if halted || shelf.is_none() {
        vec![]
    } else {
        open_references()
    };
    serde_json::to_string(&Snapshot {
        halted,
        shelf,
        word_cap: WORD_CAP,
        open,
    })
    .map_err(|e| e.to_string())
}

/// Which of this task's incidents are open; the store not answering lists none, so none closes.
fn open_references() -> Vec<String> {
    use incident::clear::Open;
    let Ok(bd) = incident::real::RealBd::from_env() else {
        return vec![];
    };
    let store = incident::clear::Real(bd);
    [BLIND_TITLE, FINDING_TITLE]
        .into_iter()
        .map(incident::intake::title_reference)
        .filter(|r| store.open_with(r).is_ok_and(|ids| !ids.is_empty()))
        .collect()
}

/// The filing, in-process as `incident file <title> -` files it: deduplicated on the incident
/// reference, held on its incident row while the content store is down.
pub fn file_incident<E>(_e: &E, _key: &str, spec: &EffectSpec) -> Result<String, String> {
    let f: Filing = serde_json::from_str(&spec.input)
        .map_err(|e| format!("{FILE_INCIDENT}: bad input: {e}"))?;
    incident::intake::file_payload_with(&f.title, f.body.as_bytes(), |e| {
        e.clear = incident::clear::by(incident::clear::SOP_LINT)
    })?;
    Ok(format!("filed: {}", f.title))
}

/// Closes the incident whose condition the lint no longer reads, cause `cleared`.
pub fn close_incident<E>(_e: &E, _key: &str, spec: &EffectSpec) -> Result<String, String> {
    let c: Closing = serde_json::from_str(&spec.input)
        .map_err(|e| format!("{CLOSE_INCIDENT}: bad input: {e}"))?;
    let bd = incident::real::RealBd::from_env()?;
    incident::clear::close_cleared(&incident::clear::Real(bd), &c.reference, &c.evidence)
}

pub struct WatchSopLint {
    pub config: Result<Config, String>,
}

impl WatchSopLint {
    pub fn new(config: Config) -> Self {
        WatchSopLint { config: Ok(config) }
    }

    pub fn pinned() -> Self {
        WatchSopLint {
            config: Config::pinned(),
        }
    }

    pub fn boot() -> (&'static str, &'static str, EventKind) {
        ("watch.sop_lint/boot", STREAM, EventKind::new(TICK, ""))
    }

    pub fn registration(self) -> Registration {
        let refused = self.config.as_ref().err().cloned();
        Registration::new(NAME, self).with_refused(refused)
    }
}

impl Handler for WatchSopLint {
    fn interests(&self) -> &[EventKindTag] {
        &[TICK, EFFECT_SUCCEEDED]
    }

    fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        if ev.stream.0 != STREAM {
            return vec![];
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
        pattern::on_answer(
            ctx,
            view,
            ev,
            OBSERVE,
            STATE,
            &self.config,
            |_: &(), snap: &Snapshot, _, config: &Config| ((), decide(snap, config)),
        )
    }
}

// ---- the task's row ----

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

impl<S: task_kernel::Settings + 'static, E: crate::Host> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: task_kernel::Reads::Looks {
            wakes: &[],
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
        boot: WatchSopLint::boot,
        cadence_ms: |_| CADENCE_MS,
        files: |_| vec![],
        units: |_| vec![],
        forge: &[],
        topics: task_kernel::topics::HEARS_WORLD,
        period: None,
        effects: EFFECTS,
        runners: &[
            (OBSERVE, observe),
            (FILE_INCIDENT, file_incident),
            (CLOSE_INCIDENT, close_incident),
        ],
        keys: &[KEYS],
        wake: task_kernel::wake::keep,
        build: |_| WatchSopLint::pinned().registration(),
    };
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = &[
    (
        "watch.sop_lint.close_incident",
        runtime::pools::EffectClass::Store,
    ),
    (
        "watch.sop_lint.file_incident",
        runtime::pools::EffectClass::Store,
    ),
    ("watch.sop_lint.observe", runtime::pools::EffectClass::Store),
];

#[cfg(test)]
mod tests {
    use super::*;
    use runtime::taskrig::TaskRig;

    fn config() -> Config {
        Config {
            db: "nowhere/db-x".into(),
        }
    }

    fn shelf(rows: &[(&str, &str)]) -> Option<BTreeMap<String, String>> {
        Some(
            rows.iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        )
    }

    fn snap(shelf: Option<BTreeMap<String, String>>, open: &[&str]) -> Snapshot {
        Snapshot {
            halted: false,
            shelf,
            word_cap: 5,
            open: open.iter().map(|r| r.to_string()).collect(),
        }
    }

    fn blind_ref() -> String {
        incident::intake::title_reference(BLIND_TITLE)
    }

    fn finding_ref() -> String {
        incident::intake::title_reference(FINDING_TITLE)
    }

    fn violating() -> Option<BTreeMap<String, String>> {
        shelf(&[("sop-bad", "")])
    }

    fn names(acts: &[EffectSpec]) -> Vec<&str> {
        acts.iter().map(|a| a.name.as_str()).collect()
    }

    #[test_id(t83lc0x)]
    #[test]
    fn an_empty_shelf_lints_clean_and_a_missing_one_refuses_to_report_clean() {
        let (code, out) = lint(&snap(shelf(&[]), &[]));
        assert_eq!(code, 0, "{out}");
        let (code, out) = lint(&snap(None, &[]));
        assert_eq!(code, 1);
        assert!(out.contains("could not read the shelf"), "{out}");
    }

    #[test_id(tbggdog)]
    #[test]
    fn a_shelf_that_could_not_be_read_files_the_blind_incident_with_the_lint_output() {
        let acts = decide(&snap(None, &[]), &config());
        assert_eq!(names(&acts), [FILE_INCIDENT]);
        assert_eq!(
            acts[0].key,
            format!("watch.sop_lint:incident:{BLIND_TITLE}")
        );
        let f: Filing = serde_json::from_str(&acts[0].input).unwrap();
        assert_eq!(f.title, BLIND_TITLE);
        assert!(f.body.contains("could not read the shelf"), "{}", f.body);
    }

    #[test_id(tzny53t)]
    #[test]
    fn an_unreadable_shelf_closes_nothing_even_when_both_incidents_are_open() {
        let open = [blind_ref(), finding_ref()];
        let open: Vec<&str> = open.iter().map(String::as_str).collect();
        let acts = decide(&snap(None, &open), &config());
        assert_eq!(names(&acts), [FILE_INCIDENT]);
    }

    #[test_id(t1csaar)]
    #[test]
    fn a_violating_sop_files_the_finding_incident_naming_the_failing_key() {
        let acts = decide(&snap(violating(), &[]), &config());
        assert_eq!(names(&acts), [FILE_INCIDENT]);
        assert_eq!(
            acts[0].key,
            format!("watch.sop_lint:incident:{FINDING_TITLE}")
        );
        let f: Filing = serde_json::from_str(&acts[0].input).unwrap();
        assert_eq!(f.title, FINDING_TITLE);
        assert!(f.body.contains("FAIL  sop-bad"), "{}", f.body);
    }

    #[test_id(tktjdzh)]
    #[test]
    fn a_readable_shelf_with_a_finding_closes_the_open_blind_incident_but_not_the_finding_one() {
        let open = [blind_ref(), finding_ref()];
        let open: Vec<&str> = open.iter().map(String::as_str).collect();
        let acts = decide(&snap(violating(), &open), &config());
        assert_eq!(names(&acts), [FILE_INCIDENT, CLOSE_INCIDENT]);
        let c: Closing = serde_json::from_str(&acts[1].input).unwrap();
        assert_eq!(c.reference, blind_ref());
        assert_eq!(c.evidence, "moot: sop lint read the production shelf again");
    }

    #[test_id(thl46ov)]
    #[test]
    fn a_finding_with_no_blind_incident_open_closes_nothing() {
        let open = [finding_ref()];
        let open: Vec<&str> = open.iter().map(String::as_str).collect();
        let acts = decide(&snap(violating(), &open), &config());
        assert_eq!(names(&acts), [FILE_INCIDENT]);
    }

    #[test_id(tubmbs1)]
    #[test]
    fn a_clean_shelf_closes_each_open_incident_once_under_its_own_key() {
        let open = [blind_ref(), finding_ref()];
        let open: Vec<&str> = open.iter().map(String::as_str).collect();
        let acts = decide(&snap(shelf(&[]), &open), &config());
        assert_eq!(names(&acts), [CLOSE_INCIDENT, CLOSE_INCIDENT]);
        assert_eq!(acts[0].key, format!("watch.sop_lint:close:{}", blind_ref()));
        assert_eq!(
            acts[1].key,
            format!("watch.sop_lint:close:{}", finding_ref())
        );
        let c: Closing = serde_json::from_str(&acts[1].input).unwrap();
        assert_eq!(c.reference, finding_ref());
        assert_eq!(
            c.evidence,
            "moot: sop lint read the production shelf and found no violation"
        );
    }

    #[test_id(tuqh0zn)]
    #[test]
    fn a_clean_shelf_with_no_open_incident_is_silent() {
        assert!(decide(&snap(shelf(&[]), &[]), &config()).is_empty());
    }

    #[test_id(tfpdtvz)]
    #[test]
    fn a_clean_shelf_ignores_an_open_reference_that_is_not_one_of_its_incidents() {
        assert!(decide(&snap(shelf(&[]), &["some-other-incident"]), &config()).is_empty());
    }

    #[test_id(tus0ijf)]
    #[test]
    fn a_halted_world_files_and_closes_nothing_whatever_the_shelf_says() {
        let open = [blind_ref()];
        let open: Vec<&str> = open.iter().map(String::as_str).collect();
        for shelf in [None, violating(), shelf(&[])] {
            let mut s = snap(shelf, &open);
            s.halted = true;
            assert!(decide(&s, &config()).is_empty());
        }
    }

    #[test_id(t9y87rh)]
    #[test]
    fn a_sop_is_a_finding_exactly_when_it_has_more_words_than_the_snapshots_cap() {
        let text = "SYMPTOM: a\nCHECK: b\nFIX: c";
        let at = |cap| {
            let mut s = snap(shelf(&[("sop-ok", text)]), &[]);
            s.word_cap = cap;
            lint(&s)
        };
        assert_eq!(at(6).0, 0);
        let (code, out) = at(5);
        assert_eq!(code, 1);
        assert!(out.contains("FAIL  sop-ok: 6 words, cap is 5"), "{out}");
    }

    #[test_id(ta3l4gx)]
    #[test]
    fn filing_and_closing_refuse_unreadable_input_before_touching_any_store() {
        let spec = EffectSpec::keyed(FILE_INCIDENT, "k", "{", 1);
        let err = file_incident(&(), "k", &spec).unwrap_err();
        assert!(
            err.starts_with("watch.sop_lint.file_incident: bad input"),
            "{err}"
        );
        let spec = EffectSpec::keyed(CLOSE_INCIDENT, "k", "{", 1);
        let err = close_incident(&(), "k", &spec).unwrap_err();
        assert!(
            err.starts_with("watch.sop_lint.close_incident: bad input"),
            "{err}"
        );
    }

    fn rig(snapshot: Snapshot) -> TaskRig {
        let raw = serde_json::to_string(&snapshot).unwrap();
        let mut rig = TaskRig::new(9, WatchSopLint::new(config()).registration())
            .unwrap()
            .double(OBSERVE, move |_| Ok(raw.clone()))
            .double(FILE_INCIDENT, |_| Ok("filed".into()))
            .double(CLOSE_INCIDENT, |_| Ok("closed".into()));
        rig.tick(STREAM, EventKind::new(TICK, "")).unwrap();
        rig
    }

    fn asked(rig: &TaskRig, name: &str) -> usize {
        rig.requested().iter().filter(|r| r.name == name).count()
    }

    #[test_id(t8cjwqg)]
    #[test]
    fn a_tick_probes_once_and_rearms_a_cadence_later() {
        let mut rig = rig(snap(shelf(&[]), &[]));
        assert_eq!(asked(&rig, OBSERVE), 1);
        rig.advance(CADENCE_MS - 1).unwrap();
        assert_eq!(asked(&rig, OBSERVE), 1);
        rig.advance(1).unwrap();
        assert_eq!(asked(&rig, OBSERVE), 2);
    }

    #[test_id(tzvcumh)]
    #[test]
    fn an_answer_with_a_finding_asks_the_filing_and_journals_no_state() {
        let rig = rig(snap(violating(), &[]));
        assert_eq!(asked(&rig, FILE_INCIDENT), 1);
        assert!(rig.journaled().iter().all(|e| e.kind.tag != STATE));
    }

    #[test_id(tgni089)]
    #[test]
    fn a_standing_finding_is_asked_again_each_tick_for_the_filer_to_deduplicate() {
        let mut rig = rig(snap(violating(), &[]));
        rig.advance(CADENCE_MS).unwrap();
        assert_eq!(asked(&rig, FILE_INCIDENT), 2);
    }

    #[test_id(tl07m13)]
    #[test]
    fn a_clean_answer_with_an_open_incident_asks_its_close() {
        let open = [blind_ref()];
        let open: Vec<&str> = open.iter().map(String::as_str).collect();
        let rig = rig(snap(shelf(&[]), &open));
        assert_eq!(asked(&rig, CLOSE_INCIDENT), 1);
        assert_eq!(asked(&rig, FILE_INCIDENT), 0);
    }

    #[test_id(telm6z8)]
    #[test]
    fn a_clean_idle_answer_asks_nothing_and_journals_nothing() {
        let mut rig = rig(snap(shelf(&[]), &[]));
        rig.advance(CADENCE_MS * 2).unwrap();
        assert_eq!(asked(&rig, FILE_INCIDENT) + asked(&rig, CLOSE_INCIDENT), 0);
        assert!(rig.journaled().iter().all(|e| e.kind.tag != STATE));
    }

    #[test_id(tnnzgv3)]
    #[test]
    fn a_failed_or_timed_out_observe_files_nothing_and_the_next_tick_asks_again() {
        let mut rig = TaskRig::new(9, WatchSopLint::new(config()).registration())
            .unwrap()
            .double(OBSERVE, |_| Err("socket gone".into()));
        rig.tick(STREAM, EventKind::new(TICK, "")).unwrap();
        rig.advance(CADENCE_MS).unwrap();
        assert_eq!(asked(&rig, OBSERVE), 2);
        assert_eq!(asked(&rig, FILE_INCIDENT), 0);
        let mut rig = TaskRig::new(9, WatchSopLint::new(config()).registration())
            .unwrap()
            .timing_out();
        rig.tick(STREAM, EventKind::new(TICK, "")).unwrap();
        assert_eq!(asked(&rig, FILE_INCIDENT), 0);
    }

    #[test_id(tt730ry)]
    #[test]
    fn an_unresolved_config_files_nothing_even_for_a_blind_shelf() {
        let raw = serde_json::to_string(&snap(None, &[])).unwrap();
        let task = WatchSopLint {
            config: Err("SPIRA_DB unset".into()),
        };
        let mut rig = TaskRig::new(9, task.registration())
            .unwrap()
            .double(OBSERVE, move |_| Ok(raw.clone()))
            .double(FILE_INCIDENT, |_| Ok("filed".into()));
        rig.tick(STREAM, EventKind::new(TICK, "")).unwrap();
        assert_eq!(asked(&rig, FILE_INCIDENT), 0);
    }
}
