//! The capacity pause (family K, wave4-decomposition.md's "API capacity pause" row) —
//! wave 4.26. lib.sh's `capacity_*` functions ported whole, dwarf the owning crate.
//!
//! ONE PROBE OWNER. Before this bead, `capacity_paused` (lib.sh) was reached identically
//! by dwarf and sentinel — each shelled into the same bash function, and each
//! could therefore run `capacity_probe_maybe`/delete the pause file on its own. Several
//! processes probing is several times the cost for the same answer
//! (wave4-decomposition.md (c)3: "if both callers' ports each probe, the cost doubles").
//! [`check_and_probe`] is now the only function that ever calls [`probe`] or clears a
//! stale pause file, and only dwarf's own call sites (`run.rs`, `escape.rs`)
//! pass it a real [`ProbeCfg`]. Every other reader — sentinel's call gate, cockpit-
//! collect's probe, `capacity.sh` — calls [`pause_state`] directly, which
//! decides expiry against `now`: a
//! plain read that never mutates the file and never spends a probe.
//!
//! FAIL CLOSED, NEVER OPEN. The bash original's `capacity_pause_until` printed "0" (the
//! window is open) for BOTH "no pause file exists" and "the pause file exists but could
//! not be read or parsed" — two different facts collapsed onto the one answer a caller
//! cannot tell apart. An operator mid-`chmod` on `$SPIRA_RUN`, or a half-written pause
//! file, would have read as "open" and called straight into an exhausted account
//! (wave4-decomposition.md (c)3's own worry, in so many words). [`PauseState::Unknown`]
//! keeps the two apart: every caller below treats it as paused, never as open.
//!
//! [`reset_at`] keeps the same discipline on the other side of the same contract: a
//! session that died to a capacity refusal with a missing or unparseable `resetsAt` is
//! still a refusal (`Some(0)`, not `None` — `None` means "not a refusal at all", which
//! would let the bead be charged an attempt it should never pay). [`pause_set_in`] then
//! treats that `0` the same way the bash version's `${at:-0}` guard did: not "no limit",
//! but "fall back to `SPIRA_CAPACITY_BACKOFF`" — paused regardless.

use spira_pub::report::Bus;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use saga::{Body, Entry, Why};

use crate::conf::Conf;
use crate::ledger;
use crate::ports::Exec;
use crate::util::iso_utc;

// =========================================================================================
// THE PAUSE FILE — the contract every reader shares.
// =========================================================================================

/// `capacity_pause_until` + `capacity_pause_why`'s honest answer, read together (one file,
/// one parse). See the module doc for why `Unknown` is its own case rather than folded
/// into `Open`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PauseState {
    /// No pause file at all — the common, steady state once the window reopens.
    Open,
    /// A pause recorded to run until `until` (epoch), for `why`.
    Paused { until: i64, why: String },
    /// The file exists but could not be read or parsed. NEVER treat this as `Open`.
    Unknown,
}

impl PauseState {
    /// Seconds remaining — `Some` only once an epoch is both known and still ahead of
    /// `now`. `Unknown` and a `Paused` epoch already in the past both answer `None` here;
    /// callers that must fail closed on `Unknown` match on the enum directly instead (see
    /// [`check_and_probe`]/[`Paused`]).
    pub fn left(&self, now: i64) -> Option<i64> {
        match self {
            PauseState::Paused { until, .. } if *until > now => Some(until - now),
            _ => None,
        }
    }
}

/// Whether a pause is in force at `now`, decided here for every reader: a parsed
/// `until <= now` is `Open`; `Unknown` stays `Unknown` (fail closed).
pub fn pause_state(pause_file: &Path, now: i64) -> PauseState {
    pause_state_in(pause_file, None, now)
}

/// [`pause_state`] for a rune on its own directory `dir`: a pause earned on another directory
/// reads `Open`.
pub fn pause_state_in(pause_file: &Path, dir: Option<&Path>, now: i64) -> PauseState {
    match read_pause_in(pause_file, dir) {
        PauseState::Paused { until, .. } if until <= now => PauseState::Open,
        s => s,
    }
}

/// `capacity_pause_until`/`capacity_pause_why`, as one read, expiry not applied. The file
/// is one line: `<epoch> <iso-stamp> <why...>`; `why` may itself contain spaces, so only
/// the first two fields are stripped (bash's own `awk '{$1="";$2="";...}'`).
pub fn read_pause(pause_file: &Path) -> PauseState {
    read_pause_in(pause_file, None)
}

/// Where the default pause lives, or `<default>.d/<rune>@<key>` for a rune that signs in from its
/// own directory `own_dir`: one file per (rune, directory).
pub fn pause_path(default: &Path, rune: &str, own_dir: Option<&Path>) -> PathBuf {
    match own_dir {
        None => default.to_path_buf(),
        Some(dir) => spira_config::claude_usage::pause_file(default, rune, dir),
    }
}

/// The directory holding the own-directory files next to `default`.
pub fn pause_dir(default: &Path) -> PathBuf {
    let mut d = default.as_os_str().to_owned();
    d.push(".d");
    PathBuf::from(d)
}

/// Every file under `<default>.d` that belongs to `rune`: the old `<rune>` name and each
/// `<rune>@<key>`.
pub fn rune_files(default: &Path, rune: &str) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(pause_dir(default)) else {
        return vec![];
    };
    let mut files: Vec<PathBuf> = rd
        .flatten()
        .filter(|e| {
            let n = e.file_name().to_string_lossy().to_string();
            n == rune || n.strip_prefix(rune).is_some_and(|r| r.starts_with('@'))
        })
        .map(|e| e.path())
        .collect();
    files.sort();
    files
}

/// The pause of a rune signed in on any of `dirs` (none: the default sign-in): `Open` when any
/// directory is, else `Unknown` when any is, else `Paused` until the earliest `until`.
pub fn rune_pause_state(default: &Path, rune: &str, dirs: &[PathBuf], now: i64) -> PauseState {
    if dirs.is_empty() {
        return pause_state(default, now);
    }
    let states: Vec<PauseState> = dirs
        .iter()
        .map(|d| pause_state_in(&pause_path(default, rune, Some(d)), Some(d), now))
        .collect();
    if states.contains(&PauseState::Open) {
        return PauseState::Open;
    }
    if states.contains(&PauseState::Unknown) {
        return PauseState::Unknown;
    }
    states
        .into_iter()
        .filter_map(|s| match s {
            PauseState::Paused { until, why } => Some((until, why)),
            _ => None,
        })
        .min()
        .map_or(PauseState::Unknown, |(until, why)| PauseState::Paused {
            until,
            why,
        })
}

/// The directory a pause file was earned on, `none` when it names none: `Some` only for a
/// readable pause that was not earned on `dir`.
fn earned_elsewhere(pause_file: &Path, dir: &Path) -> Option<String> {
    if !matches!(read_pause_file(pause_file), PauseState::Paused { .. }) {
        return None;
    }
    let text = std::fs::read_to_string(pause_file).ok()?;
    let recorded = text.lines().nth(1).map(str::trim).filter(|l| !l.is_empty());
    (recorded != Some(&dir.display().to_string())).then(|| recorded.unwrap_or("none").to_string())
}

