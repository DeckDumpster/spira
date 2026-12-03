//! The pane's sections. Each function answers one question and renders every row it could
//! show, most important first — `frame` decides how many of those rows survive the pane's
//! actual height (via `share`), so no section here trims itself to a guessed budget.
//!
//! A MISSING READING RENDERS `?`, NEVER 0 OR AN EMPTY ROW (law-absence-needs-a-positive-
//! control): a broken probe must never be indistinguishable from good news.

use super::colors::*;
use super::fmt::*;
use super::model::Snapshot;
use crate::lctui::visible_len;

pub const MAX_SECTION_ROWS: i64 = 20;
pub const MAX_NEXT_ROWS: i64 = 5;
pub const MAX_RECENT_ROWS: i64 = 5;
pub const MAX_INFLOW_ROWS: i64 = 40;
pub const NEXT_BASE_ROWS: i64 = 5;
pub const RECENT_BASE_ROWS: i64 = 5;
pub const INFLOW_BASE_ROWS: i64 = 5;

/// External facts `header_line` needs that are not in the snapshot: world.sh's halt/drain
/// stamps and the sentinel timer's live state. Read once per frame by the caller (`health`'s
/// main, or a test fixture) — never shelled out to from here, on the hot 2s repaint path.
#[derive(Debug, Clone, Default)]
pub struct HaltState {
    pub stamp_exists: bool,
    pub since: String,
    pub why: String,
    /// `None` when the timer's state could not be determined at all (`spira_unit` returned
    /// `?`, or `systemctl` itself failed) — distinct from a definite "inactive".
    pub sentinel_active: Option<bool>,
}

#[derive(Debug, Clone, Default)]
pub struct DrainState {
    /// `Some(mtime)` when `world.draining` exists; its mtime, epoch seconds.
    pub stamp_mtime: Option<i64>,
}

/// The one line a pane shows when its config cannot be resolved: never a path it made up.
pub fn refusal_lines(err: &str) -> Vec<String> {
    vec![format!("{B}{BAD} \u{25a0} health: config unresolved {RST}{DIM}{err}{RST}")]
}

/// Whether the scheduler has the sentinel task armed, from the snapshot's `SP_SENTINEL_TIMER`:
/// `1` armed, `0` not, anything else (`?`, absent) unknown.
pub fn sentinel_armed(snap: &Snapshot) -> Option<bool> {
    match snap.get("SP_SENTINEL_TIMER") {
        Some("1") => Some(true),
        Some("0") => Some(false),
        _ => None,
    }
}

fn lifecycle_line(snap: &Snapshot) -> Option<String> {
    let age = match snap.get("SP_LC_STALE_S")? {
        "?" => "?".to_string(),
        v => v.parse::<i64>().ok().filter(|n| *n > 0)?.to_string(),
    };
    let secs = if age == "?" { "" } else { "s" };
    Some(if snap.get("SP_LC_NOT_RUNNING") == Some("1") {
        format!(" {DIM}lifecycle{RST}  {BAD}store not running{RST}, data from {age}{secs} ago")
    } else {
        format!(" {DIM}lifecycle{RST}  {BAD}STALE {age}{secs}{RST} — last good read, the store did not answer")
    })
}

fn halt_banner(h: &HaltState) -> Vec<String> {
    if !h.stamp_exists && h.sentinel_active == Some(true) {
        return Vec::new();
    }
    let mut out = vec![format!(
        "{B}{BAD} \u{25a0} SPIRA STOPPED {RST}{DIM} no dwarves are called; nothing lands{RST}"
    )];
    if !h.since.is_empty() {
        out.push(format!("  {DIM}since{RST} {}", h.since));
    }
    if !h.why.is_empty() {
        let w: String = h.why.chars().take(60).collect();
        out.push(format!("  {DIM}why{RST}   {w}"));
    }
    if h.sentinel_active != Some(true) && h.since.is_empty() {
        let tstate = match h.sentinel_active {
            Some(false) => "not armed",
            None => "unknown",
            Some(true) => unreachable!(),
        };
        out.push(format!(
            "  {DIM}the sentinel task is {tstate} and no world.sh halt was recorded{RST}"
        ));
    }
    out
}

fn drain_banner(d: &DrainState, now: i64) -> Vec<String> {
    let Some(mtime) = d.stamp_mtime else { return Vec::new() };
    let mins_disp = if mtime > 0 { (now - mtime) / 60 } else {
        return vec![
            format!("{B}{WARN} \u{23f8} DRAINING {RST}{DIM} calls gated for {RST}?{DIM}m — loop and landing continue{RST}"),
            format!("  {DIM}lift it:{RST} world.sh resume"),
        ];
    };
    vec![
        format!("{B}{WARN} \u{23f8} DRAINING {RST}{DIM} calls gated for {RST}{mins_disp}{DIM}m — loop and landing continue{RST}"),
        format!("  {DIM}lift it:{RST} world.sh resume"),
    ]
}

fn hotfix_banner(snap: &Snapshot) -> Vec<String> {
    let Some(line) = snap.get("SP_HOTFIX_LINE").filter(|s| !s.is_empty()) else { return Vec::new() };
    let mut out = Vec::new();
    if snap.get("SP_HOTFIX_ALERT").is_some_and(|s| !s.is_empty()) {
        out.push(format!("{B}{BAD} \u{25a0} HOTFIX PAST THRESHOLD {RST}{DIM}{RST}"));
    } else {
        out.push(format!("{B}{WARN} \u{25a0} HOTFIX {RST}{DIM}{RST}"));
    }
    out.push(format!("  {line}"));
    if let Some(alert) = snap.get("SP_HOTFIX_ALERT").filter(|s| !s.is_empty()) {
        out.push(format!("  {BAD}{alert}{RST}"));
    }
    out.push(format!(
        "  {DIM}clear it:{RST} release rollback, or land the fix (it supersedes automatically)"
    ));
    out
}

/// The alternate run dir (repo-relative, then XDG) that holds a `cockpit.env` when none is at `run`.
pub fn mismatch_alt_of(run: &str, instance: &str, repo: Option<&str>, xdg_data: Option<&str>, home: &str) -> Option<String> {
    let inst_sfx = if instance == "prod" { String::new() } else { format!("-{instance}") };
    let mut alts = Vec::new();
    if let Some(repo) = repo {
        alts.push(format!("{repo}/.runtime/spira{inst_sfx}"));
    }
    let xdg_data = xdg_data.map_or_else(|| format!("{home}/.local/share"), str::to_string);
    alts.push(format!("{xdg_data}/spira{inst_sfx}/run"));
    alts.into_iter().find(|alt| alt != run && std::path::Path::new(alt).join("cockpit.env").is_file())
}

/// `mismatch_alt`: the alternate `$SPIRA_RUN` derivation (repo-relative or XDG) that
/// actually holds a `cockpit.env`, when it differs from `run_dir` — computed by the
/// caller (it needs the filesystem and `$SPIRA_REPO`/`$XDG_DATA_HOME`/`$SPIRA_INSTANCE`),
/// passed in so this stays a pure string-formatting function. `conf.sh` derives
/// `$SPIRA_RUN` from whether `$SPIRA_REPO` is writable, so a service installed from a
/// writable repo and a reader invoked from a read-only release tree can derive two
/// different paths for the same collector (law-absence-needs-a-positive-control).
fn snap_absent_banner(cols: i64, run_dir: &str, mismatch_alt: Option<&str>) -> Vec<String> {
    if let Some(alt) = mismatch_alt {
        return vec![
            format!("{B}{WARN} \u{25a0} PATH MISMATCH{RST} {DIM}— SPIRA_RUN differs for writer and reader{RST}"),
            format!("  {DIM}exists at{RST} {}", fit(alt, cols - 12)),
            format!("  {DIM}reader at{RST} {}", fit(run_dir, cols - 12)),
        ];
    }
    vec![format!("{DIM}  no snapshot — cockpit not yet run at {}{RST}", fit(run_dir, cols - 28))]
}

/// `header_line` — the pane's banner. `hhmm` is the current local time already formatted
/// (`date +%H:%M` in the original); `writer_age` is [`super::frame::FrameInputs::writer_age`].
#[allow(clippy::too_many_arguments)]
pub fn header_line(
    snap: &Snapshot,
    cols: i64,
    hhmm: &str,
    writer_age: Option<i64>,
    snap_stale_s: i64,
    stalled_probe_names: &[String],
    snap_exists: bool,
    run_dir: &str,
    mismatch_alt: Option<&str>,
    halt: &HaltState,
    drain: &DrainState,
    now: i64,
    deadman_secs: i64,
) -> Vec<String> {
    let mut out = Vec::new();

    let mut stale = String::new();
    if snap_exists && writer_age.is_none_or(|age| age > snap_stale_s) {
        stale = if stalled_probe_names.is_empty() {
            let why = writer_age.map_or("scheduler unanswered".to_string(), |age| format!("{age}s"));
            format!("  {BAD}{B}FAULT ({why}){RST}")
        } else {
            format!("  {BAD}{B}STALE{RST}")
        };
    }

    out.extend(halt_banner(halt));
    out.extend(drain_banner(drain, now));
    out.extend(hotfix_banner(snap));

    out.push(format!(
        "{B}{ACC}SPIRA{RST} {hhmm}   {DIM}sentinel{RST} {} {}s  {DIM}ops{RST} {} {}s  {DIM}heimdall{RST} {} {}{stale}",
        dot(snap.get("SP_SENTINEL_TIMER") == Some("1")),
        snap.q("SP_SENTINEL_AGE"),
        dot(snap.get("SP_OPS_TIMER") == Some("1")),
        snap.q("SP_OPS_AGE"),
        dot(snap.get("SP_HEIMDALL_TIMER") == Some("1")),
        age_str(snap.q("SP_HEIMDALL_AGE"), 180),
    ));

    out.extend(super::goodput::top_lines(snap, cols, deadman_secs, now));

    let firing = snap.get("SP_HEIMDALL_FIRING").unwrap_or("0");
    if firing == "?" {
        out.push(format!(
            " {DIM}ALERT{RST}  {BAD}{B}? — Heimdall's heartbeat could not be read{RST}"
        ));
    } else if firing != "0" {
        let keys = snap.q("SP_HEIMDALL_KEYS").replace(',', " ");
        out.push(format!(" {DIM}ALERT{RST}  {BAD}{B}{firing}{RST} firing  {BAD}{keys}{RST}"));
    }

    out.extend(lifecycle_line(snap));

    let overrides_n = snap.get("SP_OVERRIDES_N").unwrap_or("0");
    if overrides_n == "?" {
        out.push(format!(" {DIM}overrides{RST}  {BAD}?{RST} — could not be read"));
    } else if overrides_n != "0" {
        let failed = snap.get("SP_OVERRIDES_FAILED").unwrap_or("0");
        let failed_seg = if failed != "0" { format!("{BAD}{failed} failed{RST}  ") } else { String::new() };
        let list = snap.q("SP_OVERRIDES_LIST").replace(',', " ");
        out.push(format!(" {DIM}overrides{RST}  {failed_seg}{list}"));
    }

    if snap_exists {
        if !stalled_probe_names.is_empty() {
            let mut parts = Vec::new();
            for name in stalled_probe_names {
                let killed = snap.get(&format!("SP_PROBE_KILLED_{name}")).unwrap_or("?");
                parts.push(format!("{name}: timeout \u{d7}{killed}"));
            }
            out.push(format!(" {DIM}STALE{RST}  {BAD}{B}{}{RST}", parts.join("  ")));
        }
    } else {
        out.extend(snap_absent_banner(cols, run_dir, mismatch_alt));
    }

    out
}

