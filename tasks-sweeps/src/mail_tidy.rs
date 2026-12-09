//! # mail.tidy — contract
//!
//! Family C of the scheduler consolidation, ported. The sections below are the contract page `wiki/projects/spira/designs/tasks/mail-tidy.md`.
//!
//! ## Tick
//!
//! - Cadence **15 min** (unit: `OnBootSec=3min`, `OnUnitActiveSec=15min`, `AccuracySec=2min`;
//!   `Persistent=true` is inert on a monotonic timer). First tick 3 min after boot.
//! - No other wake. Mailbox is a parameter: one task instance per mailbox; production has one,
//!   `operator`.
//! - Single-flight.
//!
//! ## Observe
//!
//! `mail.tidy.observe` (input: mailbox) returns:
//!
//! ```text
//! Snapshot { store_ok: bool, open_asks: BTreeSet<String>,
//!            messages: Vec<Msg{ path, mtime, subject, bead, unread, urgent, bead_closed: Option<bool> }>,
//!            now }
//! ```
//!
//! - `open_asks`: live ask-labelled bead ids — today `bdq list <ask-live-status> --label
//!   $SPIRA_ASK_LABEL --limit 0 --brief --json` (`mail/src/bead.rs:429-446`). In-process: the
//!   `content list` verb over `LcClient` (S7a), same filter from `spira_config::nonwork`.
//! - `store_ok`: the positive control, run only when `open_asks` is empty —
//!   `bdq list --limit 1` (`bead.rs:483-490`, `tidy.rs:43-47`). In-process: `content list
//!   --limit 1`.
//! - `messages`: `<SPIRA_MAIL>/<mailbox>/{new,cur}` newest first (`tidy.rs:57-65`); bead id from
//!   `X-Spira-Bead`, never an id scraped from the body (sp-uzxf1o).
//! - `bead_closed`: per message that is fresh and names a bead — `bdq show <id> --json`
//!   (`bead.rs:473-478`). In-process: `content show`. Unknown/unreadable = not closed.
//! - Refusals carried as a snapshot error, not an empty set: store not configured
//!   (`tidy.rs:38-40`), ask query failed (`bead.rs:443`), positive control failed
//!   (`tidy.rs:44-46`), mailbox missing `cur`/`new` (`tidy.rs:50-52`), ask label unresolved
//!   (`main.rs:344-346`).
//!
//! ## Decide
//!
//! `decide(&Snapshot, fresh_s) -> Vec<Archive{path}>` — the keep rule (`tidy.rs:73-93`):
//! keep iff first copy of its subject AND (bead is an open ask OR ((unread AND age <
//! fresh_s) OR (urgent AND age < 7 d)) AND bead not known closed). `URGENT_MAX_S` = 604 800,
//! fixed (`tidy.rs:19`). A snapshot error decides **nothing** (fail closed,
//! law-a-control-that-cannot-check-must-refuse). No carried state. Fixtures: the tests in
//! `tidy.rs:110-292` and `spira/test-mail-tidy.sh`, `spira/test-mail-tidy-units.sh`.
//!
//! ## Act
//!
//! | Effect | Class | Deadline | Idempotency key | Refuses |
//! |---|---|---|---|---|
//! | `mail.tidy.archive` | host | 5 s | `<mailbox>/<maildir filename>` | source already gone (rename of a moved file is a no-op); target outside `<SPIRA_MAIL>/archive/cur` |
//!
//! One effect per message, or one batched effect carrying the list (preferred: a pass archives
//! up to the whole inbox; one journaled effect, not N). It ensures `archive/` exists first
//! (`tidy.rs:54-55`) and renames into `archive/cur` (`tidy.rs:99-103`). Today a rename failure is
//! swallowed (`let _ =`, `tidy.rs:101`); the effect reports it.
//!
//! ## Silence
//!
//! An idle tick (every message kept) emits the probe only. Today the unit prints
//! `tidy: archived 0, kept N` every 15 min (`main.rs:354`); dropped.
//!
//! ## Replaces
//!
//! - `spira-mail-tidy-prod.{service,timer}` (`TimeoutStartSec=120`, `Environment=SPIRA_DB=…`).
//!   No watchd row.
//! - Children: `timeout 5 bdq` list/show (`bead.rs:62-80`). No `spira-lc` fork in this path —
//!   the catalogue's "spira-lc" is not in the code (bdq may itself reach lc-serve; unverified).
//! - Pinned keys (`mail/src/env.rs:58-83`): `SPIRA_MAIL`, `SPIRA_MAIL_TIDY_FRESH`,
//!   `SPIRA_ID_PREFIX`, `SPIRA_ASK_LABEL`, `SPIRA_DB`; env `SPIRA_BDQ_CONN_RETRIES`.
//!
//! ## Reverse
//!
//! Release rollback restores the unit. `Observe` mode shadows `mail.tidy.archive`, so the
//! shadowed specs are exactly the files the old `--dry-run` would have listed. An archived
//! message can be moved back by hand from `archive/cur`; nothing is deleted.
//!