/// The `(rune, until, why, directory)` of each own-directory pause still in force at `now`.
pub fn rune_pauses(default: &Path, now: i64) -> Vec<(String, i64, String, String)> {
    let Ok(rd) = std::fs::read_dir(pause_dir(default)) else {
        return vec![];
    };
    let mut rows: Vec<_> = rd
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            let rune = name.split_once('@')?.0.to_string();
            let PauseState::Paused { until, why } = pause_state(&e.path(), now) else {
                return None;
            };
            let dir = std::fs::read_to_string(e.path())
                .ok()?
                .lines()
                .nth(1)
                .unwrap_or("")
                .to_string();
            Some((rune, until, why, dir))
        })
        .collect();
    rows.sort();
    rows
}

/// [`read_pause`] for a rune on its own directory `dir`: a pause earned on another directory,
/// or on none, belongs to an account the rune no longer uses and reads `Open`.
pub fn read_pause_in(pause_file: &Path, dir: Option<&Path>) -> PauseState {
    match dir {
        Some(d) if earned_elsewhere(pause_file, d).is_some() => PauseState::Open,
        _ => read_pause_file(pause_file),
    }
}

fn read_pause_file(pause_file: &Path) -> PauseState {
    let text = match std::fs::read_to_string(pause_file) {
        Ok(t) => t,
        Err(e) if e.kind() == ErrorKind::NotFound => return PauseState::Open,
        Err(_) => return PauseState::Unknown,
    };
    let first = text.lines().next().unwrap_or("");
    let Some(at) = first
        .split_whitespace()
        .next()
        .and_then(|s| s.parse::<i64>().ok())
    else {
        return PauseState::Unknown;
    };
    let why = first.splitn(3, ' ').nth(2).unwrap_or("").trim().to_string();
    PauseState::Paused { until: at, why }
}

/// `capacity_pause_why` alone (capacity.sh's `status`): `None` when there is no pause or
/// no recorded reason.
pub fn pause_why(pause_file: &Path) -> Option<String> {
    pause_why_in(pause_file, None)
}

/// [`pause_why`] for a rune on its own directory `dir`.
pub fn pause_why_in(pause_file: &Path, dir: Option<&Path>) -> Option<String> {
    match read_pause_in(pause_file, dir) {
        PauseState::Paused { why, .. } if !why.is_empty() => Some(why),
        _ => None,
    }
}

// =========================================================================================
// WRITING THE PAUSE — announced once, extended, never shortened.
// =========================================================================================

/// `capacity_pause_set <epoch> <reason>`. An existing pause is only ever EXTENDED, so a
/// second session dying into the same outage cannot pull the reopening forward to its own
/// — older — reading of `resetsAt`. Available to every caller (dwarf, sentinel, and
/// `capacity.sh pause`), unlike [`check_and_probe`]: recording evidence is not probing.
///
/// Returns the `CAPACITY: ...` line the caller should log, or `None` when the guard above
/// left the file untouched (bash's own early `return 0`, silent).
#[cfg(test)]
pub fn pause_set(
    pause_file: &Path,
    ledger_file: &Path,
    now: i64,
    backoff: i64,
    at: i64,
    why: &str,
) -> Option<String> {
    pause_set_in(
        pause_file,
        None,
        ledger_file,
        now,
        backoff,
        at,
        why,
        &Bus::Off,
    )
}

/// The pause kept in `file` on its `stop/` topic, as the file now stands.
fn say(bus: &Bus, file: &Path) {
    let to = spira_pub::report::Reporter {
        bus: bus.clone(),
        name: "dwarf".into(),
    };
    spira_pub::standing::capacity(&to, file);
}

/// `capacity_pause_set` for the pause of a rune on its own directory `dir`, which the file records.
#[allow(clippy::too_many_arguments)]
pub fn pause_set_in(
    pause_file: &Path,
    dir: Option<&Path>,
    ledger_file: &Path,
    now: i64,
    backoff: i64,
    at: i64,
    why: &str,
    bus: &Bus,
) -> Option<String> {
    let at = if at > now { at } else { now + backoff };
    let cur = match read_pause_in(pause_file, dir) {
        PauseState::Paused { until, .. } => until,
        // Open, or Unknown — a pause this process cannot verify is written over in good
        // faith; the alternative (refusing to write because the old one cannot be read)
        // would leave an account outage unrecorded.
        _ => 0,
    };
    if cur >= at {
        return None;
    }
    if let Some(parent) = pause_file.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let dir_line = dir
        .map(|d| format!("{}\n", d.display()))
        .unwrap_or_default();
    let _ = std::fs::write(
        pause_file,
        format!("{at} {} {why}\n{dir_line}", iso_utc(at)),
    );
    say(bus, pause_file);
    if let Some(parent) = ledger_file.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(ledger_file)
    {
        let _ = writeln!(
            f,
            "{} CAPACITY paused until {} {why}",
            iso_utc(now),
            iso_utc(at)
        );
    }
    Some(format!(
        "CAPACITY: the account is out until {}Z ({}s) — calling is paused, {why} returned unchanged",
        &iso_utc(at)[11..16],
        at - now
    ))
}

// =========================================================================================
// THE OWNER'S CHECK — the only place a probe runs or a stale file is cleared.
// =========================================================================================

/// What [`check_and_probe`] decided — independent of how it got there, so the decision
/// itself is covered by unit tests without a real pause file or a real agent process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Paused {
    Open,
    Paused(i64),
    /// The pause file could not be read or parsed. A caller renders this as `?`, never as
    /// a number, and treats it exactly like `Paused` for any decision that gates
    /// calling (fail closed — see the module doc).
    Unknown,
}

pub struct Verdict {
    pub state: Paused,
    /// Lines `capacity_paused` would have printed via lib.sh's `log` — plain text; the
    /// caller's own `log()` adds the timestamp (matching every other call site in this
    /// crate).
    pub log: Vec<String>,
    /// The pause file should be removed: the window reopened on its own, or a probe
    /// lifted it early. Harmless to skip ([`pause_state`] already reads an
    /// expired file as open); kept for the same tidiness bash's version had.
    pub clear_file: bool,
}

/// What a probe needs: the agent binary, its model, and the shared interval-gate file
/// that keeps repeated calls to this same function (one per call attempt) from paying
/// for a probe more than once per `interval_secs`.
pub struct ProbeCfg<'a> {
    pub exec: &'a dyn Exec,
    pub agent_bin: &'a str,
    pub model: &'a str,
    pub timeout_secs: u64,
    pub interval_secs: i64,
    pub probe_last_file: &'a Path,
    /// The rune's own Claude config directory: the probe asks the account that refused.
    pub config_dir: Option<&'a Path>,
    /// What the pause being probed was earned on: the directory, else the rune's own agent.
    pub scope: Option<&'a Path>,
}