/// `slots_line` — live/ceiling/free dwarf slots. Fixed like the tokens rows so a long MAIL
/// section cannot push it off a short pane.
pub fn slots_line(snap: &Snapshot) -> String {
    let free = snap.q("SP_SLOTS_FREE");
    let col = match free {
        "?" => format!("{BAD}{B}"),
        "0" => WARN.to_string(),
        _ => OK.to_string(),
    };
    let pending = match snap.get("SP_SLOTS_PENDING").filter(|p| !p.is_empty()) {
        Some(p) => {
            let waits = snap.get("SP_SLOTS_WAITS").filter(|w| !w.is_empty()).map(|w| format!(", waiting for {w}")).unwrap_or_default();
            format!("  {WARN}config {p} pending{waits}{RST}")
        }
        None => String::new(),
    };
    let unconfirmed = match snap.get("SP_SLOTS_UNCONFIRMED").map(|u| u.trim()) {
        Some("1") => format!("  {WARN}config file values; scheduler not answering{RST}"),
        _ => String::new(),
    };
    let directed = match snap.get("SP_SLOTS_DIRECTED").map(|d| d.trim()) {
        Some("0") | Some("") | None => String::new(),
        Some(d) => format!("  {DIM}({d} directed){RST}"),
    };
    format!(
        " {DIM}SLOTS{RST}   {B}{}/{}{RST}  {col}{free} free{RST}{pending}{unconfirmed}{directed}",
        snap.q("SP_SLOTS_LIVE"),
        snap.q("SP_SLOTS_CEILING"),
    )
}

/// `bound_line` — each resource class with a limit, as the scheduler decided it on its last
/// pass. Absent when no class has a limit.
pub fn bound_line(snap: &Snapshot) -> Option<String> {
    let raw = snap.get("SP_BOUND").map(str::trim).filter(|b| !b.is_empty())?;
    let body = if raw == "?" {
        format!("{BAD}{B}?{RST} \u{2014} the scheduler did not answer")
    } else {
        raw.split(';')
            .map(|rec| {
                let f: Vec<&str> = rec.split_whitespace().collect();
                match f.as_slice() {
                    [class, held, limit, waiting, over] if *over == "1" => format!("{WARN}{class} {held} of {limit} held, {waiting} waiting, no backfill{RST}"),
                    [class, held, limit, waiting, _] => format!("{class} {held} of {limit} held, {waiting} waiting"),
                    _ => format!("{BAD}{B}?{RST}"),
                }
            })
            .collect::<Vec<_>>()
            .join("  \u{b7}  ")
    };
    Some(format!(" {DIM}BOUND{RST}   {body}"))
}

/// `tokens_section` — the account's spend, split by half. `spark_*` are pre-rendered
/// sparkline strings (the original shells to `python3`; this crate does not draw them from
/// raw history here — see `../DESIGN.md` Decisions).
pub struct TokensExtra<'a> {
    pub renderer_rev: &'a str,
    pub collector_rev: &'a str,
    pub tok_win_spark: &'a str,
}

pub(crate) const RATELIM_STALE_SECS: i64 = 900;

pub fn tokens_section(snap: &Snapshot, cols: i64, extra: &TokensExtra) -> Vec<String> {
    let mut out = Vec::new();
    out.push(format!(
         " {DIM}TOKENS/{}h{RST}  {B}{}{RST} billed  {ACC}{}{RST}",
        snap.q("SP_TOK_WINDOW_H"),
        tok(snap.q("SP_TOK_WIN")),
        extra.tok_win_spark,
    ));
    for (prefix, label) in [("DWARF", "dwarves"), ("ARC", "archivist"), ("SESS", "session")] {
        let w = snap.q(&format!("SP_TOK_{prefix}_WIN"));
        let t = snap.q(&format!("SP_TOK_{prefix}_TURNS"));
        let c = snap.q(&format!("SP_TOK_{prefix}_CTX"));
        if w == "?" && !extra.collector_rev.is_empty() && extra.collector_rev != extra.renderer_rev {
            out.push(format!("        {DIM}{label:<8}{RST} {DIM}coll {}{RST}", extra.collector_rev));
        } else {
            let tail = fit(&format!("{t}t \u{b7} {} ctx/turn", tok(c)), cols - 22);
            out.push(format!(
                "        {DIM}{label:<8}{RST} {:<4} {DIM}{tail}{RST}",
                pct(w, snap.q("SP_TOK_WIN"))
            ));
        }
    }

    out.extend(win_lines(snap, cols));
    out
}

/// One account's windows as the pane shows them.
struct Win {
    p5: String,
    p7: String,
    dur5: String,
    dur7: String,
    eta5: String,
    eta7: String,
    age: String,
    c5: &'static str,
    c7: &'static str,
}

fn win_of(snap: &Snapshot, key: &str) -> Win {
    let cage = snap.q(&format!("{key}_AGE"));
    let stale = cage.parse::<i64>().map_or(true, |v| v >= RATELIM_STALE_SECS);
    let live = |k: &str| if stale { "?" } else { snap.q(&format!("{key}_{k}")) };
    let band = |p: &str| -> &'static str {
        match p.parse::<i64>() {
            Ok(v) if v >= 90 => "\x1b[31m\x1b[1m",
            Ok(v) if v >= 70 => WARN,
            _ => OK,
        }
    };
    let eta_sfx = |e: &str| -> String {
        match e {
            "-" | "?" | "" => String::new(),
            "0" => format!(" {BAD}{B}FULL{RST}"),
            s if s.bytes().all(|b| b.is_ascii_digit()) => {
                let secs: i64 = s.parse().unwrap_or(0);
                format!(" {DIM}\u{2192}full {}{RST}", dur_m(&(secs / 60).to_string()))
            }
            _ => String::new(),
        }
    };
    let (p5, p7) = (live("5H_PCT"), live("7D_PCT"));
    Win {
        p5: p5.to_string(),
        p7: p7.to_string(),
        dur5: dur_m(live("5H_MIN")),
        dur7: dur_m(live("7D_MIN")),
        eta5: eta_sfx(live("5H_ETA")),
        eta7: eta_sfx(live("7D_ETA")),
        age: match cage.parse::<i64>() {
            Ok(v) if v >= RATELIM_STALE_SECS => format!(" {DIM}({}m ago){RST}", v / 60),
            _ => String::new(),
        },
        c5: band(p5),
        c7: band(p7),
    }
}

/// A percentage, or the dim dash of a window the account's events do not report.
fn win_pct(p: &str, color: &str) -> String {
    if p == "-" {
        return format!("{DIM}\u{2013}{RST}");
    }
    format!("{color}{p}{}{RST}", if p == "?" { "" } else { "%" })
}

fn win_reset(p: &str, dur: &str) -> String {
    if p == "-" { String::new() } else { format!("  {DIM}reset {dur}{RST}") }
}

fn win_lines(snap: &Snapshot, cols: i64) -> Vec<String> {
    let accounts = snap.q("SP_RATELIM_N").parse::<usize>().unwrap_or(1);
    if accounts <= 1 {
        let w = win_of(snap, "SP_RATELIM");
        return vec![
            format!(" {DIM}WIN{RST}    5h {}{}{}{}", win_pct(&w.p5, w.c5), win_reset(&w.p5, &w.dur5), w.eta5, w.age),
            format!("        7d {}{}{}", win_pct(&w.p7, w.c7), win_reset(&w.p7, &w.dur7), w.eta7),
        ];
    }
    let names: Vec<&str> = (0..accounts).map(|i| snap.q(&format!("SP_RATELIM{i}_ACCT"))).collect();
    let width = names.iter().map(|n| n.chars().count()).max().unwrap_or(0);
    names
        .iter()
        .enumerate()
        .map(|(i, name)| {
            let w = win_of(snap, &format!("SP_RATELIM{i}"));
            let head = format!(" {DIM}WIN{RST}  {name:<width$}  5h {}  7d {}", win_pct(&w.p5, w.c5), win_pct(&w.p7, w.c7));
            let (reset, eta, age) = (win_reset(&w.p7, &w.dur7), w.eta7, w.age);
            let room = (cols.max(0) as usize).saturating_sub(visible_len(&head));
            let age = if visible_len(&age) <= room { age } else { String::new() };
            let room = room.saturating_sub(visible_len(&age));
            let reset = if visible_len(&reset) <= room { reset } else { String::new() };
            let room = room.saturating_sub(visible_len(&reset));
            let eta = if visible_len(&eta) <= room { eta } else { String::new() };
            format!("{head}{reset}{eta}{age}")
        })
        .collect()
}

fn unread_row(label: &str, what: &str) -> String {
    format!(" {DIM}{label:<6}{RST} {BAD}{B}?{RST} {DIM}{what}{RST}")
}

/// One dwarf as NOW reads it from the snapshot: the single source for the pane's rows and
/// Loom's Dwarves page.
#[derive(Debug, Clone)]
pub struct DwarfRow {
    pub name: String,
    pub faith: String,
    pub model: String,
    pub bead: String,
    pub title: String,
    pub priority: String,
    pub repo: String,
    pub phase: String,
    pub minutes: String,
    pub turns: String,
    pub ctx: String,
    pub files: String,
    pub lease: String,
    pub quiet: String,
    pub act: String,
    pub said: String,
    /// Trace moments, oldest first.
    pub trail: Vec<String>,
}

