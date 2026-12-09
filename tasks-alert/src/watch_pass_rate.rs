//! # watch.pass_rate — contract
//!
//! watchd row `pass-rate` (`spira/watchers:161`), a shell watcher at a 900 s interval; pattern P1 (§3 of [[scheduler-consolidation-2026-11-03]]).
//!
//! Catalogue differs: the script mails the crossing to the `concierge` mailbox (`mail send concierge --kind event`) and prints the line to stdout. Its children are `lib.sh`, `mail`, `awk`, `date`.
//!
//! ## Tick
//!
//! - Cadence 900 s (`spira/watchers:161`). A gate-timing ledger append (`spira/gate-timing.sh`) is the natural extra wake (unverified: no such event). Single-flight.
//!
//! ## Observe
//!
//! `watch.pass_rate.observe` (host class) returns:
//!
//! ```text
//! Snapshot { readable: bool, passes: u64, landed: u64, pct: u64, state: Ok | Over }
//! ```
//!
//! - Source: the batch timing ledger `SPIRA_BATCH_LEDGER` (default `$SPIRA_RUN/batch-timing.tsv`, `spira/conf.d.index:353`), written by `gate-timing.sh` — the component that records each gate pass. Rows with column 2 ≥ now − `SPIRA_PASS_RATE_WINDOW`; a pass is a row, a landing is a row whose column 5 is `green`.
//! - `pct = passes*100/landed`; passes with zero landings → 999999 (over), never a divide-by-zero read as fine. Missing ledger → `0 0 0 ok`. An unreadable window (date failure) → `readable=false`.
//!
//! ## Decide
//!
//! - Carry `watch.pass_rate.state` = `Ok | Over` — today `run/watchd/pass-rate.state` (`:167`, written every tick).
//! - `readable=false` → "BLIND: the pass-rate watcher cannot read the ledger window" **every tick** (no latch — kept for parity, flagged as noisy).
//! - `Over` and prev ≠ `Over` → "OVER: <p> gate pass(es) for <g> landing(s) in <W>s (limit <M>%) — rounds are not landing on their first green pass".
//! - `Ok` and prev = `Over` → "CLEAR: <p> gate pass(es) for <g> landing(s), back under <M>%".
//! - Emit `state` only when it changes (today the file is rewritten every tick).
//! - Fixtures: none in the release (unverified); the script's `check --now EPOCH` was the fixture seam. New: empty ledger; passes with no landing; under; crossing; standing over; clear.
//!
//! ## Act
//!
//! | Effect | Class | Deadline | Idempotency key | Refuses |
//! |---|---|---|---|---|
//! | `watch.pass_rate.observe` | host | 10 s | (probe) | — |
//! | `watch.pass_rate.mail` | store (mail writes through the bead store) | 10 s | `pass_rate/<state event id>` | an empty subject |
//!
//! Mail: mailbox `concierge`, From `Pass Rate <pass-rate@spira>`, Subject `pass-rate: <line>`, kind `event`, body `## Event\n<line>`. The runtime's existing `concierge_note` (`spira-runtime/src/lib.rs:78`) fixes kind `note` and its own From, so it cannot carry this unchanged; `watch.pass_rate.mail` is its own runner on `mail::cmds::send`.
//!
//! Today the stdout copy lands in `run/watchd/pass-rate.log` (`:183`). Readers of that log: none by name in the release or `run/concierge-notes`; watchd's generic walkers only; no cursor exists. Dropped.
//!
//! The script's health verb → S13 `scheduler status`.
//!
//! ## Silence
//!
//! Readable, state unchanged → probe only, no `Emit`, no mail.
//!
//! ## Replaces
//!
//! - The `pass-rate` watcher row and its unit.
//! - Children: `bash lib.sh` (`:165`), `awk` (`:174`), `date` (`:173`), `mail send` (`:184`).
//! - Files retired: `run/watchd/pass-rate.{state,health,log,restarts}`.
//! - Config pinned: `SPIRA_BATCH_LEDGER`, `SPIRA_PASS_RATE_WINDOW`, `SPIRA_PASS_RATE_MAX_PCT` (`spira/conf.d/SPIRA_PASS_RATE_*`).
//!
//! ## Reverse
//!
//! Release rollback restores unit and row; `Observe` mode shadows the mail.