/// `capacity_paused`, run only from the process that owns the probe (dwarf). `probe` is
/// `Some` on every real dwarf call site; a caller that passes `None` gets the file's plain
/// answer with no probing at all — never wrong, just never early.
pub fn paused(pause_file: &Path, now: i64, probe_window: i64, probe: Option<&ProbeCfg>) -> Verdict {
    let dir = probe.and_then(|p| p.scope);
    if let Some((d, old)) = dir.and_then(|d| Some((d, earned_elsewhere(pause_file, d)?))) {
        return Verdict {
            state: Paused::Open,
            log: vec![format!(
                "CAPACITY: {} was earned on {old}, not {} — ignored and removed",
                pause_file.display(),
                d.display()
            )],
            clear_file: true,
        };
    }
    match read_pause_file(pause_file) {
        PauseState::Unknown => Verdict {
            state: Paused::Unknown,
            log: vec!["CAPACITY: the pause file could not be read or parsed — treating the account as paused (failing closed, never as open)".into()],
            clear_file: false,
        },
        PauseState::Open => Verdict { state: Paused::Open, log: vec![], clear_file: false },
        PauseState::Paused { until, .. } => {
            let left = until - now;
            if left <= 0 {
                return Verdict { state: Paused::Open, log: vec!["CAPACITY: the window has reopened — calling resumes".into()], clear_file: true };
            }
            if left > probe_window {
                if let Some(p) = probe {
                    if probe_maybe(p, now) {
                        return Verdict {
                            state: Paused::Open,
                            log: vec![format!("CAPACITY: probe served — pause lifted early (horizon was {left}s out)")],
                            clear_file: true,
                        };
                    }
                }
            }
            Verdict { state: Paused::Paused(left), log: vec![], clear_file: false }
        }
    }
}

/// The account a rune's sessions sign in on: its own directory, or `None` for the default; and the
/// agent program it names, when it does.
pub struct Account<'a> {
    pub rune: &'a str,
    pub dir: Option<&'a Path>,
    pub agent: Option<&'a str>,
}

impl Account<'_> {
    /// What this account's pause is kept per: its directory, else its own agent.
    pub fn scope(&self) -> Option<PathBuf> {
        self.dir
            .map(Path::to_path_buf)
            .or_else(|| self.agent.map(spira_config::claude_usage::agent_scope))
    }

    pub fn pause_file(&self, conf: &Conf) -> PathBuf {
        pause_path(&conf.capacity_pause(), self.rune, self.scope().as_deref())
    }

    pub fn probe_last_file(&self, conf: &Conf) -> PathBuf {
        pause_path(
            &conf.capacity_probe_last(),
            self.rune,
            self.scope().as_deref(),
        )
    }
}

/// One account per directory `who` signs in on, or one on the default sign-in when it has none.
pub fn accounts<'a>(rune: &'a str, who: &'a crate::conf::PersonaAccounts) -> Vec<Account<'a>> {
    let agent = who.agent.as_deref();
    if who.dirs.is_empty() {
        return vec![Account {
            rune,
            dir: None,
            agent,
        }];
    }
    who.dirs
        .iter()
        .map(|d| Account {
            rune,
            dir: Some(d),
            agent,
        })
        .collect()
}

/// `Conf`-driven convenience for dwarf's own call sites: builds the `ProbeCfg` from the
/// resolved config (law-a-binary-resolves-the-config-it-reads: every knob below comes
/// from `conf`, never straight from the environment) and runs [`paused`], removing the
/// pause file when it says to. A rune with no directory of its own also drops a pause
/// file left from when it had one.
pub fn check_and_probe(
    conf: &Conf,
    exec: &dyn Exec,
    now: i64,
    acct: &Account,
    bus: &Bus,
) -> Verdict {
    let (agent, model) = match acct.agent {
        Some(own) => (
            own.to_string(),
            crate::conf::persona_model(acct.rune, &conf.s(spira_config::process::TOML_ENV)),
        ),
        None => (conf.agent(), Ok(conf.capacity_probe_model())),
    };
    check_account(conf, exec, now, acct, bus, &agent, model, true)
}

/// [`check_and_probe`] for a launch profile: `acct.agent` is the profile's agent and `model` its
/// model. Another profile's pause file is never `acct`'s to remove, so no stale file is swept.
pub fn check_and_probe_profile(
    conf: &Conf,
    exec: &dyn Exec,
    now: i64,
    acct: &Account,
    model: &str,
    bus: &Bus,
) -> Verdict {
    let agent = acct.agent.map_or_else(|| conf.agent(), str::to_string);
    check_account(
        conf,
        exec,
        now,
        acct,
        bus,
        &agent,
        Ok(model.to_string()),
        false,
    )
}

#[allow(clippy::too_many_arguments)]
fn check_account(
    conf: &Conf,
    exec: &dyn Exec,
    now: i64,
    acct: &Account,
    bus: &Bus,
    agent: &str,
    model: Result<String, String>,
    sweep_stale: bool,
) -> Verdict {
    let scope = acct.scope();
    let probe_last = acct.probe_last_file(conf);
    let probe_cfg = model.as_deref().ok().map(|model| ProbeCfg {
        exec,
        agent_bin: agent,
        model,
        timeout_secs: conf.capacity_probe_timeout(),
        interval_secs: conf.capacity_probe_interval(),
        probe_last_file: &probe_last,
        config_dir: acct.dir,
        scope: scope.as_deref(),
    });
    let pause_file = acct.pause_file(conf);
    let mut v = paused(
        &pause_file,
        now,
        conf.capacity_probe_window(),
        probe_cfg.as_ref(),
    );
    if let Err(why) = &model {
        v.log.push(format!("CAPACITY: {why} — not probing"));
    }
    if v.clear_file {
        let _ = std::fs::remove_file(&pause_file);
        say(bus, &pause_file);
    }
    let stale: Vec<PathBuf> = match (acct.dir, acct.agent) {
        _ if !sweep_stale => vec![],
        (None, None) => rune_files(&conf.capacity_pause(), acct.rune),
        (None, Some(_)) => rune_files(&conf.capacity_pause(), acct.rune)
            .into_iter()
            .filter(|f| *f != pause_file)
            .collect(),
        (Some(_), _) => Some(pause_dir(&conf.capacity_pause()).join(acct.rune))
            .filter(|p| p.exists())
            .into_iter()
            .collect(),
    };
    for own in stale {
        let was = std::fs::read_to_string(&own)
            .ok()
            .and_then(|t| t.lines().nth(1).map(str::to_string))
            .unwrap_or_else(|| "none".into());
        let _ = std::fs::remove_file(&own);
        say(bus, &own);
        let _ = std::fs::remove_file(
            pause_dir(&conf.capacity_probe_last()).join(own.file_name().unwrap_or_default()),
        );
        let why = if acct.dir.is_none() {
            format!("{} no longer signs in there", acct.rune)
        } else {
            "nothing reads that name now".to_string()
        };
        v.log.push(format!(
            "CAPACITY: {} was earned on {was}, and {why} — ignored and removed",
            own.display()
        ));
    }
    v
}