pub fn dwarf_row(snap: &Snapshot, i: usize, working: &[(String, String)]) -> DwarfRow {
    let g = |k: &str| snap.q(&format!("SP_DWARF{i}_{k}")).to_string();
    let o = |k: &str| snap.get(&format!("SP_DWARF{i}_{k}")).unwrap_or("").to_string();
    let md = g("MODEL");
    let fm = g("RUNE_MODEL");
    let mut model = model_short(&md);
    if md != "?" && md != "-" && fm != "?" && fm != "-" && md != fm {
        model = format!("{model} \u{26a0}{}", model_short(&fm));
    }
    if o("MODEL_OVERRIDE") == "1" {
        model.push_str(" (toml)");
    }
    let bead = g("BEAD");
    let phase = working.iter().find(|(b, _)| *b == bead).map_or("?", |(_, p)| p.as_str()).to_string();
    let mut trail = Vec::new();
    while !o(&format!("ACT{}", trail.len())).is_empty() {
        trail.push(o(&format!("ACT{}", trail.len())));
    }
    DwarfRow {
        name: g("NAME"),
        faith: g("RUNE"),
        model,
        bead,
        title: o("TITLE"),
        priority: g("PRI"),
        repo: g("PARTITION"),
        phase,
        minutes: g("MIN"),
        turns: g("TURNS"),
        ctx: g("CTX"),
        files: g("FILES"),
        lease: g("LEASE"),
        quiet: g("QUIET"),
        act: o("ACT"),
        said: o("SAID"),
        trail,
    }
}

/// Every dwarf in the snapshot, in the order NOW draws them.
pub fn dwarf_rows(snap: &Snapshot, working: &[(String, String)]) -> Vec<DwarfRow> {
    let n: usize = snap.get("SP_DWARF_N").and_then(|v| v.parse().ok()).unwrap_or(0);
    (0..n).map(|i| dwarf_row(snap, i, working)).collect()
}

/// One dwarf's four rows for `now_section`. `lease` is `?` or minutes. Trailing moments
/// (`SP_DWARF{i}_ACT{j}`) are rendered newest-last when present; otherwise the single
/// `SP_DWARF{i}_ACT` plus `SP_DWARF{i}_SAID` fall back to the original single-line shape.
fn now_dwarf_rows(snap: &Snapshot, cols: i64, i: usize, is_first: bool, trace_lines: i64, working: &[(String, String)]) -> Vec<String> {
    let r = dwarf_row(snap, i, working);
    let (nm, fy, bd, mn, ac, ti, pr, pa, tn, cx, fl, qt, sd, lease, phase, model_disp) =
        (r.name, r.faith, r.bead, r.minutes, r.act, r.title, r.priority, r.repo, r.turns, r.ctx, r.files, r.quiet, r.said, r.lease, r.phase, r.model);

    let mut out = Vec::new();
    let label = if is_first { "NOW" } else { "   " };
    let tail = fit(
        &format!("the {fy} on {model_disp} \u{b7} {phase} \u{b7} {mn}m \u{b7} {tn} turns \u{b7} ctx {} \u{b7} {fl} files", tok(&cx)),
        cols - 9 - nm.chars().count() as i64,
    );
    out.push(format!("{DIM}{label}{RST}    {OK}{B}{nm}{RST} {DIM}{tail}{RST}"));

    let (lease_disp, lease_col) = if lease == "?" {
        ("?".to_string(), DIM)
    } else {
        let l: i64 = lease.parse().unwrap_or(-1);
        if l < 3 {
            (format!("{lease}m"), "\x1b[31m\x1b[1m")
        } else if l < 5 {
            (format!("{lease}m"), WARN)
        } else {
            (format!("{lease}m"), DIM)
        }
    };
    let pw = pa.chars().count().max(8) as i64;
    let bd_w = (bd.chars().count() as i64).max(14);
    let tail2 = fit(if ti.is_empty() { "?" } else { &ti }, cols - 13 - pw - bd_w - 1 - lease_disp.chars().count() as i64);
    out.push(format!(
        "        {}P{pr}{RST} {DIM}{pa:<pw$}{RST} {ACC}{bd:<14}{RST} {DIM}{tail2}{RST} {lease_col}{lease_disp}{RST}",
        pri_colour(&format!("P{pr}")),
        pw = pw as usize,
    ));

    let (qs, qcol) = if qt == "?" || qt == "-" {
        (format!("quiet {qt}"), "\x1b[31m\x1b[1m")
    } else {
        let q: i64 = qt.parse().unwrap_or(0);
        let s = if q < 120 { format!("quiet {q}s") } else { format!("quiet {}m", q / 60) };
        let c = if q >= 1200 { "\x1b[31m\x1b[1m" } else if q >= 300 { WARN } else { DIM };
        (s, c)
    };

    let mut trail_have = 0i64;
    if trace_lines > 0 {
        loop {
            if snap.get(&format!("SP_DWARF{i}_ACT{trail_have}")).unwrap_or("").is_empty() {
                break;
            }
            trail_have += 1;
        }
    }
    let trail_n = trail_have.min(trace_lines.max(0));

    if trail_n > 0 {
        let start = trail_have - trail_n;
        for j in start..trail_have {
            let line = snap.get(&format!("SP_DWARF{i}_ACT{j}")).unwrap_or("").to_string();
            if j == trail_have - 1 {
                let aw = (cols - 12 - qs.chars().count() as i64).max(2);
                let f = fit(if line.is_empty() { "-" } else { &line }, aw);
                let pad = (cols - 10 - f.chars().count() as i64 - qs.chars().count() as i64).max(1) as usize;
                out.push(format!("        {RST}\u{21b3} {f}{RST}{:pad$}{qcol}{qs}{RST}", "", pad = pad));
            } else {
                let f = fit(&line, cols - 12);
                out.push(format!("        {DIM}\u{21b3} {f}{RST}"));
            }
        }
    } else {
        let aw = (cols - 12 - qs.chars().count() as i64).max(2);
        let f = fit(if ac.is_empty() { "-" } else { &ac }, aw);
        let pad = (cols - 10 - f.chars().count() as i64 - qs.chars().count() as i64).max(1) as usize;
        out.push(format!("        {DIM}\u{21b3} {f}{RST}{:pad$}{qcol}{qs}{RST}", "", pad = pad));
        if !matches!(sd.as_str(), "" | "-" | "?") {
            let f = fit(&sd, cols - 12);
            out.push(format!("        {DIM}\u{201c} {f} \u{201d}{RST}"));
        }
    }
    out
}

/// NOW reads the WORKING rows of the lifecycle store (`(bead, phase)`; `None` when the store
/// cannot answer). The snapshot only adds the detail a row does not carry.
pub fn now_section(snap: &Snapshot, cols: i64, working: Option<&[(String, String)]>, trace_lines: i64) -> Vec<String> {
    let live_dwarf_n = working.map_or(-1, |w| w.len() as i64);
    let rows = working.unwrap_or(&[]);
    let snap_n_raw = snap.get("SP_DWARF_N");
    if snap_n_raw.is_none() || snap_n_raw == Some("?") {
        return if live_dwarf_n > 0 {
            vec![format!(" {DIM}NOW{RST}    {OK}{B}{live_dwarf_n} dwarf(s) live{RST} {DIM}\u{2014} details pending snapshot{RST}")]
        } else if live_dwarf_n == 0 {
            vec![format!(" {DIM}NOW{RST}    {DIM}no dwarf working{RST}")]
        } else {
            vec![unread_row("NOW", "cannot read the dwarf roster")]
        };
    }
    let snap_n: i64 = snap_n_raw.unwrap().parse().unwrap_or(0);
    if snap_n == 0 && live_dwarf_n == 0 {
        return vec![format!(" {DIM}NOW{RST}    {DIM}no dwarf working{RST}")];
    }
    if snap_n == 0 && live_dwarf_n > 0 {
        let phases: Vec<String> = rows.iter().map(|(b, p)| format!("{b} {p}")).collect();
        return vec![format!(" {DIM}NOW{RST}    {OK}{B}{live_dwarf_n} dwarf(s) live{RST} {DIM}\u{2014} {}{RST}", phases.join(", "))];
    }
    let mut out = Vec::new();
    for i in 0..snap_n as usize {
        out.extend(now_dwarf_rows(snap, cols, i, i == 0, trace_lines, rows));
    }
    let extra = live_dwarf_n - snap_n;
    if extra > 0 {
        let shown: Vec<&str> = (0..snap_n as usize).filter_map(|i| snap.get(&format!("SP_DWARF{i}_BEAD"))).collect();
        let rest: Vec<String> = rows.iter().filter(|(b, _)| !shown.contains(&b.as_str())).map(|(b, p)| format!("{b} {p}")).collect();
        out.push(format!("        {DIM}+{extra} more dwarf(s) live \u{2014} not yet in snapshot: {}{RST}", rest.join(", ")));
    }
    out
}

pub const REPO_TAG_W: usize = 8;

fn repo_cell(repo: &str) -> String {
    let t: String = repo.chars().take(REPO_TAG_W).collect();
    format!("{ACC}{t:<w$}{RST}", w = REPO_TAG_W)
}

fn next_row(cols: i64, raw: &str, repo: &str) -> String {
    let mut it = raw.splitn(4, ' ');
    let pri = it.next().unwrap_or("");
    let part = it.next().unwrap_or("");
    let id = it.next().unwrap_or("");
    let rest = it.next().unwrap_or("");
    let pw = (part.chars().count() as i64).max(8);
    let id_w = (id.chars().count() as i64).max(14);
    let f = fit(rest, cols - 11 - REPO_TAG_W as i64 - 1 - pri.chars().count() as i64 - pw - id_w);
    format!(
        "        {}{pri}{RST} {DIM}{part:<pw$}{RST} {ACC}{id:<14}{RST} {} {DIM}{f}{RST}",
        pri_colour(pri),
        repo_cell(repo),
        pw = pw as usize,
    )
}

pub fn next_section(snap: &Snapshot, cols: i64) -> Vec<String> {
    let n_raw = snap.get("SP_NEXT_N");
    if n_raw.is_none() || n_raw == Some("?") {
        return vec![unread_row("NEXT", "cannot read the ready queue")];
    }
    let n: i64 = n_raw.unwrap().parse().unwrap_or(0);
    let reach = snap.q("SP_REACHABLE");
    let strand = snap.q("SP_STRANDED");
    let mut count_line = format!("{n} ready \u{b7} {reach} reachable");
    if strand != "?" && strand != "0" {
        count_line = format!("{count_line} \u{b7} {strand} stranded");
    }
    let mut out = Vec::new();
    if n == 0 {
        out.push(format!(" {DIM}NEXT{RST}   {B}{count_line}{RST} {DIM}\u{2014} nothing to claim{RST}"));
        return out;
    }
    out.push(format!(" {DIM}NEXT{RST}   {B}{count_line}{RST} {DIM}\u{2014} across all partitions:{RST}"));
    for i in 0..MAX_NEXT_ROWS {
        let Some(raw) = snap.get(&format!("SP_NEXT{i}")).filter(|s| !s.is_empty()) else { break };
        out.push(next_row(cols, raw, snap.get(&format!("SP_NEXT{i}_REPO")).unwrap_or("")));
    }
    out
}