use runtime::event::*;
use serde::{Deserialize, Serialize};
use spira_config::process::{cfg, cfg_parse};

use crate::alert::Alert;
use task_kernel::pattern;
use task_kernel::time::iso8601;

pub const NAME: &str = "watch.pass_rate";
pub const STREAM: &str = "watch.pass_rate";
pub const TICK: EventKindTag = "watch.pass_rate.tick";
pub const STATE: EventKindTag = "watch.pass_rate.state";
pub const OBSERVE: &str = "watch.pass_rate.observe";
pub const MAIL: &str = "watch.pass_rate.mail";
pub const EFFECTS: &[&str] = &[OBSERVE, MAIL];
pub const KEYS: &[&str] = &[
    "SPIRA_BATCH_LEDGER",
    "SPIRA_PASS_RATE_WINDOW",
    "SPIRA_PASS_RATE_MAX_PCT",
];
/// `--interval 900`.
pub const CADENCE_MS: u64 = 900_000;
const OBSERVE_DEADLINE_MS: u64 = 10_000;
const MAIL_DEADLINE_MS: u64 = 10_000;
/// The mail the pass-rate watch sends.
pub const MAILBOX: &str = "concierge";
pub const FROM: &str = "Pass Rate <pass-rate@spira>";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub ledger: String,
    pub window_s: u64,
    pub max_pct: u64,
}