use std::collections::BTreeSet;

use runtime::event::EventKindTag;
use serde::{Deserialize, Serialize};

use task_kernel::kit::{Act, Cadence, Cfg, Decision, Input, Spec};

pub const NAME: &str = "mail.tidy";
pub const STREAM: &str = "task.mail.tidy";
pub const TICK: EventKindTag = "mail.tidy.tick";
pub const STATE: EventKindTag = "mail.tidy.state";

pub const OBSERVE: &str = "mail.tidy.observe";
pub const ARCHIVE: &str = "mail.tidy.archive";
pub const EFFECTS: &[&str] = &[OBSERVE, ARCHIVE];

/// `URGENT_MAX_S`, fixed.
pub const URGENT_MAX_S: u64 = 604_800;

pub const CADENCE_KEY: &str = "SPIRA_RUNTIME_MAIL_TIDY_SECS";
/// The mailbox this instance tidies (`operator` in production); the observe probe's input.
pub const MAILBOX_KEY: &str = "SPIRA_RUNTIME_MAIL_TIDY_MAILBOX";
pub const FRESH_KEY: &str = "SPIRA_MAIL_TIDY_FRESH";
pub const KEYS: &[&str] = &[
    CADENCE_KEY,
    MAILBOX_KEY,
    "SPIRA_MAIL",
    FRESH_KEY,
    "SPIRA_ID_PREFIX",
    "SPIRA_ASK_LABEL",
    "SPIRA_DB",
    "SPIRA_BDQ_CONN_RETRIES",
];

pub const SPEC: Spec = Spec {
    name: NAME,
    stream: STREAM,
    tick: TICK,
    state: STATE,
    probe: OBSERVE,
    probe_deadline_ms: 10_000,
    cadence_key: CADENCE_KEY,
    calendar: false,
    effects: EFFECTS,
    keys: KEYS,
    probe_input_key: Some(MAILBOX_KEY),
    jitter_key: None,
};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Msg {
    pub path: String,
    pub mtime: u64,
    pub subject: String,
    pub bead: Option<String>,
    pub unread: bool,
    pub urgent: bool,
    pub digest: bool,
    pub condition: Option<String>,
    pub bead_closed: Option<bool>,
    /// For a read alarm: whether its sender still raises the condition. Unknown reads as raised.
    pub condition_raised: Option<bool>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Snapshot {
    pub store_ok: bool,
    pub open_asks: BTreeSet<String>,
    /// Newest first.
    pub messages: Vec<Msg>,
    pub now: u64,
    /// A refusal carried as an error, never an empty set: it decides nothing.
    pub error: Option<String>,
}

/// The per-pass machine (T3).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    #[default]
    Observe,
    Refused,
    Decided,
    Archived,
}

/// `state × event → state`. A refused snapshot cannot reach `archived`; the refusal names
/// `refused`.
pub const TRANSITIONS: &[(Phase, &str, Phase)] = &[
    (Phase::Observe, "observed:error", Phase::Refused),
    (Phase::Observe, "observed", Phase::Decided),
    (Phase::Decided, "archive:ok", Phase::Archived),
    (Phase::Refused, "tick", Phase::Observe),
    (Phase::Archived, "tick", Phase::Observe),
    (Phase::Decided, "tick", Phase::Observe),
];

/// No carried state beyond the pass phase.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub phase: Phase,
}

pub struct MailTidy {
    pub cadence: Cadence,
    pub cfg: Cfg,
}

/// What [`ARCHIVE`] carries: the mail root and every message the pass archives, in one batch.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Archive {
    pub mail: String,
    pub paths: Vec<String>,
}

fn phase_name(p: Phase) -> &'static str {
    match p {
        Phase::Observe => "observe",
        Phase::Refused => "refused",
        Phase::Decided => "decided",
        Phase::Archived => "archived",
    }
}