fn queue_row(cols: i64, raw: &str) -> String {
    let mut it = raw.splitn(3, ' ');
    let pri = it.next().unwrap_or("");
    let id = it.next().unwrap_or("");
    let rest = it.next().unwrap_or("");
    let id_w = (id.chars().count() as i64).max(14);
    let f = fit(rest, cols - 10 - pri.chars().count() as i64 - id_w);
    format!("        {}{pri}{RST} {ACC}{id:<14}{RST} {DIM}{f}{RST}", pri_colour(pri))
}

pub fn queue_section(snap: &Snapshot, cols: i64) -> Vec<String> {
    let bpr = snap.get("SP_QUEUE_BATCH_PR").unwrap_or("0");
    let bn = snap.q("SP_QUEUE_BATCH_N");
    let nn = snap.get("SP_QUEUE_NEXT_N").unwrap_or("0");
    let uln = snap
        .get("SP_STRANDED_N")
        .or_else(|| snap.get("SP_UNLANDED_N"))
        .unwrap_or("0");
    let nm = snap.get("SP_QUEUE_NEXT_MAX").unwrap_or("0");
    let fn_certify = snap.q("SP_FUNNEL_CERTIFY_N");
    let fn_certify_age = snap.get("SP_FUNNEL_CERTIFY_AGE").unwrap_or("");
    let fn_red = snap.q("SP_FUNNEL_RED_N");
    let fn_red_age = snap.get("SP_FUNNEL_RED_AGE").unwrap_or("");
    let fn_red_to = snap.get("SP_FUNNEL_RED_TIMEOUT").unwrap_or("0");
    let fn_red_rb = snap.get("SP_FUNNEL_RED_REBASE").unwrap_or("0");
    let fn_red_gt = snap.get("SP_FUNNEL_RED_GATE").unwrap_or("0");
    let fn_red_cf = snap.get("SP_FUNNEL_RED_CONFLICT").unwrap_or("0");
    let fn_done_age = snap.get("SP_FUNNEL_DONE_AGE").unwrap_or("");

    if snap.get("SP_QUEUE_DEPTH").unwrap_or("?") == "?"
        && bpr == "0"
        && nn == "0"
        && uln == "0"
        && fn_certify == "?"
        && fn_red == "?"
    {
        return vec![unread_row("QUEUE", "cannot read the queue")];
    }

    let mut out = Vec::new();
    let mut hdr_done = false;
    // Rows built with a trailing "continuation" marker so multiple `printf`-without-newline
    // calls in the original become one pushed string each here; `append` continues the most
    // recently pushed line instead of starting a new one. Free functions (not closures) so
    // each call site can pass fresh `&mut` borrows instead of holding them for the whole
    // section's lifetime.
    fn hdr(hdr_done: &mut bool, out: &mut Vec<String>) {
        if !*hdr_done {
            out.push(format!(" {DIM}QUEUE{RST}  "));
            *hdr_done = true;
        } else {
            out.push("        ".to_string());
        }
    }
    fn append(out: &mut [String], s: &str) {
        if let Some(last) = out.last_mut() {
            last.push_str(s);
        }
    }

    if uln != "0" || uln == "?" {
        hdr(&mut hdr_done, &mut out);
        if uln == "?" {
            append(&mut out, &format!("{WARN}done  ?{RST}"));
        } else {
            append(&mut out, &format!("done  {uln}"));
            if !fn_done_age.is_empty() {
                append(&mut out, &format!("  oldest {fn_done_age}"));
            }
        }
    }
    if fn_certify != "0" || fn_certify == "?" {
        hdr(&mut hdr_done, &mut out);
        if fn_certify == "?" {
            append(&mut out, &format!("{WARN}certify  ?{RST}"));
        } else {
            append(&mut out, &format!("certify  {fn_certify}"));
            if !fn_certify_age.is_empty() {
                append(&mut out, &format!("  {fn_certify_age}"));
            }
        }
    }
    if fn_red != "0" || fn_red == "?" {
        hdr(&mut hdr_done, &mut out);
        if fn_red == "?" {
            append(&mut out, &format!("{WARN}red  ?{RST}"));
        } else {
            append(&mut out, &format!("{WARN}red  {fn_red}{RST}"));
            let mut br = Vec::new();
            if fn_red_to != "0" {
                br.push(format!("{fn_red_to} timeout"));
            }
            if fn_red_rb != "0" {
                br.push(format!("{fn_red_rb} no-rebase"));
            }
            if fn_red_gt != "0" {
                br.push(format!("{fn_red_gt} gate"));
            }
            if fn_red_cf != "0" {
                br.push(format!("{fn_red_cf} conflict"));
            }
            if !br.is_empty() {
                append(&mut out, &format!("  {DIM}{}{RST}", br.join(" \u{b7} ")));
            }
            if !fn_red_age.is_empty() {
                append(&mut out, &format!("  oldest {fn_red_age}"));
            }
        }
    }

    if bpr != "0" && bpr != "?" {
        hdr(&mut hdr_done, &mut out);
        append(&mut out, &format!("{B}batch #{bpr}{RST} {DIM}({bn} member(s)){RST}"));
        for i in 0..MAX_SECTION_ROWS {
            let Some(raw) = snap.get(&format!("SP_QUEUE_BATCH{i}")).filter(|s| !s.is_empty()) else { break };
            out.push(queue_row(cols, raw));
        }
    }
    if nn != "0" && nn != "?" {
        if bpr != "0" && bpr != "?" {
            out.push(format!("        {DIM}next \u{2192}{RST}"));
        } else {
            hdr(&mut hdr_done, &mut out);
            append(&mut out, &format!("{B}{nn} certified{RST}"));
        }
        for (shown, i) in (0..MAX_SECTION_ROWS).enumerate() {
            let Some(raw) = snap.get(&format!("SP_QUEUE_NEXT{i}")).filter(|s| !s.is_empty()) else { break };
            if nm != "0" && shown as i64 == nm.parse().unwrap_or(-1) {
                out.push(format!("        {DIM}\u{b7} \u{b7} \u{b7}{RST}"));
            }
            out.push(queue_row(cols, raw));
        }
    }
    if !hdr_done {
        hdr(&mut hdr_done, &mut out);
        append(&mut out, &format!("{DIM}nothing queued{RST}"));
    }

    let ej = snap.get("SP_QUEUE_EJECTED").unwrap_or("0");
    let mut footer = String::new();
    if ej != "0" && ej != "?" {
        footer = format!("{ej} ejected");
    }
    if !footer.is_empty() {
        out.push(format!("        {WARN}{footer}{RST}"));
    }
    out.extend(testreg_rows(snap, cols));
    out
}

const TESTREG_ROWS: i64 = 10;

fn testreg_rows(snap: &Snapshot, cols: i64) -> Vec<String> {
    if snap.get("SP_TESTREG") == Some("unread") {
        return vec![unread_row("TESTS", "cannot read the test registry")];
    }
    let n: i64 = snap.get("SP_TESTREG_N").and_then(|v| v.parse().ok()).unwrap_or(0);
    let more = if n > TESTREG_ROWS { format!(" +{} more", n - TESTREG_ROWS) } else { String::new() };
    (0..n.min(TESTREG_ROWS))
        .map(|i| {
            let f = |k: &str| snap.get(&format!("SP_TESTREG{i}_{k}")).unwrap_or("").to_string();
            let until = f("UNTIL").parse().map(utc_month_day_hm).unwrap_or_else(|_| "?".to_string());
            let state = f("STATE");
            let tail = if i == n.min(TESTREG_ROWS) - 1 { more.as_str() } else { "" };
            let w = cols - 8 - state.chars().count() as i64 - 1 - tail.chars().count() as i64;
            format!("        {WARN}{state}{RST} {}{DIM}{tail}{RST}", fit(&format!("{} {} until {until}", f("TEST"), f("BEAD")), w))
        })
        .collect()
}

/// `MM-DD HH:MM` in UTC for an epoch, by the days-to-civil-date arithmetic (no date crate here).
fn utc_month_day_hm(epoch: i64) -> String {
    let (days, secs) = (epoch.div_euclid(86_400), epoch.rem_euclid(86_400));
    let z = days + 719_468;
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    format!("{month:02}-{day:02} {:02}:{:02}", secs / 3600, secs % 3600 / 60)
}

/// `recent_row`/`inflow_row` share a shape: `<age> <word> <word> <id-or-prose> <rest...>`,
/// parsed into fixed leading fields then a variable tail, printed in the SAME left-to-right
/// order (time, state, persona/kind, bead, description) so the two sections read as one
/// column. A row that cannot be parsed is printed as-is, still cut to the pane.
pub fn recent_row(cols: i64, raw: &str, pad: i64, repo: &str) -> String {
    let re = regex::Regex::new(r"^([0-9]+[smhd])\s+(\S+)\s+(\S+)\s+(\S+)\s*(.*)$").unwrap();
    let Some(caps) = re.captures(raw) else {
        return format!("{DIM}{}{RST}", fit(raw, cols - pad));
    };
    let age = &caps[1];
    let actor = &caps[2];
    let verb = &caps[3];
    let id = &caps[4];
    let rest_cap = &caps[5];

    let aw = (age.chars().count() as i64).max(4);
    let vw = (verb.chars().count() as i64).max(9);
    let pw = (actor.chars().count() as i64).max(8);

    let id_re = regex::Regex::new(r"(^|/)sp-[A-Za-z0-9._-]+$").unwrap();
    if !id_re.is_match(id) {
        let rest = if rest_cap.is_empty() { id.to_string() } else { format!("{id} {rest_cap}") };
        let f = fit(&rest, cols - pad - aw - vw - pw - 3);
        return format!(
            "{DIM}{age:<aw$}{RST} {}{verb:<vw$}{RST} {}{actor:<pw$}{RST} {DIM}{f}{RST}",
            verb_colour(verb),
            part_colour(actor),
            aw = aw as usize,
            vw = vw as usize,
            pw = pw as usize,
        );
    }
    let id_w = (id.chars().count() as i64).max(14);
    let f = fit(rest_cap, cols - pad - aw - vw - pw - id_w - 4 - REPO_TAG_W as i64 - 1);
    format!(
        "{DIM}{age:<aw$}{RST} {}{verb:<vw$}{RST} {}{actor:<pw$}{RST} {ACC}{id:<14}{RST} {} {DIM}{f}{RST}",
        verb_colour(verb),
        part_colour(actor),
        repo_cell(repo),
        aw = aw as usize,
        vw = vw as usize,
        pw = pw as usize,
    )
}