impl Config {
    pub fn pinned() -> Result<Config, String> {
        Ok(Config {
            ledger: cfg("SPIRA_BATCH_LEDGER")?,
            window_s: cfg_parse("SPIRA_PASS_RATE_WINDOW")?,
            max_pct: cfg_parse("SPIRA_PASS_RATE_MAX_PCT")?,
        })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Rate {
    #[default]
    Ok,
    Over,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub readable: bool,
    pub passes: u64,
    pub landed: u64,
    pub pct: u64,
    pub state: Rate,
    /// Epoch seconds of the oldest row in the window: the one whose leaving changes the count.
    #[serde(default)]
    pub oldest: Option<u64>,
}

/// Today's `run/watchd/pass-rate.state`.
pub type Carry = Rate;

/// OVER on the crossing, CLEAR on the way back, BLIND on every unreadable tick (no latch).
pub fn decide(
    carry: &Carry,
    snap: &Snapshot,
    now_ms: u64,
    cfg: &Config,
) -> (Carry, Vec<EffectSpec>) {
    let say = |line: String| {
        vec![
            Alert::of(MAILBOX, FROM, "pass-rate", "event", &line).effect(
                MAIL,
                format!("{NAME}:{now_ms}"),
                MAIL_DEADLINE_MS,
            ),
        ]
    };
    if !snap.readable {
        return (
            *carry,
            say("BLIND: the pass-rate watcher cannot read the ledger window".into()),
        );
    }
    let (p, g, m) = (snap.passes, snap.landed, cfg.max_pct);
    let acts = match (snap.state, carry) {
        (Rate::Over, Rate::Ok) => say(format!("OVER: {p} gate pass(es) for {g} landing(s) in {}s (limit {m}%) — rounds are not landing on their first green pass", cfg.window_s)),
        (Rate::Ok, Rate::Over) => say(format!("CLEAR: {p} gate pass(es) for {g} landing(s), back under {m}%")),
        _ => vec![],
    };
    (snap.state, acts)
}

/// `_pr_measure`'s awk over the ledger's rows: a pass is a row stamped (column 2, ISO, compared
/// as text) at or after `since`, a landing a pass whose column 5 is `green`.
pub fn measure(ledger: &str, since: &str, max_pct: u64) -> Snapshot {
    let (mut passes, mut landed, mut oldest) = (0u64, 0u64, None::<u64>);
    for row in ledger.lines() {
        let cols: Vec<&str> = row.split('\t').collect();
        if let Some(t) = cols.get(1).filter(|t| **t >= since) {
            passes += 1;
            let at = watchd::iso8601::parse_utc(t).and_then(|s| u64::try_from(s).ok());
            oldest = [oldest, at].into_iter().flatten().min();
            landed += u64::from(cols.get(4) == Some(&"green"));
        }
    }
    let pct = (passes * 100)
        .checked_div(landed)
        .unwrap_or(if passes == 0 { 0 } else { 999_999 });
    Snapshot {
        readable: true,
        passes,
        landed,
        pct,
        state: if passes > 0 && pct > max_pct {
            Rate::Over
        } else {
            Rate::Ok
        },
        oldest,
    }
}

/// The ledger the observe reads.
pub fn files<S: task_kernel::Settings>(_: &S) -> Vec<std::path::PathBuf> {
    Config::pinned()
        .map(|c| vec![c.ledger.into()])
        .unwrap_or_default()
}

/// The first moment the oldest row in the window is outside it, a second past `oldest + window`.
pub fn due(snap: &Snapshot, cfg: &Config) -> Option<u64> {
    snap.oldest.map(|t| (t + cfg.window_s + 1) * 1000)
}

/// The observe runner: the ledger's window ending now; a missing ledger reads as no passes.
pub fn observe() -> Result<String, String> {
    let cfg = Config::pinned()?;
    let now_s = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let snap = match std::fs::read(&cfg.ledger) {
        Err(_) => Snapshot {
            readable: true,
            state: Rate::Ok,
            ..Snapshot::default()
        },
        Ok(bytes) => match now_s.checked_sub(cfg.window_s) {
            Some(since) => measure(
                &String::from_utf8_lossy(&bytes),
                &iso8601(since),
                cfg.max_pct,
            ),
            None => Snapshot::default(),
        },
    };
    serde_json::to_string(&snap).map_err(|e| e.to_string())
}

pub struct WatchPassRate {
    pub config: Result<Config, String>,
}

impl WatchPassRate {
    pub fn new(config: Config) -> Self {
        WatchPassRate { config: Ok(config) }
    }

    pub fn pinned() -> Self {
        WatchPassRate {
            config: Config::pinned(),
        }
    }

    pub fn boot() -> (&'static str, &'static str, EventKind) {
        ("watch.pass_rate/boot", STREAM, EventKind::new(TICK, ""))
    }

    pub fn registration(self) -> Registration {
        let refused = self.config.as_ref().err().cloned();
        Registration::new(NAME, self)
            .with_refused(refused)
            .with_rows(RowCodec {
                stream: STREAM,
                also: &[],
                tag: STATE,
                split: runtime::rows::split_whole,
                join: runtime::rows::join_whole,
            })
    }
}

impl Handler for WatchPassRate {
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
        pattern::on_answer_due(
            ctx,
            view,
            ev,
            OBSERVE,
            STATE,
            &self.config,
            decide,
            |_, snap, now, cfg| due(snap, cfg).filter(|at| *at > now),
        )
    }
}

// ---- the task's row ----

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

impl<S: task_kernel::Settings + 'static, E: crate::Host> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: task_kernel::Reads::None,
        plane: runtime::Plane::Work,
        signal: &[MAIL],
        boot: WatchPassRate::boot,
        cadence_ms: |_| CADENCE_MS,
        files,
        units: |_| vec![],
        forge: &[],
        topics: &[],
        period: None,
        effects: EFFECTS,
        runners: &[
            (OBSERVE, |_, _, _| observe()),
            (MAIL, |e, _, s| crate::alert::send(e, &s.input)),
        ],
        keys: &[KEYS],
        wake: task_kernel::wake::keep,
        build: |_| WatchPassRate::pinned().registration(),
    };
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = &[
    ("watch.pass_rate.mail", runtime::pools::EffectClass::Store),
    ("watch.pass_rate.observe", runtime::pools::EffectClass::Host),
];