/// The keep rule (`mail::tidy::keeps`); everything else is archived, in one batched effect. A
/// snapshot error, or no open ask with a failing positive control, decides nothing.
pub fn decide(cfg: &Cfg, carry: &Carry, input: &Input<Snapshot>, now_ms: u64) -> Decision<Carry> {
    match input {
        Input::Fire => Ok((
            Carry {
                phase: Phase::Observe,
            },
            vec![],
        )),
        Input::Observed(s) => {
            if s.error.is_some() || (s.open_asks.is_empty() && !s.store_ok) {
                return Ok((
                    Carry {
                        phase: Phase::Refused,
                    },
                    vec![],
                ));
            }
            let fresh_s: u64 = cfg
                .get(FRESH_KEY)
                .and_then(|v| v.trim().parse().ok())
                .ok_or_else(|| format!("{FRESH_KEY} must be a number of seconds"))?;
            let seen: Vec<mail::tidy::Seen> = s
                .messages
                .iter()
                .map(|m| mail::tidy::Seen {
                    path: m.path.clone().into(),
                    mtime: m.mtime,
                    subject: m.subject.clone(),
                    bead: m.bead.clone().unwrap_or_default(),
                    unread: m.unread,
                    urgent: m.urgent,
                    digest: m.digest,
                    condition: m.condition.clone().unwrap_or_default(),
                })
                .collect();
            let closed: BTreeSet<&str> = s
                .messages
                .iter()
                .filter(|m| m.bead_closed == Some(true))
                .filter_map(|m| m.bead.as_deref())
                .collect();
            let ended: BTreeSet<&str> = s
                .messages
                .iter()
                .filter(|m| m.condition_raised == Some(false))
                .filter_map(|m| m.condition.as_deref())
                .collect();
            let keeps = mail::tidy::keeps(
                &seen,
                &|id| s.open_asks.contains(id),
                s.now,
                fresh_s,
                &mut |id| closed.contains(id),
                &mut |c| !ended.contains(c),
            );
            let paths: Vec<String> = s
                .messages
                .iter()
                .zip(keeps)
                .filter(|(_, k)| !k)
                .map(|(m, _)| m.path.clone())
                .collect();
            if paths.is_empty() {
                // Everything kept: the pass changes nothing, so the carry does not move either.
                return Ok((carry.clone(), vec![]));
            }
            let body = Archive {
                mail: cfg.get("SPIRA_MAIL").cloned().unwrap_or_default(),
                paths,
            };
            Ok((
                Carry {
                    phase: Phase::Decided,
                },
                vec![Act {
                    name: ARCHIVE.into(),
                    key: format!(
                        "{}/{:016x}",
                        body.mail,
                        runtime::event::fnv1a(&body.paths.join("\n"))
                    ),
                    input: serde_json::to_string(&body).map_err(|e| e.to_string())?,
                    deadline_ms: 5_000,
                    probe: false,
                }],
            ))
        }
        Input::Outcome { effect, ok, .. } if effect == ARCHIVE && carry.phase == Phase::Decided => {
            Ok((
                Carry {
                    phase: if *ok { Phase::Archived } else { Phase::Decided },
                },
                vec![],
            ))
        }
        Input::Outcome { effect, .. } => Err(format!(
            "{NAME}: in state {} no outcome of {effect} is expected",
            phase_name(carry.phase)
        )),
        Input::Lost(lost) => lost.as_failure(decide, cfg, carry, now_ms),
        Input::Ran(r) => Err(format!(
            "{NAME}: in state {} no unit is expected, got {:?}",
            phase_name(carry.phase),
            r.handle
        )),
    }
}

fn cfg(key: &str) -> Result<String, String> {
    spira_config::process::cfg(key)
}