pub fn recent_section(snap: &Snapshot, cols: i64, snap_exists: bool) -> Vec<String> {
    let Some(ev0) = snap.get("SP_EVENT0").filter(|s| !s.is_empty()) else {
        return if snap_exists {
            vec![format!(" {DIM}RECENT{RST} {DIM}nothing in the window{RST}")]
        } else {
            vec![unread_row("RECENT", "no snapshot to read")]
        };
    };
    let mut out = vec![format!(" {DIM}RECENT{RST} {}", recent_row(cols, ev0, 8, snap.get("SP_EVENT0_REPO").unwrap_or("")))];
    for i in 1..MAX_RECENT_ROWS {
        let Some(ev) = snap.get(&format!("SP_EVENT{i}")).filter(|s| !s.is_empty()) else { break };
        out.push(format!("        {}", recent_row(cols, ev, 8, snap.get(&format!("SP_EVENT{i}_REPO")).unwrap_or(""))));
    }
    out
}

fn inflow_row(cols: i64, raw: &str, repo: &str) -> String {
    let re = regex::Regex::new(r"^([0-9]+[smhd])\s+(\S+)\s+(P\S+)\s+(\S+)\s*(.*)$").unwrap();
    let Some(caps) = re.captures(raw) else {
        return format!("        {DIM}{}{RST}", fit(raw, cols - 8));
    };
    let age = &caps[1];
    let kind = &caps[2];
    let pri = &caps[3];
    let id = &caps[4];
    let rest = &caps[5];
    let aw = (age.chars().count() as i64).max(4);
    let kw = (kind.chars().count() as i64).max(8);
    let id_w = (id.chars().count() as i64).max(14);
    let f = fit(rest, cols - 12 - REPO_TAG_W as i64 - 1 - aw - kw - pri.chars().count() as i64 - id_w);
    format!(
        "        {DIM}{age:<aw$}{RST} {}{kind:<kw$}{RST} {}{pri}{RST} {ACC}{id:<14}{RST} {} {DIM}{f}{RST}",
        kind_colour(kind),
        pri_colour(pri),
        repo_cell(repo),
        aw = aw as usize,
        kw = kw as usize,
    )
}

pub fn inflow_section(snap: &Snapshot, cols: i64) -> Vec<String> {
    let n_raw = snap.get("SP_INFLOW_N");
    if n_raw.is_none() || n_raw == Some("?") {
        return vec![unread_row("INFLOW", "cannot read what is being cut")];
    }
    let kcol = if snap.get("SP_INFLOW_DEFECT").unwrap_or("0") == "0" { DIM } else { WARN };
    let mut out = vec![format!(
         " {DIM}INFLOW{RST} {B}{}{RST} {DIM}new/{}m{RST}  {kcol}{}{RST}",
        n_raw.unwrap(),
        snap.q("SP_INFLOW_WIN"),
        snap.get("SP_INFLOW_KINDS").filter(|s| !s.is_empty()).unwrap_or("-"),
    )];
    for i in 0..MAX_INFLOW_ROWS {
        let Some(raw) = snap.get(&format!("SP_INFLOW{i}")).filter(|s| !s.is_empty()) else { break };
        out.push(inflow_row(cols, raw, snap.get(&format!("SP_INFLOW{i}_REPO")).unwrap_or("")));
    }
    out
}

pub fn ci_section(snap: &Snapshot, cols: i64) -> Vec<String> {
    let n_raw = snap.get("SP_AWAITING_N");
    if n_raw.is_none() || n_raw == Some("?") {
        return vec![unread_row("CI", "cannot read what is parked on CI")];
    }
    let n: i64 = n_raw.unwrap().parse().unwrap_or(-1);
    let stuck: i64 = snap.get("SP_AWAITING_STUCK").unwrap_or("0").parse().unwrap_or(-1);
    if n == 0 && stuck == 0 {
        return vec![format!(" {DIM}CI{RST}     {DIM}nothing parked on CI{RST}")];
    }
    let age_disp = snap.get("SP_AWAITING_AGE").unwrap_or("");
    let ci_col = if age_disp.ends_with('h') || age_disp.ends_with('d') { WARN } else { DIM };
    let stuck_raw = snap.get("SP_AWAITING_STUCK").unwrap_or("0");
    let stuck_txt = if stuck_raw != "0" {
        format!(
            "   {WARN}{stuck_raw} parked with no run to wait for{RST} {DIM}({}){RST}",
            snap.get("SP_AWAITING_STUCK_ID").unwrap_or("?")
        )
    } else {
        String::new()
    };
    let mut out = vec![format!(
         " {DIM}CI{RST}     {B}{}{RST} bead(s) waiting on a run   {DIM}oldest{RST} {} {ci_col}{}{RST}{stuck_txt}",
        n_raw.unwrap(),
        snap.get("SP_AWAITING_OLDEST").unwrap_or("?"),
        if age_disp.is_empty() { "?".to_string() } else { age_disp.to_string() },
    )];
    for i in 0..MAX_SECTION_ROWS {
        let Some(row) = snap.get(&format!("SP_AWAITING{i}")).filter(|s| !s.is_empty()) else { break };
        out.push(format!("        {DIM}{}{RST}", fit(row, cols - 8)));
    }
    out
}

/// `flow_lines` — the reconciler time series' two headlines. A headline the collector could
/// not read renders `?` in the bad colour; it is never a zero.
pub fn flow_lines(snap: &Snapshot) -> Vec<String> {
    let row = |label: &str, key: &str| {
        let v = snap.get(key).filter(|s| !s.is_empty()).unwrap_or("?");
        let col = if v == "?" { BAD } else { "" };
        format!(" {DIM}{label}{RST} {col}{v}{}", if col.is_empty() { "" } else { RST })
    };
    vec![row("WHERE ", "SP_TSD_WHERE"), row("REWORK", "SP_TSD_REWORK"), row("TESTS ", "SP_TSD_TESTS")]
}

/// `standing_lines` — the fixed-height figures: ATTN, SEND, BEADS, LAND, LOCK, GATE,
/// BOX, MAIL, OPS. Always emitted in full; never part of the elastic share.
fn pools_row(snap: &Snapshot) -> String {
    let seg = |pool: &str| {
        let p = pool.to_uppercase();
        let g = |k: &str| snap.q(&format!("SP_ADM_{p}_{k}")).to_string();
        let (held, size, waiting, oldest) = (g("HELD"), g("SIZE"), g("WAITING"), g("OLDEST"));
        let col = match waiting.as_str() {
            "0" => DIM,
            "?" => BAD,
            _ => WARN,
        };
        let wait = if waiting == "0" { String::new() } else { format!(" {col}{waiting} waiting {oldest}s{RST}") };
        format!("{pool} {B}{held}/{size}{RST}{wait}")
    };
    format!(" {DIM}POOLS{RST}  {}", ["test", "gate", "cold"].map(seg).join(" \u{b7} "))
}