#[cfg(test)]
mod tests {
    use super::*;
    use runtime::taskrig::TaskRig;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    fn config() -> Config {
        Config {
            ledger: "nowhere/ledger.tsv".into(),
            window_s: 3600,
            max_pct: 150,
        }
    }

    fn snap(passes: u64, landed: u64, state: Rate) -> Snapshot {
        Snapshot {
            readable: true,
            passes,
            landed,
            pct: 0,
            state,
            oldest: None,
        }
    }

    fn row(at: u64, verdict: &str) -> String {
        format!("b\t{}\tx\ty\t{verdict}\n", iso8601(at))
    }

    fn said(acts: &[EffectSpec]) -> Vec<Alert> {
        acts.iter()
            .inspect(|a| assert_eq!(a.name, MAIL))
            .map(|a| serde_json::from_str(&a.input).unwrap())
            .collect()
    }

    fn rig(answers: Vec<Snapshot>) -> TaskRig {
        let at = Arc::new(AtomicUsize::new(0));
        let bodies: Vec<String> = answers
            .iter()
            .map(|s| serde_json::to_string(s).unwrap())
            .collect();
        TaskRig::new(1, WatchPassRate::new(config()).registration())
            .unwrap()
            .double(OBSERVE, move |_| {
                let i = at.fetch_add(1, Ordering::SeqCst).min(bodies.len() - 1);
                Ok(bodies[i].clone())
            })
            .double(MAIL, |_| Ok("sent".into()))
    }

    fn boot() -> EventKind {
        EventKind::new(TICK, "")
    }

    fn mails(rig: &TaskRig) -> Vec<Alert> {
        rig.requested()
            .iter()
            .filter(|r| r.name == MAIL)
            .map(|r| serde_json::from_str(&r.input).unwrap())
            .collect()
    }

    fn states(rig: &TaskRig) -> Vec<Rate> {
        rig.journaled()
            .iter()
            .filter(|e| e.kind.tag == STATE)
            .map(|e| serde_json::from_str(&e.kind.body).unwrap())
            .collect()
    }

    #[test_id(trmchsh)]
    #[test]
    fn an_empty_ledger_measures_no_passes_and_is_fine() {
        let s = measure("", &iso8601(0), 150);
        assert_eq!((s.passes, s.landed, s.pct), (0, 0, 0));
        assert_eq!((s.state, s.oldest, s.readable), (Rate::Ok, None, true));
    }

    #[test_id(trvwva8)]
    #[test]
    fn passes_with_no_landing_read_as_over_not_as_a_divide_by_zero() {
        let ledger = row(100, "red") + &row(200, "red");
        let s = measure(&ledger, &iso8601(0), 150);
        assert_eq!((s.passes, s.landed, s.pct), (2, 0, 999_999));
        assert_eq!(s.state, Rate::Over);
    }

    #[test_id(t9ctlih)]
    #[test]
    fn the_limit_is_exclusive_a_rate_equal_to_it_is_still_ok() {
        let ledger = row(100, "green") + &row(200, "green") + &row(300, "red");
        assert_eq!(measure(&ledger, &iso8601(0), 150).pct, 150);
        assert_eq!(measure(&ledger, &iso8601(0), 150).state, Rate::Ok);
        assert_eq!(measure(&ledger, &iso8601(0), 149).state, Rate::Over);
    }

    #[test_id(tfluwh9)]
    #[test]
    fn rows_before_the_window_start_are_not_counted() {
        let ledger = row(100, "green") + &row(5000, "green") + &row(6000, "red");
        let s = measure(&ledger, &iso8601(5000), 1000);
        assert_eq!((s.passes, s.landed), (2, 1));
    }