/// The runner of [`OBSERVE`]: the open asks over the store's `content` door (with the positive
/// control), the mailbox `mailbox` newest first, and for each fresh message naming a bead
/// whether the store reports it closed. A refusal is the snapshot's error.
pub fn observe(lc: &spira_store::lc_call::LcClient, mailbox: &str, now: u64) -> Snapshot {
    let read = || -> Result<Snapshot, String> {
        let run_dir = cfg("SPIRA_RUN")?;
        let (root, label, db, fresh) = (
            cfg("SPIRA_MAIL")?,
            cfg("SPIRA_ASK_LABEL")?,
            cfg("SPIRA_DB")?,
            cfg(FRESH_KEY)?,
        );
        let fresh_s: u64 = fresh
            .trim()
            .parse()
            .map_err(|_| format!("{FRESH_KEY} must be a number of seconds, got {fresh:?}"))?;
        if label.trim().is_empty() {
            return Err("SPIRA_ASK_LABEL is unresolved — refusing to move any mail".into());
        }
        let bd = mail::content::ContentBd { lc };
        let open_asks = mail::tidy::open_asks(&bd, !db.trim().is_empty(), &label)?;
        let seen = mail::tidy::scan(std::path::Path::new(&root), mailbox)?;
        let messages = seen
            .into_iter()
            .map(|m| {
                let bead_closed =
                    (!m.bead.is_empty() && m.fresh(now, fresh_s) && !open_asks.contains(&m.bead))
                        .then(|| mail::bead::bead_is_closed(&bd, &m.bead));
                let condition_raised = (!m.unread && !m.condition.is_empty()).then(|| {
                    mail::tidy::condition_raised(&m.condition, std::path::Path::new(&run_dir))
                });
                Msg {
                    path: m.path.display().to_string(),
                    mtime: m.mtime,
                    subject: m.subject,
                    bead: Some(m.bead).filter(|b| !b.is_empty()),
                    unread: m.unread,
                    urgent: m.urgent,
                    digest: m.digest,
                    condition: Some(m.condition).filter(|c| !c.is_empty()),
                    bead_closed,
                    condition_raised,
                }
            })
            .collect();
        Ok(Snapshot {
            store_ok: true,
            open_asks: open_asks.into_iter().collect(),
            messages,
            now,
            error: None,
        })
    };
    read().unwrap_or_else(|e| Snapshot {
        error: Some(e),
        now,
        ..Snapshot::default()
    })
}

/// The mailbox's directories and the mail root, so a message arriving, moving or leaving wakes the pass.
pub fn files(s: &impl task_kernel::Settings) -> Vec<std::path::PathBuf> {
    let root = std::path::PathBuf::from(
        s.task_config()
            .get("SPIRA_MAIL")
            .cloned()
            .unwrap_or_default(),
    );
    let boxdir = root.join(
        s.task_config()
            .get(MAILBOX_KEY)
            .cloned()
            .unwrap_or_default(),
    );
    vec![root, boxdir.join("new"), boxdir.join("cur")]
}

/// When the first message the snapshot keeps for its age stops being kept for it: the earliest
/// `mtime + fresh window` of an unread message, or `mtime + URGENT_MAX_S` of an urgent one.
pub fn due(cfg: &Cfg, snap: &Snapshot, now_ms: u64) -> Option<u64> {
    let fresh_s: u64 = cfg.get(FRESH_KEY)?.trim().parse().ok()?;
    snap.messages
        .iter()
        .flat_map(|m| {
            [
                m.unread.then_some(m.mtime + fresh_s),
                m.urgent.then_some(m.mtime + URGENT_MAX_S),
            ]
        })
        .flatten()
        .filter(|at| *at > snap.now)
        .min()
        .map(|at| now_ms + (at - snap.now) * 1000)
}

/// The wall clock in seconds, the age every message is measured against.
pub fn wall_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// The runner of [`ARCHIVE`]: every path in the batch into `<mail>/archive/cur`.
pub fn archive(input: &str) -> Result<String, String> {
    let a: Archive = serde_json::from_str(input).map_err(|e| e.to_string())?;
    let paths: Vec<std::path::PathBuf> = a.paths.iter().map(Into::into).collect();
    mail::tidy::archive(std::path::Path::new(&a.mail), &paths).map(|n| format!("archived {n}"))
}

const ROW_PARTS: &[runtime::rows::Part] = &[runtime::rows::Part::Field("phase")];

task_kernel::hosted!(
    MailTidy,
    catch_up = task_kernel::kit::no_catch_up,
    extra = {
        fn due_after(cfg: &Cfg, _carry: &Carry, snapshot: &Snapshot, now_ms: u64) -> Option<u64> {
            due(cfg, snapshot, now_ms)
        }
    }
);

// ---- the task's row ----

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