pub fn standing_lines(snap: &Snapshot, cols: i64) -> Vec<String> {
    let mut out = Vec::new();

    let fail = snap.get("SP_SENT_FAILED").unwrap_or("0");
    let fail_col = if fail != "0" {
        let age_m: i64 = snap.get("SP_SENT_FAILED_AGE_M").unwrap_or("?").parse().unwrap_or(-1);
        if age_m >= 60 { DIM } else { "\x1b[31m\x1b[1m" }
    } else {
        OK
    };
    out.push(format!(" {DIM}ATTN{RST}   {DIM}waiting on you{RST} {B}{}{RST}", snap.q("SP_WAITING")));

    let unadopted = snap.get("SP_UNADOPTED").unwrap_or("0");
    let unadopt_seg = if unadopted != "0" {
        format!(" \u{b7} {WARN}{unadopted} unadopted{RST}")
    } else {
        String::new()
    };
    let branch_done = snap.get("SP_BRANCH_DONE").unwrap_or("0");
    let bd_col = if branch_done == "0" { DIM } else { WARN };
    let age_col = match snap.get("SP_UNSENT_OLDEST_H") {
        Some("?") | None => DIM,
        Some(v) => if v.parse::<i64>().unwrap_or(0) >= 24 { WARN } else { DIM },
    };
    out.push(format!(
         " {DIM}SEND{RST}   {B}{} branches unsent{RST} \u{b7} {bd_col}{} awaiting rites{RST} \u{b7} {DIM}oldest {}h{RST}{unadopt_seg}",
        snap.q("SP_UNSENT"),
        snap.get("SP_BRANCH_DONE").unwrap_or("?"),
        snap.q("SP_UNSENT_OLDEST_H"),
    ));
    let _ = age_col;
    let fiend_age_sfx = if fail != "0" {
        match snap.get("SP_SENT_FAILED_AGE_M") {
            Some("?") | None => format!(" {DIM}(last: ?){RST}"),
            Some(m) => format!(" {DIM}(last: {m}m ago){RST}"),
        }
    } else {
        String::new()
    };
    out.push(format!(
        "        {fail_col}{fail} fiends{RST} {DIM}\u{2014} unsent work that came back{RST}{fiend_age_sfx}"
    ));

    out.push(pools_row(snap));

    out.push(format!(
         " {DIM}BEADS{RST}  {DIM}24h{RST}  closed {} \u{b7} {DIM}opened{RST} {}",
        snap.q("SP_CLOSED_24H"),
        snap.q("SP_OPENED_24H"),
    ));
    out.push(format!(
        "        {DIM}opened{RST} {}  {DIM}closed{RST} {}",
        snap.q("SP_BEADS_SPARK_OPENED"),
        snap.q("SP_BEADS_SPARK_CLOSED"),
    ));
    out.push(format!(
        "        {DIM}landed{RST} {} in 24h",
        snap.q("SP_LC_LANDED_24H"),
    ));
    out.push(format!(
        "        {DIM}{}{RST}",
        fit(snap.get("SP_CLOSED_KINDS").filter(|s| !s.is_empty()).unwrap_or("-"), cols - 8)
    ));
    let unl = snap.get("SP_UNLANDED_N").unwrap_or("?");
    let unl_col = if unl == "0" { OK } else { "\x1b[31m\x1b[1m" };
    out.push(format!(
        "        {DIM}24h worked{RST} {}:{RST} {} landed \u{b7} {DIM}{}{RST} queued \u{b7} {unl_col}{unl}{RST} done",
        snap.q("SP_CLOSED"),
        snap.q("SP_LANDED"),
        snap.q("SP_QUEUE_DEPTH"),
    ));
    out.push(format!(
        "        {DIM}{}{RST}",
        fit("done = submitted, has branch, not landed", cols - 8)
    ));

    let verdict = snap.get("SP_ACCEPT_VERDICT").unwrap_or("?");
    let acc_col = match verdict {
        "PASS" => OK,
        "FAIL" => "\x1b[31m\x1b[1m",
        _ => WARN,
    };
    let acc_age = match snap.get("SP_ACCEPT_AT") {
        Some(v) if v != "?" => {
            let at: i64 = v.parse().unwrap_or(0);
            age_str(&(now_placeholder() - at).to_string(), 86400)
        }
        _ => "?".to_string(),
    };
    let since = snap.get("SP_ACCEPT_SINCE").unwrap_or("1");
    let since_col = if since == "0" { OK } else { "\x1b[31m\x1b[1m" };
    out.push(format!(
        "        {DIM}accept{RST} {acc_col}{verdict}{RST} {acc_age} \u{b7} {since_col}{}{RST} untested since",
        snap.q("SP_ACCEPT_SINCE"),
    ));
    out.push(format!(
        "        {DIM}{}{RST}",
        fit(snap.get("SP_ACCEPT_TAG").filter(|s| !s.is_empty()).unwrap_or("-"), cols - 8)
    ));

    let land_rc = snap.q("SP_LAND_RC");
    let land_rc_col = match land_rc {
        "0" => OK,
        "?" => "\x1b[31m\x1b[1m",
        _ => WARN,
    };
    let land_age = match snap.get("SP_LAND_AT") {
        Some(v) if v != "?" => (now_placeholder() - v.parse::<i64>().unwrap_or(0)).to_string(),
        _ => "?".to_string(),
    };
    out.push(format!(
         " {DIM}LAND{RST}   {DIM}last{RST} {}  {DIM}rc{RST} {land_rc_col}{land_rc}{RST}  {DIM}branches{RST} {}  {DIM}moved{RST} {}",
        age_str(&land_age, 600),
        snap.q("SP_LAND_BRANCHES"),
        snap.q("SP_LAND_MOVED"),
    ));

    let landprog_n: i64 = snap.get("SP_LANDPROG_N").unwrap_or("0").parse().unwrap_or(0);
    if landprog_n != 0 {
        for li in 0..landprog_n {
            if let Some(lp) = snap.get(&format!("SP_LANDPROG{li}")).filter(|s| !s.is_empty()) {
                out.push(format!("        {DIM}{}{RST}", fit(lp, cols - 10)));
            }
        }
    }

    let graph = format!(
        "open {} \u{b7} ready {} \u{b7} working {} \u{b7} poison {} \u{b7} strand {} (ledger {})",
        snap.q("SP_OPEN"),
        snap.q("SP_READY"),
        snap.q("SP_INPROG"),
        snap.q("SP_POISON"),
        snap.q("SP_STRAND_GHOST"),
        snap.q("SP_STRANDS"),
    );
    let graph_col = if snap.get("SP_POISON").unwrap_or("0") == "0" { DIM } else { WARN };
    out.push(format!("        {graph_col}{}{RST}", fit(&graph, cols - 8)));

    let ll = snap.q("SP_LIVELOCKED");
    let ic = snap.q("SP_INVALID_CLOSED");
    let uf = snap.q("SP_UNFILED_FOLLOW");
    let col_for = |v: &str| match v {
        "0" => DIM,
        "?" => "\x1b[31m\x1b[1m",
        _ => "\x1b[33m\x1b[1m",
    };
    if ll != "0" || ic != "0" || uf != "0" {
        out.push(format!(
             " {DIM}LOCK{RST}   {DIM}livelocked{RST} {}{ll}{RST} \u{b7} {DIM}invalid-closed{RST} {}{ic}{RST} \u{b7} {DIM}unfiled-follow{RST} {}{uf}{RST}",
            col_for(ll), col_for(ic), col_for(uf),
        ));
        let ll_n: i64 = snap.get("SP_LIVELOCK_N").unwrap_or("0").parse().unwrap_or(0);
        for i in 0..ll_n.min(5) {
            if let Some(row) = snap.get(&format!("SP_LIVELOCK{i}")).filter(|s| !s.is_empty()) {
                out.push(format!("        {DIM}  {WARN}{}{RST}", fit(row, cols - 12)));
            }
        }
        let ic_n: i64 = snap.get("SP_INVCLSD_N").unwrap_or("0").parse().unwrap_or(0);
        for i in 0..ic_n.min(5) {
            if let Some(row) = snap.get(&format!("SP_INVCLSD{i}")).filter(|s| !s.is_empty()) {
                out.push(format!("        {DIM}  {WARN}{}{RST}", fit(row, cols - 12)));
            }
        }
        let uf_n: i64 = snap.get("SP_UNFLFLW_N").unwrap_or("0").parse().unwrap_or(0);
        for i in 0..uf_n.min(5) {
            if let Some(row) = snap.get(&format!("SP_UNFLFLW{i}")).filter(|s| !s.is_empty()) {
                out.push(format!("        {DIM}  {WARN}{}{RST}", fit(row, cols - 12)));
            }
        }
    }

    let fault_col = match snap.get("SP_YIELD_FAULT") {
        Some("0") => OK,
        None | Some("?") => "\x1b[31m\x1b[1m",
        _ => WARN,
    };
    let solo = match snap.get("SP_YIELD_SOLO_MED") {
        Some(v) if v != "?" => format!("{v}s"),
        _ => "?".to_string(),
    };
    let conc = match snap.get("SP_YIELD_CONC_MED") {
        Some(v) if v != "?" => format!("{v}s"),
        _ => "?".to_string(),
    };
    out.push(format!(
         " {DIM}GATE{RST}   {DIM}reds{RST} {} \u{b7} {DIM}defect{RST} {} \u{b7} {DIM}gate fault{RST} {fault_col}{}{RST} \u{b7} {DIM}unknown{RST} {}",
        snap.q("SP_YIELD_REDS"),
        snap.q("SP_YIELD_DEFECT"),
        snap.q("SP_YIELD_FAULT"),
        snap.q("SP_YIELD_UNKNOWN"),
    ));
    out.push(format!(
        "        {DIM}cost{RST} {solo} solo \u{b7} {conc} with another gate overlapping {DIM}(median){RST}"
    ));

    // "disk /" names the root mount; the value (with its own trailing "%" from `num`'s
    // label) follows directly, same for "workspaces".
    out.push(format!(
         " {DIM}BOX{RST}    {DIM}disk{RST} / {}  {DIM}workspaces{RST} {}  {DIM}cpu{RST} {}% idle  {DIM}load{RST} {}",
        num(snap.q("SP_DISK_ROOT_PCT"), 85, "%"),
        num(snap.q("SP_DISK_WS_PCT"), 85, "%"),
        snap.q("SP_CPU_IDLE"),
        snap.q("SP_LOAD1"),
    ));

    let m_unread = snap.q("SP_MAIL_UNREAD");
    let m_oldest = snap.get("SP_MAIL_OLDEST_AGE").unwrap_or("-");
    if m_unread == "?" {
        out.push(format!(" {DIM}MAIL{RST}   {BAD}{B}? cannot read mailbox{RST}"));
    } else {
        let mut age_sfx = String::new();
        if m_oldest != "-" && m_unread != "0" {
            age_sfx = format!("  {DIM}oldest {}{RST}", mail_dur(m_oldest));
        }
        let m_col = if m_unread == "0" { DIM } else { "\x1b[33m\x1b[1m" };
        out.push(format!(" {DIM}MAIL{RST}   {m_col}{m_unread} unread{RST}{age_sfx}"));
        let mn: i64 = snap.get("SP_MAIL_N").unwrap_or("0").parse().unwrap_or(0);
        for mi in 0..mn.min(5) {
            let Some(mrow) = snap.get(&format!("SP_MAIL{mi}")).filter(|s| !s.is_empty()) else { continue };
            let mut parts = mrow.splitn(3, '|');
            let m_age_raw = parts.next().unwrap_or("0");
            let m_state = parts.next().unwrap_or("");
            let m_subj = parts.next().unwrap_or("");
            let m_dur = mail_dur(m_age_raw);
            let st_col = match m_state {
                "NEW" => "\x1b[33m\x1b[1m",
                "READ" => ACC,
                "DONE" => DIM,
                _ => BAD,
            };
            let f = fit(m_subj, cols - 22);
            out.push(format!("        {DIM}{m_dur:>4}{RST}  {st_col}{m_state:<4}{RST}  {DIM}{f}{RST}"));
        }
    }

    out.push(format!(
         " {DIM}OPS{RST}    {DIM}never-fired{RST} {} \u{b7} {DIM}recurred (no hold){RST} {} \u{b7} {DIM}sweep-last{RST} {}",
        num(snap.q("SP_SOP_NEVER_FIRED"), 5, ""),
        bad_unless_zero(snap.q("SP_SOP_RECURRED"), ""),
        age_str(snap.q("SP_SWEEP_AGE"), 1800),
    ));

    out
}