    #[test_id(tsxmp0c)]
    #[test]
    fn only_a_fifth_column_of_green_is_a_landing_and_a_short_row_is_no_pass() {
        let ledger = format!(
            "{}{}b\n{}",
            row(10, "green"),
            row(20, "Green"),
            row(30, "yellow")
        );
        let s = measure(&ledger, &iso8601(0), 1000);
        assert_eq!((s.passes, s.landed), (3, 1));
    }

    #[test_id(tqfhgl9)]
    #[test]
    fn the_oldest_row_in_the_window_is_the_one_reported() {
        let ledger = row(900, "green") + &row(400, "red") + &row(700, "green");
        assert_eq!(measure(&ledger, &iso8601(0), 1000).oldest, Some(400));
    }

    #[test_id(taun0gd)]
    #[test]
    fn an_ok_snapshot_on_an_ok_carry_is_silent() {
        assert_eq!(
            decide(&Rate::Ok, &snap(2, 2, Rate::Ok), 5, &config()),
            (Rate::Ok, vec![])
        );
    }

    #[test_id(tkdkgxv)]
    #[test]
    fn crossing_over_mails_the_concierge_an_event_with_the_counts_window_and_limit() {
        let (carry, acts) = decide(&Rate::Ok, &snap(7, 2, Rate::Over), 42, &config());
        assert_eq!(carry, Rate::Over);
        assert_eq!(acts.len(), 1);
        assert_eq!(acts[0].key, format!("{NAME}:42"));
        assert_eq!(acts[0].deadline_ms, MAIL_DEADLINE_MS);
        let [a] = &said(&acts)[..] else { panic!() };
        assert_eq!((a.mailbox.as_str(), a.from.as_str()), (MAILBOX, FROM));
        assert_eq!(a.kind, "event");
        assert!(
            a.subject.starts_with(
                "pass-rate: OVER: 7 gate pass(es) for 2 landing(s) in 3600s (limit 150%)"
            ),
            "{}",
            a.subject
        );
    }

    #[test_id(tc1uvqr)]
    #[test]
    fn a_standing_over_does_not_mail_again() {
        assert_eq!(
            decide(&Rate::Over, &snap(7, 2, Rate::Over), 5, &config()),
            (Rate::Over, vec![])
        );
    }

    #[test_id(tetfgmr)]
    #[test]
    fn falling_back_under_the_limit_mails_clear_with_the_limit() {
        let (carry, acts) = decide(&Rate::Over, &snap(3, 3, Rate::Ok), 9, &config());
        assert_eq!(carry, Rate::Ok);
        let [a] = &said(&acts)[..] else { panic!() };
        assert!(
            a.subject
                .starts_with("pass-rate: CLEAR: 3 gate pass(es) for 3 landing(s), back under 150%"),
            "{}",
            a.subject
        );
    }

    #[test_id(t7hx9d1)]
    #[test]
    fn an_unreadable_window_mails_blind_every_time_and_leaves_the_carry_alone() {
        let blind = Snapshot::default();
        for carry in [Rate::Ok, Rate::Over] {
            for now in [1, 2] {
                let (next, acts) = decide(&carry, &blind, now, &config());
                assert_eq!(next, carry);
                let [a] = &said(&acts)[..] else { panic!() };
                assert!(a.subject.contains("BLIND"), "{}", a.subject);
                assert_eq!(acts[0].key, format!("{NAME}:{now}"));
            }
        }
    }

    #[test_id(t66k98f)]
    #[test]
    fn the_next_wake_is_a_second_after_the_oldest_row_leaves_the_window() {
        let s = Snapshot {
            oldest: Some(400),
            ..snap(1, 1, Rate::Ok)
        };
        assert_eq!(due(&s, &config()), Some((400 + 3600 + 1) * 1000));
        assert_eq!(due(&snap(0, 0, Rate::Ok), &config()), None);
    }