/// One verdict for a rune on several accounts: `Open` when any is, else `Unknown` when any is, else
/// `Paused` for the shortest wait.
pub fn open_across(states: &[Paused]) -> Paused {
    if states.contains(&Paused::Open) {
        return Paused::Open;
    }
    if states.contains(&Paused::Unknown) {
        return Paused::Unknown;
    }
    states
        .iter()
        .filter_map(|s| {
            if let Paused::Paused(n) = s {
                Some(*n)
            } else {
                None
            }
        })
        .min()
        .map_or(Paused::Open, Paused::Paused)
}

/// `capacity_probe_maybe`: the timestamp is written BEFORE the probe runs, so a process
/// killed mid-probe still respects the interval on the next call instead of looping
/// (law-bound-the-rare-path — the bash version's own comment, carried over unchanged).
fn probe_maybe(p: &ProbeCfg, now: i64) -> bool {
    let last = std::fs::read_to_string(p.probe_last_file)
        .ok()
        .and_then(|t| {
            t.split_whitespace()
                .next()
                .and_then(|s| s.parse::<i64>().ok())
        })
        .unwrap_or(0);
    if now - last < p.interval_secs {
        return false;
    }
    if let Some(parent) = p.probe_last_file.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(p.probe_last_file, format!("{now} {}\n", iso_utc(now)));
    probe(p.exec, p.agent_bin, p.model, p.timeout_secs, p.config_dir)
}

/// `capacity_probe`: `timeout <secs> <agent> -p --model <model>` — the external
/// `timeout(1)` wrapper, exactly as the bash original invoked it, rather than a
/// Rust-level per-call timeout plumbed through `Exec` (which every other call in this
/// crate leaves unbounded, `ports::RealExec{timeout: None}`). A timeout or any non-zero
/// exit is a refusal, never evidence the account is open.
fn probe(
    exec: &dyn Exec,
    agent_bin: &str,
    model: &str,
    timeout_secs: u64,
    config_dir: Option<&Path>,
) -> bool {
    let mut argv = vec![
        timeout_secs.to_string(),
        agent_bin.to_string(),
        "-p".to_string(),
        "--model".to_string(),
        model.to_string(),
    ];
    let prog = match config_dir {
        None => "timeout",
        Some(d) => {
            argv.splice(
                0..0,
                [
                    format!("{}={}", crate::restrict::SIGN_IN_VAR, d.display()),
                    "timeout".to_string(),
                ],
            );
            system_paths::USR_BIN_ENV
        }
    };
    exec.exec(prog, &argv, Some(b"ok".to_vec()), None).code == 0
}

// =========================================================================================
// capacity_reset_at — the OTHER side of the contract: did THIS session die to a refusal.
// =========================================================================================

/// `Some(epoch)` (`Some(0)` if the refusal carried no reset time) if the attempt ended in the
/// account refusing the session; `None` for anything else — a genuine failure read as an outage
/// would stop a bead ever being poisoned (CHECK 4 holds that property).
pub fn refused_until(session: &[Entry]) -> Option<i64> {
    session
        .iter()
        .filter_map(|e| match &e.body {
            Body::TurnEnded {
                why: Why::AccountRefused { resets_at },
                ..
            } => Some(resets_at.value().copied().unwrap_or(0)),
            _ => None,
        })
        .max()
}

/// A session that made calls and whose last word is a tool's own "quota reached" line: `Some` of
/// the seconds the line says the quota lasts, `None` inside when it gives none. A mention of such
/// a line anywhere else in the session's work is not an ending.
pub fn quota_ended(session: &[Entry]) -> Option<Option<i64>> {
    use saga::{Sort, Speaker};
    if !session
        .iter()
        .any(|e| matches!(e.body, Body::CallStarted { .. }))
    {
        return None;
    }
    let last = session.iter().rev().find_map(|e| match &e.body {
        Body::Message {
            speaker: Speaker::Agent,
            sort: Sort::Said,
            text,
        } if !text.trim().is_empty() => Some(text.trim()),
        _ => None,
    })?;
    let first = last.lines().next().unwrap_or("").to_lowercase();
    if last.len() > 400 || !first.contains("quota reached") {
        return None;
    }
    let after = last.to_lowercase();
    let after = after.split("resets in").nth(1);
    let secs = after.map(|t| {
        let mut total = 0i64;
        let mut n = 0i64;
        for c in t.chars().take(24) {
            match c {
                '0'..='9' => n = n * 10 + i64::from(c as u8 - b'0'),
                'h' => total += std::mem::take(&mut n) * 3600,
                'm' => total += std::mem::take(&mut n) * 60,
                's' => total += std::mem::take(&mut n),
                ' ' => {}
                _ => break,
            }
        }
        total
    });
    Some(secs.filter(|s| *s > 0))
}

/// `capacity_reset_at <saga>`: [`refused_until`] of the LAST attempt in the file; `None` when
/// there is no saga. A saga that cannot be read is refused by name.
pub fn reset_at(saga: &Path, mark: &str) -> Result<Option<i64>, saga::Refusal> {
    Ok(ledger::session(Some(saga), mark)?.and_then(|s| refused_until(&s)))
}

// =========================================================================================
// THE WITHDRAWAL LEDGER — which refusal has already been paid back (capacity.sh).
// =========================================================================================

/// `capacity_log_fingerprint`: content, not `stat` — a size/mtime check would read an
/// unchanged log as new after any copy/restore/re-sync, spending a withdrawal that was
/// never earned. sha2 replaces bash's `sha256sum`/`cksum` fallback: both write and read
/// happen in this one crate now, so only internal consistency matters, never the
/// algorithm's name.
pub fn log_fingerprint(path: &Path) -> Option<String> {
    let data = std::fs::read(path).ok()?;
    if data.is_empty() {
        return None;
    }
    let mut h = Sha256::new();
    h.update(&data);
    Some(format!("{:x}", h.finalize()))
}

/// `capacity_withdrawn_fp <id>`: the fingerprint already paid back, or `None`.
pub fn withdrawn_fp(dir: &Path, id: &str) -> Option<String> {
    std::fs::read_to_string(dir.join(id)).ok().and_then(|t| {
        t.lines()
            .next()
            .and_then(|l| l.split_whitespace().next())
            .map(str::to_string)
    })
}