/// A placeholder so `standing_lines`'s tests can be exact without threading `now` through
/// every call site (age-since-epoch fields are cosmetic staleness colouring, not load-
/// bearing for parity beyond "a number was rendered"). Real callers should prefer the
/// `*_with_now` variants once wired into `frame`; see `../DESIGN.md` Decisions.
fn now_placeholder() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    #[test_id(toryh81)]
    #[test]
    fn a_store_that_is_not_running_is_said_so_with_the_age_of_the_data() {
        let line = |env: &str| lifecycle_line(&Snapshot::parse(env)).unwrap_or_default();
        assert!(line("SP_LC_STALE_S=14\nSP_LC_NOT_RUNNING=1\n").contains("store not running") && line("SP_LC_STALE_S=14\nSP_LC_NOT_RUNNING=1\n").contains("data from 14s ago"));
        assert!(line("SP_LC_STALE_S=14\n").contains("STALE 14s"), "a fault keeps its text");
        assert_eq!(line("SP_LC_STALE_S=0\nSP_LC_NOT_RUNNING=1\n"), "", "no stale read, nothing to say");
        let unknown = line("SP_LC_STALE_S=?\n");
        assert!(unknown.contains("STALE ?") && !unknown.contains("?s"), "an unknown time says so: {unknown}");
        assert!(line("SP_LC_STALE_S=?\nSP_LC_NOT_RUNNING=1\n").contains("store not running"));
    }

    // covers: UC-cockpit-observability-25
    #[test_id(tmyzgl1)]
    #[test]
    fn no_snapshot_anywhere_says_so_and_a_snapshot_at_the_other_path_is_a_path_mismatch_naming_both() {
        let none = snap_absent_banner(80, "repo/.runtime/spira", None).join("\n");
        assert!(none.contains("no snapshot") && !none.contains("PATH MISMATCH"), "{none}");
        let mismatch = snap_absent_banner(80, "repo/.runtime/spira", Some("xdg/.local/share/spira/run")).join("\n");
        assert!(mismatch.contains("PATH MISMATCH"), "{mismatch}");
        assert!(mismatch.contains(".local/share/spira") && mismatch.contains(".runtime/spira"), "both paths are named: {mismatch}");
    }

    // covers: UC-cockpit-observability-25
    #[test_id(ty3bcno)]
    #[test]
    fn the_alternative_run_dir_is_reported_only_when_it_holds_a_snapshot_the_reader_lacks() {
        let home = testkit::TempDir::new("alt-home");
        let h = home.path().to_str().unwrap();
        let xdg_run = home.path().join(".local/share/spira/run");
        let reader = format!("{h}/repo/.runtime/spira");
        assert_eq!(mismatch_alt_of(&reader, "prod", Some(&format!("{h}/repo")), None, h), None, "no snapshot anywhere");
        std::fs::create_dir_all(&xdg_run).unwrap();
        std::fs::write(xdg_run.join("cockpit.env"), "SP_NEXT_N=0\n").unwrap();
        assert_eq!(mismatch_alt_of(&reader, "prod", Some(&format!("{h}/repo")), None, h), Some(xdg_run.display().to_string()));
        assert_eq!(mismatch_alt_of(&xdg_run.display().to_string(), "prod", Some(&format!("{h}/repo")), None, h), None, "the reader's own path is not an alternative");
    }

    #[test_id(ta6wdzn)]
    #[test]
    fn the_sentinel_is_armed_only_when_the_scheduler_says_so() {
        let armed = |v: &str| sentinel_armed(&Snapshot::parse(&format!("SP_SENTINEL_TIMER={v}\n")));
        assert_eq!((armed("1"), armed("0"), armed("?")), (Some(true), Some(false), None));
        assert_eq!(sentinel_armed(&Snapshot::parse("")), None);
        let h = HaltState { stamp_exists: false, since: String::new(), why: String::new(), sentinel_active: armed("1") };
        assert!(halt_banner(&h).is_empty());
        let h = HaltState { sentinel_active: armed("0"), ..h };
        assert!(halt_banner(&h).iter().any(|l| l.contains("the sentinel task is not armed")));
    }

    #[test_id(tdrly7l)]
    #[test]
    fn config_failure_renders_a_refusal_not_a_path() {
        let out = refusal_lines("SPIRA_TOML is not set").join("\n");
        assert!(out.contains("SPIRA_TOML is not set"));
        assert!(!out.contains("/tmp"));
    }

    use super::*;

    fn snap(pairs: &[(&str, &str)]) -> Snapshot {
        let text: String = pairs.iter().map(|(k, v)| format!("{k}='{v}'\n")).collect();
        Snapshot::parse(&text)
    }

    #[test_id(tsfvxkn)]
    #[test]
    fn win_renders_question_mark_when_ratelim_is_stale() {
        let extra = TokensExtra { renderer_rev: "", collector_rev: "", tok_win_spark: "" };
        let vals = |age: &'static str| {
            snap(&[("SP_RATELIM_5H_PCT", "23"), ("SP_RATELIM_7D_PCT", "96"), ("SP_RATELIM_5H_MIN", "60"),
                   ("SP_RATELIM_7D_MIN", "900"), ("SP_RATELIM_AGE", age)])
        };
        let fresh = tokens_section(&vals("60"), 80, &extra).join("\n");
        assert!(fresh.contains("23%") && fresh.contains("96%"));
        let stale = tokens_section(&vals("7200"), 80, &extra).join("\n");
        assert!(!stale.contains("23") && !stale.contains("96"));
        assert!(stale.contains("5h ") && stale.contains("(120m ago)"));
        let unknown = tokens_section(&vals("?"), 80, &extra).join("\n");
        assert!(!unknown.contains("23%") && !unknown.contains("96%"));
    }

    fn tokens_text(s: &Snapshot, cols: i64) -> String {
        let extra = TokensExtra { renderer_rev: "", collector_rev: "", tok_win_spark: "" };
        tokens_section(s, cols, &extra).join("\n")
    }

    #[test_id(twptbdu)]
    #[test]
    fn with_two_accounts_win_shows_one_line_each_labelled_and_aged_on_its_own() {
        let s = snap(&[
            ("SP_RATELIM_N", "2"),
            ("SP_RATELIM0_ACCT", "builder"), ("SP_RATELIM0_5H_PCT", "-"), ("SP_RATELIM0_7D_PCT", "11"), ("SP_RATELIM0_7D_MIN", "900"), ("SP_RATELIM0_AGE", "60"),
            ("SP_RATELIM1_ACCT", "builder2"), ("SP_RATELIM1_5H_PCT", "-"), ("SP_RATELIM1_7D_PCT", "100"), ("SP_RATELIM1_7D_MIN", "900"), ("SP_RATELIM1_AGE", "7200"),
        ]);
        let text = tokens_text(&s, 80);
        let win: Vec<&str> = text.lines().filter(|l| l.contains("WIN")).collect();
        assert_eq!(win.len(), 2, "{text}");
        assert!(win[0].contains("builder ") && win[0].contains("11%") && win[0].contains(&format!("5h {DIM}\u{2013}")) && !win[0].contains("ago"), "{}", win[0]);
        assert!(win[1].contains("builder2") && !win[1].contains("100") && win[1].contains("(120m ago)"), "{}", win[1]);
        for line in &win {
            assert!(visible_len(line) <= 80, "{line}");
        }
        let narrow = tokens_text(&s, 40);
        assert!(narrow.lines().filter(|l| l.contains("WIN")).all(|l| visible_len(l) <= 40), "{narrow}");
    }

    #[test_id(ty9r416)]
    #[test]
    fn with_one_account_a_window_it_does_not_report_is_a_dim_dash_without_percent_or_reset() {
        let s = snap(&[
            ("SP_RATELIM_N", "1"), ("SP_RATELIM_5H_PCT", "-"), ("SP_RATELIM_5H_MIN", "-"), ("SP_RATELIM_7D_PCT", "17"),
            ("SP_RATELIM_7D_MIN", "900"), ("SP_RATELIM_AGE", "60"),
        ]);
        let text = tokens_text(&s, 80);
        let five = text.lines().find(|l| l.contains("5h")).unwrap();
        assert!(five.contains(&format!("5h {DIM}\u{2013}{RST}")), "{five}");
        assert!(!five.contains('%') && !five.contains("reset"), "{five}");
        assert!(text.contains("17%"));
    }

    #[test_id(t8mzqi0)]
    #[test]
    fn pools_row_shows_held_of_size_waiting_and_question_marks() {
        let s = snap(&[
            ("SP_ADM_TEST_HELD", "1"), ("SP_ADM_TEST_SIZE", "3"), ("SP_ADM_TEST_WAITING", "4"), ("SP_ADM_TEST_OLDEST", "90"),
            ("SP_ADM_GATE_HELD", "?"), ("SP_ADM_GATE_SIZE", "2"), ("SP_ADM_GATE_WAITING", "?"),
        ]);
        let row = pools_row(&s);
        assert!(row.contains("1/3") && row.contains("4 waiting 90s"), "{row}");
        assert!(row.contains("gate") && row.contains("?/2"), "{row}");
        assert!(!row.contains("compile"), "the compile pool no longer exists: {row}");
        let at = |n: &str| row.find(n).unwrap_or_else(|| panic!("{n} missing: {row}"));
        assert!(at("test") < at("gate") && at("gate") < at("cold"), "{row}");
    }

    #[test_id(tna8vu5)]
    #[test]
    fn now_section_unread_when_the_lifecycle_store_cannot_answer() {
        let s = snap(&[]);
        let out = now_section(&s, 80, None, 2);
        assert_eq!(out.len(), 1);
        assert!(out[0].contains("cannot read the dwarf roster"));
    }

    #[test_id(txqha54)]
    #[test]
    fn now_section_says_idle_from_the_store_even_with_no_snapshot() {
        let out = now_section(&snap(&[]), 80, Some(&[]), 2);
        assert!(out[0].contains("no dwarf working"), "{out:?}");
    }

    #[test_id(tkx1dcn)]
    #[test]
    fn now_section_names_the_phase_the_row_records_for_a_snapshotted_dwarf() {
        let s = snap(&[("SP_DWARF_N", "1"), ("SP_DWARF0_BEAD", "sp-a"), ("SP_DWARF0_NAME", "dwarf-x"), ("SP_DWARF0_RUNE", "builder")]);
        let working = vec![("sp-a".to_string(), "session".to_string())];
        let out = now_section(&s, 120, Some(&working), 0).join("\n");
        assert!(out.contains("\u{b7} session \u{b7}"), "{out}");
    }

    #[test_id(tq4hi10)]
    #[test]
    fn now_section_names_a_working_row_the_snapshot_has_not_caught_up_to() {
        let s = snap(&[("SP_DWARF_N", "0")]);
        let working = vec![("sp-new".to_string(), "building".to_string())];
        let out = now_section(&s, 120, Some(&working), 0).join("\n");
        assert!(out.contains("1 dwarf(s) live") && out.contains("sp-new building"), "{out}");
    }

    #[test_id(tzqb48z)]
    #[test]
    fn now_section_idle_when_both_zero() {
        let s = snap(&[("SP_DWARF_N", "0")]);
        let out = now_section(&s, 80, Some(&[]), 2);
        assert_eq!(out, vec![format!(" {DIM}NOW{RST}    {DIM}no dwarf working{RST}")]);
    }

    #[test_id(tw9qnmo)]
    #[test]
    fn next_section_nothing_to_claim() {
        let s = snap(&[("SP_NEXT_N", "0"), ("SP_REACHABLE", "0")]);
        let out = next_section(&s, 80);
        assert_eq!(out.len(), 1);
        assert!(out[0].contains("nothing to claim"));
    }

    #[test_id(tzswsc2)]
    #[test]
    fn recent_row_parses_bead_id_and_colours_it() {
        let line = recent_row(80, "52s builder landed sp-abcd Fixed the thing", 8, "");
        assert!(line.contains("sp-abcd"));
        assert!(line.contains(ACC));
    }

    #[test_id(to3je3q)]
    #[test]
    fn recent_row_unparseable_prints_as_is_dimmed_and_cut() {
        let line = recent_row(20, "not the expected shape at all, quite long", 8, "");
        assert!(line.starts_with(DIM));
        assert!(line.contains('\u{2026}'));
    }

    #[test_id(t33iti5)]
    #[test]
    fn recent_row_aggregate_verb_does_not_colour_the_count_as_a_bead() {
        let line = recent_row(80, "3m sentinel reaped 1 landed branch(es)", 8, "");
        // "1" must not be printed in the accent colour reserved for real sp- ids.
        assert!(!line.contains(&format!("{ACC}1")));
    }

    #[test_id(txx2kf8)]
    #[test]
    fn inflow_row_renders_the_repo_tag() {
        let line = inflow_row(100, "5m task P2 sp-xyz9 multi-tenancy 4", "deckdumpster");
        assert!(line.contains("deckdump"), "{line}");
        assert!(!line.contains("deckdumpster"), "{line}");
        let line = recent_row(100, "52s builder landed sp-abcd Fixed", 8, "deckdumpster");
        assert!(line.contains("deckdump"), "{line}");
        let line = next_row(100, "P2 builder sp-abcd Fixed", "deckdumpster");
        assert!(line.contains("deckdump"), "{line}");
    }

    #[test_id(tpi0af2)]
    #[test]
    fn inflow_row_parses_kind_and_priority() {
        let line = inflow_row(80, "5m bug P0 sp-xyz9 Something broke", "");
        assert!(line.contains("sp-xyz9"));
        assert!(line.contains(BAD)); // bug is coloured BAD
    }

    #[test_id(tgvw1kd)]
    #[test]
    fn ci_section_prints_even_at_zero() {
        let s = snap(&[("SP_AWAITING_N", "0"), ("SP_AWAITING_STUCK", "0")]);
        assert_eq!(ci_section(&s, 80), vec![format!(" {DIM}CI{RST}     {DIM}nothing parked on CI{RST}")]);
    }

    #[test_id(tc0h5gh)]
    #[test]
    fn flow_lines_render_the_headlines_and_question_marks_never_zero() {
        let ok = flow_lines(&snap(&[("SP_TSD_WHERE", "WORKING 3 (12m)"), ("SP_TSD_REWORK", "1 reopened / 9 landed")])).join("\n");
        assert!(ok.contains("WORKING 3 (12m)") && ok.contains("1 reopened / 9 landed"), "{ok}");
        let bad = flow_lines(&snap(&[("SP_TSD_WHERE", "?")])).join("\n");
        assert_eq!(bad.matches('?').count(), 3, "{bad}");
        assert!(!bad.contains(" 0"), "{bad}");
    }

    #[test_id(tg6ewjc)]
    #[test]
    fn halt_banner_silent_when_no_stamp_and_sentinel_active() {
        let h = HaltState { stamp_exists: false, since: String::new(), why: String::new(), sentinel_active: Some(true) };
        assert!(halt_banner(&h).is_empty());
    }

    #[test_id(tdm0z1u)]
    #[test]
    fn halt_banner_shown_when_stamp_present_even_if_sentinel_active() {
        let h = HaltState {
            stamp_exists: true,
            since: "2026-09-29T12:00:00".to_string(),
            why: "fixing the gate".to_string(),
            sentinel_active: Some(true),
        };
        let out = halt_banner(&h);
        assert!(out[0].contains("SPIRA STOPPED"));
        assert!(out.iter().any(|l| l.contains("since")));
        assert!(out.iter().any(|l| l.contains("fixing the gate")));
    }

    #[test_id(t1ptlqo)]
    #[test]
    fn halt_banner_shown_with_no_stamp_and_sentinel_not_active() {
        let h = HaltState { stamp_exists: false, since: String::new(), why: String::new(), sentinel_active: Some(false) };
        let out = halt_banner(&h);
        assert!(out[0].contains("SPIRA STOPPED"));
        assert!(out.iter().any(|l| l.contains("the sentinel task is not armed")));
    }

    #[test_id(t3yxx3h)]
    #[test]
    fn drain_banner_absent_when_no_stamp() {
        assert!(drain_banner(&DrainState { stamp_mtime: None }, 1000).is_empty());
    }

    #[test_id(trhznwb)]
    #[test]
    fn drain_banner_shows_minutes_gated() {
        let out = drain_banner(&DrainState { stamp_mtime: Some(1000) }, 1000 + 125);
        assert!(out[0].contains("DRAINING"));
        assert!(out[0].contains('2')); // 125s -> 2 minutes
    }

    #[test_id(t8os2wg)]
    #[test]
    fn share_specs_from_next_and_recent_bases_cap_at_rendered_want() {
        // A base above what the section actually rendered would hand it rows it has no
        // content for; frame.rs is responsible for capping nb/rb/ib by `want`, tested there.
        use super::super::super::share::Spec;
        let s = Spec::new(NEXT_BASE_ROWS + 1, 3, false);
        assert_eq!(s.base, 6);
    }

    fn queue_text(snap: &str) -> String {
        queue_section(&Snapshot::parse(snap), 120).join("\n")
    }

    #[test_id(tmzo1ro)]
    #[test]
    fn queue_pane_lists_each_held_test_with_bead_and_expiry_within_the_columns() {
        let held = "SP_QUEUE_DEPTH='1'\nSP_TESTREG_N='1'\nSP_TESTREG0_STATE='disabled'\n\
            SP_TESTREG0_TEST='unit:loom factory::tests::a'\nSP_TESTREG0_BEAD='sp-x1'\nSP_TESTREG0_UNTIL='1794787200'\n";
        let lines = queue_section(&Snapshot::parse(held), 40);
        let rows: Vec<&String> = lines.iter().filter(|l| l.contains("disabled")).collect();
        assert_eq!(rows.len(), 1, "{lines:?}");
        let plain = regex::Regex::new("\x1b\\[[0-9;]*m").unwrap().replace_all(rows[0], "").to_string();
        assert!(plain.chars().count() <= 40, "{plain:?}");
        let wide = queue_section(&Snapshot::parse(held), 120).join("\n");
        for want in ["unit:loom factory::tests::a", "sp-x1", "until 11-16 00:00"] {
            assert!(wide.contains(want), "{want} missing from {wide:?}");
        }
        let none = queue_text("SP_QUEUE_DEPTH='1'\nSP_TESTREG_N='0'\n");
        assert!(!none.contains("until") && !none.contains("quarantined"), "{none:?}");
        let more = queue_text("SP_QUEUE_DEPTH='1'\nSP_TESTREG_N='12'\nSP_TESTREG0_STATE='disabled'\n");
        assert!(more.contains("+2 more"), "{more:?}");
        let full = format!("SP_QUEUE_DEPTH='1'\nSP_TESTREG_N='12'\n{}", (0..10).map(|i| format!("SP_TESTREG{i}_STATE='disabled'\nSP_TESTREG{i}_TEST='unit:loom factory::tests::long_name_{i}'\nSP_TESTREG{i}_BEAD='sp-x{i}'\nSP_TESTREG{i}_UNTIL='1794787200'\n")).collect::<String>());
        let strip = regex::Regex::new("\x1b\\[[0-9;]*m").unwrap();
        for l in queue_section(&Snapshot::parse(&full), 40).iter().filter(|l| l.contains("disabled")) {
            assert!(strip.replace_all(l, "").chars().count() <= 40, "{l:?}");
        }
        let unread = queue_text("SP_QUEUE_DEPTH='1'\nSP_TESTREG='unread'\n");
        assert!(unread.contains("cannot read the test registry"), "{unread:?}");
    }

    #[test_id(tzww78s)]
    #[test]
    fn queue_pane_renders_funnel_stages_and_red_breakdown() {
        let t = queue_text(
            "SP_STRANDED_N='2'\nSP_UNLANDED_N='5'\nSP_QUEUE_DEPTH='1'\nSP_FUNNEL_CERTIFY_N='5'\nSP_FUNNEL_CERTIFY_AGE='2h'\n\
             SP_FUNNEL_RED_N='5'\nSP_FUNNEL_RED_TIMEOUT='1'\nSP_FUNNEL_RED_REBASE='1'\nSP_FUNNEL_RED_GATE='2'\nSP_FUNNEL_RED_CONFLICT='1'\n",
        );
        for want in ["QUEUE", "done  2", "certify", "red  5", "timeout", "no-rebase", "gate", "conflict"] {
            assert!(t.contains(want), "{want} missing from {t:?}");
        }
        assert!(!t.contains("anomaly"));
    }

    #[test_id(tsrnogb)]
    #[test]
    fn queue_pane_renders_question_marks_never_zero_for_unread_or_absent_funnel() {
        let unread = queue_text("SP_QUEUE_DEPTH='?'\nSP_FUNNEL_CERTIFY_N='?'\nSP_FUNNEL_RED_N='?'\n");
        assert!(unread.contains("cannot read the queue"), "{unread:?}");
        let absent = queue_text("SP_UNLANDED_N='3'\nSP_QUEUE_DEPTH='0'\n");
        assert!(absent.contains("certify  ?") && absent.contains("red  ?"), "{absent:?}");
        assert!(!absent.contains("certify  0") && !absent.contains("red  0"), "{absent:?}");
    }

    // covers: UC-gate-verdict-24
    #[test_id(tjsmqt9)]
    #[test]
    fn the_gate_rows_show_what_the_collector_wrote_and_every_yield_field_defaults_to_a_question_mark() {
        let plain = |s: &Snapshot| {
            let mut gate = standing_lines(s, 100).into_iter().skip_while(|l| !l.contains("GATE")).take(2).collect::<Vec<_>>().join("\n");
            for esc in ["\x1b[0m", "\x1b[2m", "\x1b[1m", "\x1b[31m", "\x1b[33m", "\x1b[32m"] {
                gate = gate.replace(esc, "");
            }
            gate
        };
        let fed = plain(&snap(&[("SP_YIELD_REDS", "4"), ("SP_YIELD_DEFECT", "1"), ("SP_YIELD_FAULT", "2"), ("SP_YIELD_UNKNOWN", "3"), ("SP_YIELD_SOLO_MED", "60"), ("SP_YIELD_CONC_MED", "95")]));
        assert!(fed.contains("reds 4") && fed.contains("defect 1") && fed.contains("gate fault 2") && fed.contains("unknown 3"), "{fed}");
        assert!(fed.contains("60s solo") && fed.contains("95s with another gate overlapping"), "{fed}");
        let none = plain(&snap(&[]));
        assert!(none.contains("reds ?") && none.contains("defect ?") && none.contains("gate fault ?") && none.contains("unknown ?"), "{none}");
        assert!(none.contains("? solo") && none.contains("? with another gate") && !none.contains("?s"), "{none}");
    }
}