    #[test_id(tufxgse)]
    #[test]
    fn a_tick_probes_the_ledger_and_arms_the_next_tick_a_cadence_later() {
        let mut rig = rig(vec![snap(1, 1, Rate::Ok)]);
        rig.tick(STREAM, boot()).unwrap();
        let probes = |r: &TaskRig| r.requested().iter().filter(|q| q.name == OBSERVE).count();
        assert_eq!(probes(&rig), 1);
        assert!(rig.requested().iter().all(|r| !r.journaled));
        rig.advance(CADENCE_MS).unwrap();
        assert_eq!(probes(&rig), 2);
    }

    #[test_id(ty9kvgl)]
    #[test]
    fn an_over_answer_records_over_and_mails_once_however_many_ticks_follow() {
        let mut rig = rig(vec![snap(9, 1, Rate::Over)]);
        rig.tick(STREAM, boot()).unwrap();
        rig.advance(3 * CADENCE_MS).unwrap();
        assert_eq!(states(&rig), vec![Rate::Over]);
        assert_eq!(mails(&rig).len(), 1);
    }

    #[test_id(te5c1pp)]
    #[test]
    fn going_over_then_under_records_both_states_and_mails_over_then_clear() {
        let mut rig = rig(vec![snap(9, 1, Rate::Over), snap(1, 1, Rate::Ok)]);
        rig.tick(STREAM, boot()).unwrap();
        rig.advance(CADENCE_MS).unwrap();
        assert_eq!(states(&rig), vec![Rate::Over, Rate::Ok]);
        let sent = mails(&rig);
        assert!(sent[0].subject.contains("OVER") && sent[1].subject.contains("CLEAR"));
    }

    #[test_id(twm7box)]
    #[test]
    fn an_unreadable_answer_mails_blind_each_tick_and_journals_no_state() {
        let mut rig = rig(vec![Snapshot::default()]);
        rig.tick(STREAM, boot()).unwrap();
        rig.advance(2 * CADENCE_MS).unwrap();
        assert_eq!(mails(&rig).len(), 3);
        assert!(states(&rig).is_empty());
    }

    #[test_id(tfqebe3)]
    #[test]
    fn a_steady_ok_answer_journals_nothing_and_mails_nothing() {
        let mut rig = rig(vec![snap(1, 1, Rate::Ok)]);
        rig.tick(STREAM, boot()).unwrap();
        rig.advance(CADENCE_MS).unwrap();
        assert!(states(&rig).is_empty() && mails(&rig).is_empty());
    }

    #[test_id(tktuzm6)]
    #[test]
    fn a_failed_or_timed_out_observe_decides_nothing() {
        let mut failed = TaskRig::new(1, WatchPassRate::new(config()).registration())
            .unwrap()
            .double(OBSERVE, |_| Err("no".into()));
        failed.tick(STREAM, boot()).unwrap();
        assert!(states(&failed).is_empty() && mails(&failed).is_empty());
        let mut late = TaskRig::new(1, WatchPassRate::new(config()).registration())
            .unwrap()
            .timing_out();
        late.tick(STREAM, boot()).unwrap();
        assert!(states(&late).is_empty() && mails(&late).is_empty());
    }

    #[test_id(ts67zhh)]
    #[test]
    fn a_config_that_did_not_resolve_acts_on_no_answer() {
        let reg = WatchPassRate {
            config: Err("SPIRA_BATCH_LEDGER unset".into()),
        }
        .registration();
        let mut rig = TaskRig::new(1, reg).unwrap().double(OBSERVE, |_| {
            Ok(serde_json::to_string(&Snapshot::default()).unwrap())
        });
        rig.tick(STREAM, boot()).unwrap();
        assert!(states(&rig).is_empty() && mails(&rig).is_empty());
    }
}