impl<S: task_kernel::Settings + 'static, E: crate::Host> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: task_kernel::Reads::Only(&["planning/"]),
        plane: runtime::Plane::Work,
        signal: &[],
        boot: MailTidy::boot,
        cadence_ms: task_kernel::kit::cadence_ms::<MailTidy, S>,
        files,
        units: |_| vec![],
        forge: &[],
        topics: &[],
        period: None,
        effects: EFFECTS,
        runners: &[
            (OBSERVE, |e, _, s| {
                serde_json::to_string(&observe(&crate::lc(e), &s.input, wall_secs()))
                    .map_err(|e| e.to_string())
            }),
            (ARCHIVE, |_, _, s| archive(&s.input)),
        ],
        keys: &[KEYS],
        wake: task_kernel::wake::keep,
        build: task_kernel::kit::build::<MailTidy, S>,
    };
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = &[
    ("mail.tidy.archive", runtime::pools::EffectClass::Host),
    ("mail.tidy.observe", runtime::pools::EffectClass::Store),
];

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 100_000_000;

    fn cfg() -> Cfg {
        [
            (CADENCE_KEY, "900"),
            (MAILBOX_KEY, "operator"),
            ("SPIRA_MAIL", "mail-root"),
            (FRESH_KEY, "3600"),
            ("SPIRA_ID_PREFIX", "sp"),
            ("SPIRA_ASK_LABEL", "ask"),
            ("SPIRA_DB", "db"),
            ("SPIRA_BDQ_CONN_RETRIES", "1"),
        ]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
    }

    fn msg(path: &str, subject: &str, age: u64, unread: bool) -> Msg {
        Msg {
            path: path.into(),
            subject: subject.into(),
            mtime: NOW - age,
            unread,
            ..Msg::default()
        }
    }

    fn snap(messages: Vec<Msg>) -> Snapshot {
        Snapshot {
            store_ok: true,
            messages,
            now: NOW,
            ..Snapshot::default()
        }
    }

    fn archived(s: Snapshot) -> Vec<String> {
        let (c, acts) = decide(&cfg(), &Carry::default(), &Input::Observed(s), 0).unwrap();
        if acts.is_empty() {
            return vec![];
        }
        assert_eq!(c.phase, Phase::Decided);
        assert_eq!(
            (acts[0].name.as_str(), acts[0].deadline_ms),
            (ARCHIVE, 5_000)
        );
        let a: Archive = serde_json::from_str(&acts[0].input).unwrap();
        assert_eq!(a.mail, "mail-root");
        a.paths
    }

    #[test_id(taznlil)]
    #[test]
    fn a_tick_returns_the_pass_to_observe_and_asks_for_nothing() {
        let c = Carry {
            phase: Phase::Archived,
        };
        let (c, acts) = decide(&cfg(), &c, &Input::Fire, 0).unwrap();
        assert_eq!((c.phase, acts.len()), (Phase::Observe, 0));
    }

    #[test_id(t3yko7p)]
    #[test]
    fn a_stale_read_message_is_archived_and_a_fresh_unread_one_is_kept() {
        let paths = archived(snap(vec![
            msg("fresh", "a", 10, true),
            msg("old-unread", "b", 7_200, true),
            msg("read", "c", 10, false),
        ]));
        assert_eq!(paths, ["old-unread", "read"]);
    }

    #[test_id(t8qzo8x)]
    #[test]
    fn an_urgent_message_outlives_the_fresh_window_but_not_a_week() {
        let mut week = msg("week", "w", URGENT_MAX_S, true);
        week.urgent = true;
        let mut day = msg("day", "d", 86_400, true);
        day.urgent = true;
        assert_eq!(archived(snap(vec![day, week])), ["week"]);
    }

    #[test_id(ttzomu4)]
    #[test]
    fn a_second_copy_of_a_subject_is_archived_even_when_fresh() {
        let paths = archived(snap(vec![
            msg("new", "same", 1, true),
            msg("dup", "same", 2, true),
        ]));
        assert_eq!(paths, ["dup"]);
    }

    #[test_id(tktjn2c)]
    #[test]
    fn a_message_naming_an_open_ask_is_kept_whatever_its_age() {
        let mut m = msg("ask", "s", 99_999, false);
        m.bead = Some("sp-1".into());
        let mut s = snap(vec![m]);
        s.open_asks.insert("sp-1".into());
        assert!(archived(s).is_empty());
    }

    #[test_id(txjevr9)]
    #[test]
    fn a_fresh_message_whose_bead_is_closed_is_archived() {
        let mut m = msg("closed", "s", 1, true);
        m.bead = Some("sp-1".into());
        m.bead_closed = Some(true);
        let mut unknown = msg("unknown", "t", 1, true);
        unknown.bead = Some("sp-2".into());
        assert_eq!(archived(snap(vec![m, unknown])), ["closed"]);
    }

    #[test_id(tv42k2g)]
    #[test]
    fn a_read_digest_and_a_read_alarm_whose_condition_ended_go_but_a_raised_or_unknown_one_stays() {
        let mut digest = msg("digest", "d", 1, false);
        digest.digest = true;
        let alarm = |path: &str, subject: &str, raised| {
            let mut m = msg(path, subject, 1, false);
            m.condition = Some(format!("owner:{path}"));
            m.condition_raised = raised;
            m
        };
        let paths = archived(snap(vec![
            digest,
            alarm("ended", "e", Some(false)),
            alarm("raised", "r", Some(true)),
            alarm("unknown", "u", None),
        ]));
        assert_eq!(paths, ["digest", "ended"]);
    }

    #[test_id(tolfl09)]
    #[test]
    fn a_pass_that_keeps_everything_leaves_the_carry_alone_and_asks_for_nothing() {
        let c = Carry {
            phase: Phase::Archived,
        };
        let s = snap(vec![msg("fresh", "a", 1, true)]);
        let (next, acts) = decide(&cfg(), &c, &Input::Observed(s), 0).unwrap();
        assert_eq!((next, acts.len()), (c, 0));
    }

    #[test_id(tq9qgfy)]
    #[test]
    fn a_snapshot_error_or_an_unchecked_store_decides_nothing() {
        let mut errored = snap(vec![msg("old", "a", 9_000_000, false)]);
        errored.error = Some("store down".into());
        let mut unchecked = snap(vec![msg("old", "a", 9_000_000, false)]);
        unchecked.store_ok = false;
        for s in [errored, unchecked] {
            let (c, acts) = decide(&cfg(), &Carry::default(), &Input::Observed(s), 0).unwrap();
            assert_eq!((c.phase, acts.len()), (Phase::Refused, 0));
        }
    }

    #[test_id(tbi170b)]
    #[test]
    fn an_unreadable_fresh_window_refuses_the_observe() {
        let mut c = cfg();
        c.insert(FRESH_KEY.into(), "soon".into());
        let e = decide(&c, &Carry::default(), &Input::Observed(snap(vec![])), 0).unwrap_err();
        assert!(e.contains("number of seconds"), "{e}");
    }

    #[test_id(tbf8sdf)]
    #[test]
    fn the_same_batch_has_the_same_idempotency_key_and_another_batch_does_not() {
        let key = |s| {
            decide(&cfg(), &Carry::default(), &Input::Observed(s), 0)
                .unwrap()
                .1[0]
                .key
                .clone()
        };
        let a = key(snap(vec![msg("p1", "a", 9_000, false)]));
        assert_eq!(a, key(snap(vec![msg("p1", "a", 9_000, false)])));
        assert_ne!(a, key(snap(vec![msg("p2", "a", 9_000, false)])));
        assert!(a.starts_with("mail-root/"));
    }

    fn outcome(phase: Phase, effect: &str, ok: bool) -> Decision<Carry> {
        let input = Input::Outcome {
            effect: effect.into(),
            ok,
            body: String::new(),
        };
        decide(&cfg(), &Carry { phase }, &input, 0)
    }

    #[test_id(tedejxt)]
    #[test]
    fn an_archive_that_succeeded_ends_the_pass_and_one_that_failed_leaves_it_decided() {
        assert_eq!(
            outcome(Phase::Decided, ARCHIVE, true).unwrap().0.phase,
            Phase::Archived
        );
        assert_eq!(
            outcome(Phase::Decided, ARCHIVE, false).unwrap().0.phase,
            Phase::Decided
        );
    }

    #[test_id(thgxryq)]
    #[test]
    fn an_archive_outcome_outside_a_decided_pass_is_refused_naming_the_state() {
        let e = outcome(Phase::Observe, ARCHIVE, true).unwrap_err();
        assert!(e.contains("observe"), "{e}");
    }

    #[test_id(t9wz5qi)]
    #[test]
    fn the_next_look_is_when_the_soonest_freshness_runs_out_in_virtual_time() {
        let mut urgent = msg("u", "u", 0, false);
        urgent.urgent = true;
        let s = snap(vec![
            msg("a", "a", 3_000, true),
            msg("b", "b", 1_000, true),
            urgent,
        ]);
        assert_eq!(due(&cfg(), &s, 5_000), Some(5_000 + 600_000));
        let s = snap(vec![msg("read", "r", 0, false)]);
        assert_eq!(due(&cfg(), &s, 5_000), None);
    }

    #[test_id(tbks44t)]
    #[test]
    fn a_message_already_past_its_window_is_not_a_next_look() {
        let s = snap(vec![msg("a", "a", 7_200, true)]);
        assert_eq!(due(&cfg(), &s, 5_000), None);
    }
}