/// `capacity_withdrawn_mark <id> <fp> <attempt>`: written whole, one line per bead.
pub fn withdrawn_mark(
    dir: &Path,
    id: &str,
    fp: &str,
    attempt: i64,
    now: i64,
) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    std::fs::write(dir.join(id), format!("{fp} {attempt} {}\n", iso_utc(now)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::Out;
    use saga::{make, Outcome};
    use std::sync::Mutex;

    fn dir() -> testkit::TempDir {
        testkit::TempDir::new("dwarf-capacity")
    }

    #[test_id(tqe0001)]
    #[test]
    fn a_quota_line_ends_a_session_only_as_its_last_word_after_calls() {
        let at = |lines: &[String]| {
            let es: Vec<Entry> = lines.iter().map(|l| Entry::parse(l).unwrap()).collect();
            quota_ended(&es)
        };
        let call = || make::call("c", "Bash", serde_json::json!({}));
        let line = "⚠ Individual quota reached. Upgrade to continue. Resets in 3h35m10s.";
        assert_eq!(at(&[call(), make::said(line)]), Some(Some(12_910)));
        assert_eq!(at(&[call(), make::said("Quota reached.")]), Some(None));
        assert_eq!(at(&[make::said(line)]), None, "no call was made");
        assert_eq!(
            at(&[call(), make::said(line), make::said("Carrying on.")]),
            None,
            "a mention in the work, then more work"
        );
        let essay = format!("Done. {}", "The tool said: quota reached. ".repeat(20));
        assert_eq!(at(&[call(), make::said(&essay)]), None);
        assert_eq!(at(&[call(), make::said("Finished the work.")]), None);
    }

    // ---- pause_state: fail closed, never open --------------------------------------------

    #[test_id(t6y77lx)]
    #[test]
    fn no_file_is_open() {
        let d = dir();
        assert_eq!(
            pause_state(&d.join("capacity-pause"), 1_000),
            PauseState::Open
        );
    }

    #[test_id(tkz7lag)]
    #[test]
    fn a_parseable_file_is_paused_with_its_reason() {
        let d = dir();
        let p = d.join("capacity-pause");
        std::fs::write(
            &p,
            "1750000000 2025-06-15T16:40:00Z sentinel/sess-1 with spaces\n",
        )
        .unwrap();
        assert_eq!(
            pause_state(&p, 1_749_999_999),
            PauseState::Paused {
                until: 1_750_000_000,
                why: "sentinel/sess-1 with spaces".into()
            }
        );
        assert_eq!(pause_why(&p), Some("sentinel/sess-1 with spaces".into()));
    }

    #[test_id(tqqbfyl)]
    #[test]
    fn unreadable_or_corrupt_is_unknown_never_open() {
        let d = dir();
        let p = d.join("capacity-pause");
        std::fs::write(&p, "not-a-number why\n").unwrap();
        assert_eq!(
            pause_state(&p, 1_000),
            PauseState::Unknown,
            "corrupt content must not read as 0/open"
        );

        // A directory where a file was expected: read_to_string fails with something other
        // than NotFound.
        let as_dir = d.join("is-a-dir");
        std::fs::create_dir_all(&as_dir).unwrap();
        assert_eq!(pause_state(&as_dir, 1_000), PauseState::Unknown);
    }

    #[test_id(tx48znq)]
    #[test]
    fn empty_file_is_unknown() {
        let d = dir();
        let p = d.join("capacity-pause");
        std::fs::write(&p, "").unwrap();
        assert_eq!(pause_state(&p, 1_000), PauseState::Unknown);
    }

    #[test_id(ta8zrxu)]
    #[test]
    fn a_pause_whose_time_has_passed_reads_open_from_pause_state() {
        let d = dir();
        let p = d.join("capacity-pause");
        let now = 1_000_000i64;
        for (until, open) in [(now - 1, true), (now, true), (now + 1, false)] {
            std::fs::write(&p, format!("{until} stamp why\n")).unwrap();
            let got = pause_state(&p, now);
            if open {
                assert_eq!(got, PauseState::Open, "until={until}");
            } else {
                assert_eq!(
                    got,
                    PauseState::Paused {
                        until,
                        why: "why".into()
                    }
                );
            }
        }
        std::fs::write(&p, "").unwrap();
        assert_eq!(pause_state(&p, now), PauseState::Unknown);
    }

    // ---- pause_set: extend-only, backoff on an unparseable/missing reset ------------------

    #[test_id(tmejqc7)]
    #[test]
    fn pause_set_extends_but_never_shortens() {
        let d = dir();
        let pause = d.join("capacity-pause");
        let ledger = d.join("dwarf-ledger.log");
        let now = 1_000_000i64;
        let line = pause_set(&pause, &ledger, now, 900, now + 1000, "first").unwrap();
        assert!(line.contains("1000s"), "{line}");
        assert_eq!(
            pause_state(&pause, now),
            PauseState::Paused {
                until: now + 1000,
                why: "first".into()
            }
        );

        // A SHORTER reopening is refused — the existing, later epoch wins.
        assert!(pause_set(&pause, &ledger, now, 900, now + 500, "second").is_none());
        assert_eq!(
            pause_state(&pause, now),
            PauseState::Paused {
                until: now + 1000,
                why: "first".into()
            }
        );

        // A LATER one extends.
        let line2 = pause_set(&pause, &ledger, now, 900, now + 2000, "third").unwrap();
        assert!(line2.contains("2000s"));
        assert_eq!(
            pause_state(&pause, now),
            PauseState::Paused {
                until: now + 2000,
                why: "third".into()
            }
        );

        let ledger_text = std::fs::read_to_string(&ledger).unwrap();
        assert_eq!(
            ledger_text.lines().count(),
            2,
            "the refused write appends nothing: {ledger_text}"
        );
        assert!(ledger_text.contains("CAPACITY paused until"));
    }

    #[test_id(tnobidc)]
    #[test]
    fn pause_set_fails_closed_on_an_unparseable_or_missing_reset_time() {
        // reset_at's `Some(0)` ("hit, but no known resetsAt") must still pause — the
        // bash original's `${at:-0}` guard, never treated as "no limit".
        let d = dir();
        let pause = d.join("capacity-pause");
        let ledger = d.join("dwarf-ledger.log");
        let now = 1_000_000i64;
        let line = pause_set(&pause, &ledger, now, 900, 0, "unparseable reset").unwrap();
        assert!(
            line.contains("900s"),
            "falls back to the backoff, never 'no limit': {line}"
        );
        assert_eq!(
            pause_state(&pause, now),
            PauseState::Paused {
                until: now + 900,
                why: "unparseable reset".into()
            }
        );
    }

    // ---- reset_at: the LAST attempt only, and "hit but no resetsAt" is Some(0) -----------

    const MARK: &str = "=== spira attempt";

    fn saga_of(entries: &[String]) -> String {
        make::opened() + &entries.concat()
    }

    fn reset_of(text: &str) -> Option<i64> {
        let d = dir();
        let p = d.join("a.saga");
        std::fs::write(&p, text).unwrap();
        reset_at(&p, MARK).unwrap()
    }

    #[test_id(t20zxqd)]
    #[test]
    fn missing_or_empty_saga_is_none() {
        let d = dir();
        assert_eq!(reset_at(&d.join("missing.saga"), MARK), Ok(None));
        assert_eq!(reset_of(""), None);
    }

    #[test_id(t7hqran)]
    #[test]
    fn a_genuine_failure_is_none_not_a_refusal() {
        let failed = make::turn_end(Outcome::Failed, Why::Error, "some other error");
        assert_eq!(reset_of(&saga_of(&[failed])), None);
    }

    #[test_id(ty9e4y9)]
    #[test]
    fn an_account_refusal_with_a_reset_time_is_some_of_the_epoch() {
        let refused = make::account_refused(Some(1_750_003_600));
        assert_eq!(reset_of(&saga_of(&[refused])), Some(1_750_003_600));
    }

    #[test_id(tm0nx2u)]
    #[test]
    fn a_refusal_with_no_reset_time_is_some_zero_never_none() {
        assert_eq!(
            reset_of(&saga_of(&[make::account_refused(None)])),
            Some(0),
            "a refusal with no reset time is still a refusal"
        );
    }

    #[test_id(tfldfx0)]
    #[test]
    fn only_the_last_attempt_is_read() {
        let first = saga_of(&[make::account_refused(Some(111))]);
        let second = saga_of(&[make::turn_end(Outcome::Done, Why::Finished, "")]);
        assert_eq!(
            reset_of(&format!(
                "{MARK} 1 dwarf=a\n{first}{MARK} 2 dwarf=b\n{second}"
            )),
            None,
            "attempt 1's refusal must not leak into attempt 2's verdict"
        );
    }

    #[test_id(tol9cdd)]
    #[test]
    fn a_saga_of_another_version_is_refused_by_name() {
        let d = dir();
        let p = d.join("a.saga");
        std::fs::write(&p, make::opened().replace("\"version\":1", "\"version\":9")).unwrap();
        let refusal = reset_at(&p, MARK).unwrap_err().to_string();
        assert!(refusal.contains("saga version 9"), "{refusal}");
        assert!(refusal.contains("a.saga:1"), "{refusal}");
    }

    // ---- the owner's check: the four cases of test-capacity-probe.sh (retired, wave 4.26) -

    struct FakeExec(Mutex<Vec<String>>, i32);
    impl Exec for FakeExec {
        fn exec(
            &self,
            prog: &str,
            args: &[String],
            _stdin: Option<Vec<u8>>,
            _cwd: Option<&Path>,
        ) -> Out {
            self.0
                .lock()
                .unwrap()
                .push(format!("{prog} {}", args.join(" ")));
            if self.1 == 0 {
                Out::ok("")
            } else {
                Out::fail(self.1, "")
            }
        }
    }

    fn probe_cfg<'a>(exec: &'a FakeExec, probe_last: &'a Path) -> ProbeCfg<'a> {
        ProbeCfg {
            exec,
            agent_bin: "claude",
            model: "m",
            timeout_secs: 30,
            interval_secs: 0,
            probe_last_file: probe_last,
            config_dir: None,
            scope: None,
        }
    }

    #[test_id(tl87rmj)]
    #[test]
    fn case0_positive_control_no_pause_probe_not_called() {
        let d = dir();
        let exec = FakeExec(Mutex::new(vec![]), 0);
        let probe_last = d.join("probe-last");
        let v = paused(
            &d.join("capacity-pause"),
            1000,
            300,
            Some(&probe_cfg(&exec, &probe_last)),
        );
        assert_eq!(v.state, Paused::Open);
        assert!(
            exec.0.lock().unwrap().is_empty(),
            "probe must not run when nothing is paused"
        );
    }

    #[test_id(tdhklvk)]
    #[test]
    fn case1_probe_served_lifts_the_pause_early() {
        let d = dir();
        let pause = d.join("capacity-pause");
        let now = 1_000_000i64;
        std::fs::write(&pause, format!("{} iso probe-test\n", now + 86_400)).unwrap(); // 24h out
        let exec = FakeExec(Mutex::new(vec![]), 0); // serves
        let probe_last = d.join("probe-last");
        let v = paused(&pause, now, 300, Some(&probe_cfg(&exec, &probe_last))); // window=5min
        assert_eq!(v.state, Paused::Open);
        assert!(v.clear_file);
        assert!(!exec.0.lock().unwrap().is_empty(), "probe WAS called");
    }

    #[test_id(ta3wrbi)]
    #[test]
    fn case2_probe_refused_keeps_the_pause() {
        let d = dir();
        let pause = d.join("capacity-pause");
        let now = 1_000_000i64;
        std::fs::write(&pause, format!("{} iso probe-test\n", now + 86_400)).unwrap();
        let exec = FakeExec(Mutex::new(vec![]), 1); // refuses
        let probe_last = d.join("probe-last");
        let v = paused(&pause, now, 300, Some(&probe_cfg(&exec, &probe_last)));
        assert_eq!(v.state, Paused::Paused(86_400));
        assert!(!v.clear_file);
        assert!(!exec.0.lock().unwrap().is_empty(), "probe WAS called");
    }

    #[test_id(t9b0ave)]
    #[test]
    fn case3_close_horizon_never_probes() {
        let d = dir();
        let pause = d.join("capacity-pause");
        let now = 1_000_000i64;
        std::fs::write(&pause, format!("{} iso probe-test\n", now + 120)).unwrap(); // 2 min
        let exec = FakeExec(Mutex::new(vec![]), 0);
        let probe_last = d.join("probe-last");
        let v = paused(&pause, now, 300, Some(&probe_cfg(&exec, &probe_last))); // window=5min
        assert_eq!(v.state, Paused::Paused(120));
        assert!(
            exec.0.lock().unwrap().is_empty(),
            "probe NOT called — horizon is within the window"
        );
    }

    #[test_id(tr6vgdo)]
    #[test]
    fn a_reopened_window_clears_the_file_and_logs_resumption() {
        let d = dir();
        let pause = d.join("capacity-pause");
        std::fs::write(&pause, "500 iso why\n").unwrap();
        let v = paused(&pause, 1000, 300, None);
        assert_eq!(v.state, Paused::Open);
        assert!(v.clear_file);
        assert!(v.log.iter().any(|l| l.contains("window has reopened")));
    }

    #[test_id(t0owpb0)]
    #[test]
    fn unreadable_pause_file_gates_as_paused_not_open_even_without_a_probe() {
        let d = dir();
        let pause = d.join("capacity-pause");
        std::fs::write(&pause, "garbage\n").unwrap();
        let v = paused(&pause, 1000, 300, None);
        assert_eq!(
            v.state,
            Paused::Unknown,
            "fail closed: never Open on an unreadable file"
        );
    }

    #[test_id(tta83gm)]
    #[test]
    fn the_probe_interval_gates_repeated_probing() {
        let d = dir();
        let pause = d.join("capacity-pause");
        let now = 1_000_000i64;
        std::fs::write(&pause, format!("{} iso why\n", now + 86_400)).unwrap();
        let probe_last = d.join("probe-last");
        std::fs::write(&probe_last, format!("{now}\n")).unwrap(); // just probed
        let exec = FakeExec(Mutex::new(vec![]), 0);
        let cfg = ProbeCfg {
            exec: &exec,
            agent_bin: "claude",
            model: "m",
            timeout_secs: 30,
            interval_secs: 3600,
            probe_last_file: &probe_last,
            config_dir: None,
            scope: None,
        };
        let v = paused(&pause, now + 10, 300, Some(&cfg)); // only 10s later, interval is 1h
        assert_eq!(v.state, Paused::Paused(86_390));
        assert!(
            exec.0.lock().unwrap().is_empty(),
            "within the interval — no second probe"
        );
    }

    // ---- one pause per account ------------------------------------------------------------

    fn conf_over(run: &Path) -> Conf {
        let mut vars = crate::tests::complete_vars();
        vars.insert("SPIRA_RUN".into(), run.display().to_string());
        vars.insert(
            "SPIRA_CAPACITY_PAUSE".into(),
            run.join("capacity-pause").display().to_string(),
        );
        vars.insert(
            "SPIRA_CAPACITY_PROBE_LAST".into(),
            run.join("capacity-probe-last").display().to_string(),
        );
        Conf::new(
            &crate::seam::Snapshot {
                vars,
                ..Default::default()
            },
            Path::new("h/spira"),
        )
    }

    const NOW: i64 = 1_000_000;

    fn write_rune_pause(run: &Path, rune: &str, dir: &str) -> PathBuf {
        let p = pause_path(&run.join("capacity-pause"), rune, Some(Path::new(dir)));
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, format!("{} iso why\n{dir}\n", NOW + 864_000)).unwrap();
        p
    }

    #[test_id(th1jfxy)]
    #[test]
    fn a_pause_earned_on_a_directory_the_rune_left_is_open_and_removed() {
        let d = dir();
        let conf = conf_over(d.path());
        let exec = FakeExec(Mutex::new(vec![]), 1);
        let file = pause_path(
            &d.path().join("capacity-pause"),
            "builder",
            Some(Path::new("new/dir")),
        );
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, format!("{} iso why\nold/dir\n", NOW + 864_000)).unwrap();
        let v = check_and_probe(
            &conf,
            &exec,
            NOW,
            &Account {
                rune: "builder",
                dir: Some(Path::new("new/dir")),
                agent: None,
            },
            &Bus::Off,
        );
        assert_eq!(v.state, Paused::Open);
        assert!(!file.exists(), "the stale pause is removed");
        assert!(
            v.log
                .iter()
                .any(|l| l.contains("old/dir") && l.contains("new/dir")),
            "{:?}",
            v.log
        );
        assert!(
            exec.0.lock().unwrap().is_empty(),
            "a stale pause is not probed"
        );
    }

    #[test_id(tn1z8bz)]
    #[test]
    fn a_pause_left_by_a_rune_that_no_longer_has_a_directory_is_ignored_and_removed() {
        let d = dir();
        let conf = conf_over(d.path());
        let exec = FakeExec(Mutex::new(vec![]), 1);
        let file = write_rune_pause(d.path(), "builder", "old/dir");
        let v = check_and_probe(
            &conf,
            &exec,
            NOW,
            &Account {
                rune: "builder",
                dir: None,
                agent: None,
            },
            &Bus::Off,
        );
        assert_eq!(v.state, Paused::Open, "the default pause is absent");
        assert!(!file.exists());
        assert!(
            v.log
                .iter()
                .any(|l| l.contains("old/dir") && l.contains("builder")),
            "{:?}",
            v.log
        );
    }

    fn conf_with_personas(run: &Path, personas: &str) -> Conf {
        let over = run.join("personas.toml");
        std::fs::write(&over, personas).unwrap();
        let mut vars = crate::tests::complete_vars();
        vars.insert("SPIRA_RUN".into(), run.display().to_string());
        vars.insert(
            "SPIRA_TOML".into(),
            format!("{}:{}", vars["SPIRA_TOML"], over.display()),
        );
        vars.insert(
            "SPIRA_CAPACITY_PAUSE".into(),
            run.join("capacity-pause").display().to_string(),
        );
        vars.insert(
            "SPIRA_CAPACITY_PROBE_LAST".into(),
            run.join("capacity-probe-last").display().to_string(),
        );
        Conf::new(
            &crate::seam::Snapshot {
                vars,
                ..Default::default()
            },
            Path::new("h/spira"),
        )
    }

    const OWN_AGENT_PERSONAS: &str = "[persona.builder]\nmodel = \"own-model\"\nagent = \"own-agent\"\n[persona.mender]\nmodel = \"mender-model\"\n";

    #[test_id(toyktnm)]
    #[test]
    fn a_limit_one_agent_program_hit_leaves_a_persona_on_another_callable() {
        let d = dir();
        let conf = conf_with_personas(d.path(), OWN_AGENT_PERSONAS);
        let own = Account {
            rune: "builder",
            dir: None,
            agent: Some("own-agent"),
        };
        let other = Account {
            rune: "ops",
            dir: None,
            agent: None,
        };
        let file = own.pause_file(&conf);
        assert_ne!(file, other.pause_file(&conf));
        let said = pause_set_in(
            &file,
            own.scope().as_deref(),
            &conf.ledger(),
            NOW,
            900,
            NOW + 864_000,
            "limit",
            &Bus::Off,
        );
        assert!(said.is_some());
        let exec = FakeExec(Mutex::new(vec![]), 1);
        let v = check_and_probe(&conf, &exec, NOW, &other, &Bus::Off);
        assert_eq!(v.state, Paused::Open);
        assert!(exec.0.lock().unwrap().is_empty());
        let v = check_and_probe(&conf, &exec, NOW, &own, &Bus::Off);
        assert!(matches!(v.state, Paused::Paused(_)), "{:?}", v.state);
    }

    #[test_id(trjy26r)]
    #[test]
    fn the_probe_of_a_persona_with_its_own_agent_runs_that_program_on_its_model_and_lifts_only_its_pause(
    ) {
        let d = dir();
        let conf = conf_with_personas(d.path(), OWN_AGENT_PERSONAS);
        let own = Account {
            rune: "builder",
            dir: None,
            agent: Some("own-agent"),
        };
        let other = Account {
            rune: "ops",
            dir: None,
            agent: None,
        };
        for a in [&own, &other] {
            let file = a.pause_file(&conf);
            pause_set_in(
                &file,
                a.scope().as_deref(),
                &conf.ledger(),
                NOW,
                900,
                NOW + 864_000,
                "limit",
                &Bus::Off,
            );
        }
        let exec = FakeExec(Mutex::new(vec![]), 0);
        let v = check_and_probe(&conf, &exec, NOW, &own, &Bus::Off);
        assert_eq!(v.state, Paused::Open);
        let ran = exec.0.lock().unwrap().clone();
        assert_eq!(ran.len(), 1, "{ran:?}");
        assert!(
            ran[0].contains(" own-agent -p --model own-model") && !ran[0].contains(&conf.agent()),
            "{ran:?}"
        );
        assert!(!own.pause_file(&conf).exists());
        assert!(
            other.pause_file(&conf).exists(),
            "another program's pause stands"
        );
        let exec = FakeExec(Mutex::new(vec![]), 1);
        let v = check_and_probe(&conf, &exec, NOW, &other, &Bus::Off);
        assert!(matches!(v.state, Paused::Paused(_)), "{:?}", v.state);
        let ran = exec.0.lock().unwrap().clone();
        assert!(
            ran.iter()
                .all(|r| r.contains(&conf.agent()) && !r.contains("own-agent")),
            "{ran:?}"
        );
    }

    #[test_id(tz0aeoc)]
    #[test]
    fn what_reads_a_personas_pause_agrees_with_what_wrote_it() {
        let d = dir();
        let conf = conf_with_personas(d.path(), OWN_AGENT_PERSONAS);
        let spec = conf.s(spira_config::process::TOML_ENV);
        let own = Account {
            rune: "builder",
            dir: None,
            agent: Some("own-agent"),
        };
        pause_set_in(
            &own.pause_file(&conf),
            own.scope().as_deref(),
            &conf.ledger(),
            NOW,
            900,
            NOW + 5_000,
            "limit",
            &Bus::Off,
        );
        let state = |rune: &str| {
            let scopes = crate::conf::persona_pause_scopes(rune, &spec).unwrap();
            rune_pause_state(&conf.capacity_pause(), rune, &scopes, NOW)
        };
        assert!(matches!(state("builder"), PauseState::Paused { .. }));
        assert_eq!(state("ops"), PauseState::Open);
        assert_eq!(rune_pauses(&conf.capacity_pause(), NOW).len(), 1);
    }

    #[test_id(twiii8z)]
    #[test]
    fn a_probe_asks_the_account_that_refused_and_stamps_its_own_interval() {
        let d = dir();
        let conf = conf_over(d.path());
        let exec = FakeExec(Mutex::new(vec![]), 1);
        write_rune_pause(d.path(), "builder", "builder/dir");
        let v = check_and_probe(
            &conf,
            &exec,
            NOW,
            &Account {
                rune: "builder",
                dir: Some(Path::new("builder/dir")),
                agent: None,
            },
            &Bus::Off,
        );
        assert!(matches!(v.state, Paused::Paused(_)), "{:?}", v.state);
        let ran = exec.0.lock().unwrap().clone();
        assert_eq!(ran.len(), 1, "{ran:?}");
        assert!(
            ran[0].starts_with(system_paths::USR_BIN_ENV)
                && ran[0].contains("CLAUDE_CONFIG_DIR=builder/dir"),
            "{ran:?}"
        );
        assert!(d
            .path()
            .join("capacity-probe-last.d/builder@builder%dir")
            .exists());
        assert!(!d.path().join("capacity-probe-last").exists());

        std::fs::write(
            d.path().join("capacity-pause"),
            format!("{} iso why\n", NOW + 864_000),
        )
        .unwrap();
        check_and_probe(
            &conf,
            &exec,
            NOW,
            &Account {
                rune: "ops",
                dir: None,
                agent: None,
            },
            &Bus::Off,
        );
        let ran = exec.0.lock().unwrap().clone();
        assert_eq!(ran.len(), 2, "{ran:?}");
        assert!(
            ran[1].starts_with("timeout ") && !ran[1].contains("CLAUDE_CONFIG_DIR"),
            "{ran:?}"
        );
        assert!(d.path().join("capacity-probe-last").exists());
    }

    #[test_id(t4mvxff)]
    #[test]
    fn a_runes_own_pause_records_its_directory_and_leaves_the_default_alone() {
        let d = dir();
        let file = pause_path(
            &d.path().join("capacity-pause"),
            "builder",
            Some(Path::new("b")),
        );
        pause_set_in(
            &file,
            Some(Path::new("b")),
            &d.path().join("ledger"),
            NOW,
            60,
            NOW + 600,
            "sp-x",
            &Bus::Off,
        );
        assert_eq!(
            std::fs::read_to_string(&file).unwrap().lines().nth(1),
            Some("b")
        );
        assert!(!d.path().join("capacity-pause").exists());
        assert_eq!(rune_pauses(&d.path().join("capacity-pause"), NOW).len(), 1);
        assert_eq!(
            read_pause_in(&file, Some(Path::new("other"))),
            PauseState::Open
        );
    }

    #[test_id(tqjvqe2)]
    #[test]
    fn one_directorys_refusal_leaves_the_others_pause_in_force() {
        let d = dir();
        let default = d.path().join("capacity-pause");
        let a = write_rune_pause(d.path(), "builder", "acc/a");
        let b_file = pause_path(&default, "builder", Some(Path::new("acc/b")));
        pause_set_in(
            &b_file,
            Some(Path::new("acc/b")),
            &d.path().join("ledger"),
            NOW,
            60,
            NOW + 600,
            "sp-x",
            &Bus::Off,
        );
        assert!(a.exists() && b_file.exists());
        let dirs = [PathBuf::from("acc/a"), PathBuf::from("acc/b")];
        assert!(
            matches!(
                pause_state_in(&a, Some(&dirs[0]), NOW),
                PauseState::Paused { .. }
            ),
            "A's pause survives B's"
        );
        assert!(
            matches!(rune_pause_state(&default, "builder", &dirs, NOW), PauseState::Paused { until, .. } if until == NOW + 600),
            "earliest until"
        );
        std::fs::remove_file(&b_file).unwrap();
        assert_eq!(
            rune_pause_state(&default, "builder", &dirs, NOW),
            PauseState::Open
        );
    }

    #[test_id(twwe5ai)]
    #[test]
    fn a_rune_on_several_accounts_is_open_when_any_is_and_waits_the_shortest_when_none_is() {
        assert_eq!(
            open_across(&[Paused::Paused(60), Paused::Open]),
            Paused::Open
        );
        assert_eq!(
            open_across(&[Paused::Paused(60), Paused::Unknown]),
            Paused::Unknown
        );
        assert_eq!(
            open_across(&[Paused::Paused(60), Paused::Paused(30)]),
            Paused::Paused(30)
        );
    }

    #[test_id(tf657tw)]
    #[test]
    fn a_pause_at_the_old_name_is_removed_with_a_log_line() {
        let d = dir();
        let conf = conf_over(d.path());
        let exec = FakeExec(Mutex::new(vec![]), 1);
        let old = d.path().join("capacity-pause.d/builder");
        std::fs::create_dir_all(old.parent().unwrap()).unwrap();
        std::fs::write(&old, format!("{} iso why\nacc/a\n", NOW + 864_000)).unwrap();
        let v = check_and_probe(
            &conf,
            &exec,
            NOW,
            &Account {
                rune: "builder",
                dir: Some(Path::new("acc/a")),
                agent: None,
            },
            &Bus::Off,
        );
        assert_eq!(v.state, Paused::Open);
        assert!(!old.exists());
        assert!(
            v.log.iter().any(|l| l.contains("capacity-pause.d/builder")),
            "{:?}",
            v.log
        );
    }

    // ---- fingerprint / withdrawal ledger --------------------------------------------------

    #[test_id(tu2lw28)]
    #[test]
    fn fingerprint_is_stable_and_empty_file_has_none() {
        let d = dir();
        let p = d.join("a.log");
        std::fs::write(&p, "same content\n").unwrap();
        let fp1 = log_fingerprint(&p).unwrap();
        let fp2 = log_fingerprint(&p).unwrap();
        assert_eq!(fp1, fp2);
        std::fs::write(&p, "").unwrap();
        assert_eq!(log_fingerprint(&p), None);
    }

    #[test_id(tqicwbl)]
    #[test]
    fn withdrawn_mark_and_fp_round_trip() {
        let d = dir();
        let wd = d.join("capacity-withdrawn");
        assert_eq!(withdrawn_fp(&wd, "sp-x"), None);
        withdrawn_mark(&wd, "sp-x", "abc123", 2, 1_000_000).unwrap();
        assert_eq!(withdrawn_fp(&wd, "sp-x"), Some("abc123".into()));
    }
}
