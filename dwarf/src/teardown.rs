//! The teardown (dwarf.sh's `cleanup`, DESIGN.md §4.3-4.4): runs once, on every exit path
//! after the claim. Charging is default-deny — `decide::disposition` holds the precedence;
//! this module gathers its inputs lazily (a marker a higher row would match is never
//! consumed early) and performs the side effects the verdict names.

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use spira_config::fact_kind;

use crate::bd;
use crate::decide::{self, DispositionIn, NoteKey};
use crate::ledger;
use crate::ports::s;
use crate::run::{Run, FIXTURE_DROP};
use crate::util;

/// Two refused submits from different beads inside this many seconds are one page.
const SUBMIT_BLOCKED_WINDOW_S: i64 = 600;
const SUBMIT_REFUSED: &str = "SUBMIT REFUSED";
const SUBMIT_BLOCKED: &str = "P0 SUBMIT BLOCKED";
const SUBMIT_BLOCKED_TOPIC: &str = "watch/dwarf/submit-blocked";
/// The refusals inside the window and the page standing over them, under the run directory.
const SUBMIT_REFUSED_LOG: &str = "dwarf-submit-refused.log";

/// The dwarf's own last word when it names a refused `work submit`: its first line.
fn submit_refusal(reason: &str) -> Option<&str> {
    let first = reason.trim().lines().next()?.trim();
    let low = first.to_lowercase();
    (low.contains("work submit") && low.contains("refus")).then_some(first)
}

/// The beads, other than `bead`, with a refused-submit line stamped at or after `since` in the
/// refused-submit log; ISO UTC stamps of one width order as strings.
fn others_refused(log: &str, since: &str, bead: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in log.lines() {
        let Some((stamp, rest)) = line.split_once(' ') else {
            continue;
        };
        let Some(who) = rest
            .split_once(SUBMIT_REFUSED)
            .and_then(|(_, r)| r.trim().split(':').next())
        else {
            continue;
        };
        if stamp >= since && who != bead && !who.is_empty() && !out.iter().any(|o| o == who) {
            out.push(who.to_string());
        }
    }
    out
}

/// Why a box started no tool on its sign-in's usage.
pub(crate) fn usage_why(refusal: Option<&spira_config::tool_usage::Gate>) -> String {
    match refusal {
        Some(spira_config::tool_usage::Gate::UsedUp { until }) => {
            format!("its usage is used up until {}", util::iso_utc(*until))
        }
        Some(spira_config::tool_usage::Gate::Unreadable(why)) => {
            format!("its usage could not be read ({why})")
        }
        _ => "its usage was refused".to_string(),
    }
}

fn remove_path(p: &Path) -> bool {
    match p.symlink_metadata() {
        Ok(m) if m.is_dir() => std::fs::remove_dir_all(p).is_ok(),
        Ok(_) => std::fs::remove_file(p).is_ok(),
        Err(_) => true,
    }
}

/// Removes `p`; a staged release is read-only on purpose, so a first failure makes the
/// directories inside writable and tries once more.
fn remove_tree(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    fn open_up(p: &Path) {
        let Ok(m) = p.symlink_metadata() else { return };
        if m.is_dir() {
            let _ = std::fs::set_permissions(
                p,
                std::fs::Permissions::from_mode(m.permissions().mode() | 0o700),
            );
            if let Ok(rd) = std::fs::read_dir(p) {
                rd.flatten().for_each(|e| open_up(&e.path()));
            }
        }
    }
    remove_path(p) || {
        open_up(p);
        remove_path(p)
    }
}

/// Removes `dir` and nothing beside it; returns the bytes it held.
pub fn remove_session_tmpdir(dir: &Path) -> u64 {
    let bytes = runtime::usage::dir_bytes(dir);
    if remove_tree(dir) {
        bytes
    } else {
        0
    }
}

/// What became of the fast-tier output a reopen note refers to.
enum Kept {
    Entry(String),
    Failed(String),
}

impl std::fmt::Display for Kept {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Kept::Entry(id) => write!(f, "Full output: work logs {id} fast-tier.out"),
            Kept::Failed(e) => write!(f, "full output not kept: {e}"),
        }
    }
}

/// The stamp and text of a page line of the refused-submit log.
fn page_line(line: &str) -> Option<(&str, &str)> {
    line.split_once(' ')
        .filter(|(_, rest)| rest.starts_with(SUBMIT_BLOCKED))
}

/// The page over the refusals in `log` stamped at or after `since`, if two beads or more are
/// among them.
fn page_over(log: &str, since: &str) -> Option<String> {
    let (bead, refusal) = log.lines().rev().find_map(|l| {
        let (stamp, rest) = l.split_once(' ')?;
        let who = rest.strip_prefix(SUBMIT_REFUSED)?.trim().split_once(": ")?;
        (stamp >= since).then_some(who)
    })?;
    let others = others_refused(log, since, bead);
    (!others.is_empty()).then(|| {
        format!(
            "{SUBMIT_BLOCKED}: work submit refused for {bead} and {} within {} minutes: {refusal}",
            others.join(", "),
            SUBMIT_BLOCKED_WINDOW_S / 60
        )
    })
}

/// Replaces what `log` holds with what `edit` makes of it, under the log's lock.
fn rewrite_locked(log: &Path, edit: impl FnOnce(&str) -> String) -> std::io::Result<String> {
    use std::io::{Read, Seek, Write};
    let mut f = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(log)?;
    f.lock()?;
    let mut held = String::new();
    f.read_to_string(&mut held)?;
    let kept = edit(&held);
    if kept != held {
        f.rewind()?;
        f.set_len(0)?;
        f.write_all(kept.as_bytes())?;
    }
    Ok(kept)
}

fn lines_where<'a>(lines: impl Iterator<Item = &'a str>) -> String {
    lines.map(|l| format!("{l}\n")).collect()
}

/// Appends `line` to `log`, dropping what was stamped before `since`; what the log then holds.
/// A page outlives its stamp: only [`Run::judge_submit_blocked`] ends it.
pub(crate) fn remember_within(log: &Path, since: &str, line: &str) -> std::io::Result<String> {
    rewrite_locked(log, |held| {
        lines_where(
            held.lines()
                .filter(|l| {
                    page_line(l).is_some() || l.split(' ').next().is_some_and(|at| at >= since)
                })
                .chain([line]),
        )
    })
}

impl Run<'_> {
    /// A refused `work submit` ends a session with nothing the dwarf can do: say so on
    /// `watch/dwarf/event` (once for the bead), and judge the page again.
    pub fn report_refused_submit(&self, bead: &str, reason: &str) {
        let Some(refusal) = submit_refusal(reason) else {
            return;
        };
        let now = self.now();
        let log = self.conf.run.join(SUBMIT_REFUSED_LOG);
        let since = util::iso_utc(now - SUBMIT_BLOCKED_WINDOW_S);
        let refused = format!("{SUBMIT_REFUSED} {bead}: {refusal}");
        if let Err(e) = remember_within(&log, &since, &format!("{} {refused}", util::iso_utc(now)))
        {
            self.log(&format!("{}: {} not written: {e}", self.f(), log.display()));
        }
        if let Err(e) = self.reporter().report(
            &format!("[dwarf] {refused}"),
            u64::try_from(now).unwrap_or(0),
        ) {
            self.log(&format!("{}: {e}", self.f()));
        }
        self.judge_submit_blocked();
    }

    /// The page, retained on its topic while two beads or more were refused inside the window and
    /// cleared once they were not. Said again on every call, so a broker that missed it is told;
    /// the log's lock is held across the publish, so no stale reading clears a newer page.
    fn judge_submit_blocked(&self) {
        let now = self.now();
        let since = util::iso_utc(now - SUBMIT_BLOCKED_WINDOW_S);
        let log = self.conf.run.join(SUBMIT_REFUSED_LOG);
        let reporter = self.reporter();
        let judged = rewrite_locked(&log, |held| {
            let refusals = lines_where(held.lines().filter(|l| {
                page_line(l).is_none() && l.split(' ').next().is_some_and(|at| at >= since.as_str())
            }));
            let page = page_over(&refusals, &since).map(|new| {
                held.lines()
                    .find(|l| page_line(l).is_some())
                    .map_or_else(|| format!("{} {new}", util::iso_utc(now)), str::to_string)
            });
            let value = page.as_deref().and_then(page_line).map(|(stamp, text)| {
                let since = strand::timefmt::parse_rfc3339(stamp).unwrap_or_default();
                serde_json::json!({ "level": "P0", "text": text, "since": since, "at": since })
            });
            if let Err(e) = reporter
                .publisher_ended(spira_pub::Ended::Clears, spira_pub::topics::WATCH_ROWS)
                .and_then(|p| {
                    spira_pub::report::retain_on(&p, SUBMIT_BLOCKED_TOPIC, value.as_ref())
                })
            {
                self.log(&format!(
                    "{}: {SUBMIT_BLOCKED_TOPIC} not published: {e}",
                    self.f()
                ));
            }
            refusals + &lines_where(page.as_deref().into_iter())
        });
        if let Err(e) = judged {
            self.log(&format!("{}: {} not judged: {e}", self.f(), log.display()));
        }
    }

    fn reporter(&self) -> spira_pub::report::Reporter {
        spira_pub::report::Reporter {
            bus: self.bus.clone(),
            name: "dwarf".into(),
        }
    }

    /// The session's `TMPDIR`: inside its worktree, where the worktree reap already cleans.
    pub(crate) fn session_tmpdir(work: &Path) -> PathBuf {
        work.join(spira_config::RUNTIME_DIR).join(format!(
            "{}{}",
            spira_config::SESSION_TMP_PREFIX,
            std::process::id()
        ))
    }

    /// Where an enforced session writes the bodies `work` reads by file: outside every worktree,
    /// one per item so a resumed session finds the path it was told.
    pub(crate) fn session_scratch(run: &Path, bead: &str) -> PathBuf {
        run.join("scratch").join(bead)
    }

    /// An empty [`session_scratch`](Self::session_scratch): the agent will not overwrite a file
    /// an earlier session left unless it reads it first.
    pub(crate) fn make_session_scratch(dir: &Path) -> std::io::Result<()> {
        match std::fs::remove_dir_all(dir) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => std::fs::create_dir_all(dir),
        }
    }

    pub fn make_session_tmpdir(work: &Path) -> Result<PathBuf, (PathBuf, std::io::Error)> {
        let dir = Self::session_tmpdir(work);
        let ignore = work.join(spira_config::RUNTIME_DIR).join(".gitignore");
        std::fs::create_dir_all(&dir)
            .and_then(|()| {
                if ignore.exists() {
                    Ok(())
                } else {
                    std::fs::write(&ignore, "*\n")
                }
            })
            .map(|()| dir.clone())
            .map_err(|e| (dir, e))
    }

    pub(crate) fn export_session_tmpdir(&self, work: &Path) {
        match Self::make_session_tmpdir(work) {
            Ok(tmp) => self.d.env.set("TMPDIR", &tmp.display().to_string()),
            Err((tmp, e)) => self.log(&format!(
                "{}: session TMPDIR {} not created ({e}); scratch falls to the inherited temp root",
                self.s.bead,
                tmp.display()
            )),
        }
    }

    pub(crate) fn remove_scratch(&self) {
        let dir = Self::session_scratch(self.run_dir(), &self.s.bead);
        if !self.s.bead.is_empty() && dir.is_dir() {
            remove_session_tmpdir(&dir);
        }
    }

    pub(crate) fn remove_tmpdir(&self) {
        let Some(work) = self.s.work.as_deref() else {
            return;
        };
        let dir = Self::session_tmpdir(work);
        if !dir.is_dir() {
            return;
        }
        let bytes = remove_session_tmpdir(&dir);
        self.log(&format!(
            "{}: removed session TMPDIR {} ({} MiB)",
            self.f(),
            dir.display(),
            bytes >> 20
        ));
    }

    fn stop_heartbeat(&self) {
        self.hb_shutdown.store(true, Ordering::SeqCst);
        let t = Instant::now();
        while !self.hb_done.load(Ordering::SeqCst) && t.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Removes the containers `testenv` started for this session, before anything of the session's
    /// worktree goes. What could not be removed is said; the unit's own end tries again.
    pub(crate) fn remove_session_containers(&self) {
        let bead = &self.s.bead;
        let program = match spira_config::release_env::tool("testenv") {
            Ok(p) => p,
            Err(e) => {
                return self.log(&format!(
                    "{}: {bead}: session containers not removed: {e}",
                    self.f()
                ))
            }
        };
        let args = [
            "session-reap",
            "--bead",
            bead,
            "--ending",
            self.s.holder.as_str(),
        ];
        let out = self.d.exec.exec(&program, &s(&args), None, None);
        match spira_config::session_containers::read_output(&out.stdout, out.success(), &out.stderr)
        {
            Ok(reaped) => {
                for line in spira_config::session_containers::say(&reaped).0 {
                    self.log(&format!("{}: {bead}: {line}", self.f()));
                }
            }
            Err(e) => self.log(&format!(
                "{}: {bead}: session containers not removed: {e}",
                self.f()
            )),
        }
    }

    /// Only a fixture this process built is dropped (a borrower must never drop a lender's).
    fn fixture_drop(&self) {
        let (Some(lib), Some(_)) = (self.s.fixture_lib.as_ref(), self.s.fixture.as_ref()) else {
            return;
        };
        let lib = if lib.is_file() {
            lib.clone()
        } else {
            self.home().join("testdb.sh")
        };
        if !lib.is_file() {
            return;
        }
        let mut data = lib.display().to_string().into_bytes();
        data.push(0);
        let _ = self
            .d
            .exec
            .exec("bash", &s(&["-c", FIXTURE_DROP]), Some(data), None);
    }

    pub(crate) fn ask_blocked(&self, id: &str) -> bool {
        let row = bd::json(self.d.bd, &["show", id]);
        let ids = decide::blocks_targets(&row);
        if ids.is_empty() {
            return false;
        }
        let targets = util::json_only(
            &self
                .d
                .bd
                .bd(&s(&[
                    "list",
                    "--all",
                    "--limit",
                    "0",
                    "--id",
                    &ids.join(","),
                    "--json",
                ]))
                .stdout,
        );
        decide::open_ask_blocker(&row, &targets, id, &self.conf.ask_label())
    }

    /// The in-session fast tier (`fast_tier::red`); a tool that is absent (127) is skipped,
    /// never a red.
    fn fast_tier_red(&self) -> Option<crate::fast_tier::Red> {
        let work = self.s.work.as_deref()?;
        let base_fq = self.base_fq_for(&self.current_stack());
        let bases =
            spira_config::build_dir::parse_bases(&self.conf.s(spira_config::build_dir::BASE_ENV));
        let handed = spira_config::shares::published(&bases).map_or(Vec::new(), |s| s.env().into());
        crate::fast_tier::red(
            self.d.git,
            self.d.exec,
            &self.s.repo,
            work,
            &self.s.branch,
            &base_fq,
            &self.s.bead,
            false,
            &handed,
        )
    }

    fn head_tip(&self) -> String {
        let work = self
            .s
            .work
            .as_deref()
            .unwrap_or(Path::new(system_paths::DEV_NULL));
        let o = self.d.git.git(work, &["rev-parse", "HEAD"]);
        if o.success() {
            o.text().trim().to_string()
        } else {
            String::new()
        }
    }

    /// The previous fast-tier red's digest when it judged this very tip: a retry must change an
    /// input, and a harness fault records no such fact.
    fn unchanged_tip_red(&self) -> Option<String> {
        let tip = self.head_tip();
        let recorded = self.last_fast_tier_red();
        let (digest, judged) = crate::fast_tier::split_tip(&recorded);
        (!tip.is_empty() && judged == Some(tip.as_str())).then(|| digest.to_string())
    }

    /// Keeps the whole fast-tier output as a `send-back-logs` entry; answers the note line that
    /// names it, or says it was not kept. A failed keep never blocks the reopen.
    fn keep_fast_tier_output(&self, red: &crate::fast_tier::Red) -> Kept {
        let lc = |args: &[String]| -> Result<String, String> {
            let o = self.d.exec.exec("spira-lc", args, None, None);
            if o.success() {
                Ok(o.stdout)
            } else {
                Err(o.stderr.lines().next().unwrap_or("").to_string())
            }
        };
        let days = self.conf.i("SPIRA_SENDBACK_KEEP_DAYS") as u32;
        let files = [("fast-tier.out".to_string(), red.text.as_bytes().to_vec())];
        match spira_config::ejection::keep_and_reference(
            &lc,
            self.run_dir(),
            &[&self.s.bead],
            "fast-tier",
            &files,
            days,
        ) {
            Ok(id) => Kept::Entry(id),
            Err(e) => {
                self.log(&format!(
                    "{}: {} fast-tier output not kept: {e}",
                    self.f(),
                    self.s.bead
                ));
                Kept::Failed(e.to_string())
            }
        }
    }

    /// Refuses the handoff when the fast tier is red: the bead goes back to the graph with the
    /// failure text instead of waiting a certification cycle to learn it.
    fn refuse_handoff(&self, red: &crate::fast_tier::Red) {
        let br = &self.s.branch;
        let digest = crate::fast_tier::digest(&red.text);
        let kept = self.keep_fast_tier_output(red);
        if red.harness {
            self.bead_reopen("fast-tier-harness", &format!("Reopened by dwarf: the in-session fast tier could not run on {br} (a tool failed, not the work) and the handoff was refused. No attempt charged.\n\n{digest}\n\n{kept}"));
            self.log(&format!(
                "{}: {} REOPENED — fast tier harness failure, no attempt charged",
                self.f(),
                self.s.bead
            ));
            return;
        }
        self.record_fact(
            fact_kind::FAST_TIER_RED,
            &crate::fast_tier::with_tip(&digest, &self.head_tip()),
        );
        self.bead_reopen("fast-tier-red", &format!("Reopened by dwarf: {br} failed the in-session fast tier (lint, build fence, rebase check) and was not handed to certification.\n\n{digest}\n\n{kept}"));
        self.log(&format!(
            "{}: {} REOPENED — fast tier red, handoff refused",
            self.f(),
            self.s.bead
        ));
        self.ledger.write(
            self.now(),
            &format!("reopened {} {} fast-tier-red", self.f(), self.s.bead),
        );
    }

    /// The unlanded prerequisite this claim was stacked on whose certified tip changed a file
    /// the rebase conflict names: the bead waits for it instead of retrying the conflict.
    fn conflicting_blocker(&self, red: &crate::fast_tier::Red) -> Option<(String, String)> {
        let paths = crate::fast_tier::conflict_paths(&red.text);
        if paths.is_empty() {
            return None;
        }
        let repo_disp = self.s.repo.display().to_string();
        let mut main = spira_config::repos::qualify_base_ref(&self.s.base, &repo_disp);
        if main.is_empty() {
            main = self.s.base.clone();
        }
        self.current_stack().iter().find_map(|(prereq, tip)| {
            let o = self.d.git.git(
                &self.s.repo,
                &["diff", "--name-only", &format!("{main}...{tip}")],
            );
            let changed = o.success()
                && o.stdout
                    .lines()
                    .any(|f| paths.iter().any(|p| p == f.trim()));
            changed.then(|| (prereq.clone(), tip.clone()))
        })
    }

    /// A rebase conflict with a blocker that has not landed is waiting, not a fault: the
    /// blocker's marker keeps the bead unclaimable until the blocker's tip moves or it lands,
    /// and the cause is one the attempt census does not charge.
    fn wait_for_blocker(&self, prereq: &str, tip: &str, red: &crate::fast_tier::Red) {
        spira_config::stack_conflict::record(self.run_dir(), prereq, tip);
        let digest = crate::fast_tier::digest(&red.text);
        self.bead_reopen(
            crate::fast_tier::BLOCKER_CONFLICT_CAUSE,
            &format!("Reopened by dwarf: {} conflicts with files changed by its blocker {prereq}, which has not landed. The bead waits for {prereq} to land (one rebase then); no attempt charged.\n\n{digest}", self.s.branch),
        );
        self.log(&format!(
            "{}: {} waits for blocker {prereq} — rebase conflict on its files, no attempt charged",
            self.f(),
            self.s.bead
        ));
    }

    /// A session that ends without submitting, when the bead's last fast-tier red named a
    /// compile error and the session never ran `cargo check`, is recorded as a blind rework.
    fn note_blind_rework(&self) {
        let red = self.last_fast_tier_red();
        if !crate::fast_tier::names_compile_error(&red) {
            return;
        }
        let log = self
            .s
            .logf
            .as_deref()
            .and_then(|p| std::fs::read_to_string(saga::saga_path(p)).ok())
            .unwrap_or_default();
        if log.contains("cargo check") || log.contains("build-fence") {
            return;
        }
        self.record_fact(
            fact_kind::BLIND_REWORK,
            "ended without submitting; never ran cargo check against the last fast-tier red",
        );
        self.note("Blind rework: the previous closeout's fast tier named a compile error, and this session ended without submitting or ever running cargo check against it. Reproduce the error first.");
    }

    /// Commits naming this bead between the base and the branch.
    fn has_own_commit(&self) -> bool {
        let o = self.d.git.git(
            &self.s.repo,
            &[
                "log",
                "--format=%s%n%b",
                &format!(
                    "{}..{}",
                    self.base_fq_for(&self.current_stack()),
                    self.s.branch
                ),
            ],
        );
        o.success() && o.stdout.contains(&self.s.bead)
    }

    pub(crate) fn sign_in_reading(
        &self,
        entry: &spira_config::SignInEntry,
    ) -> spira_config::claude_usage::Reading {
        let read_by_tool = self
            .s
            .tool_sign_in
            .as_ref()
            .and_then(|s| s.tool.as_ref())
            .is_some_and(|(_, section)| !section.usage_command.is_empty());
        if read_by_tool {
            spira_config::tool_usage::read(self.run_dir(), &spira_config::tool_usage::key(entry))
                .map(|t| t.reading)
                .unwrap_or_default()
        } else {
            spira_config::claude_usage::read(self.run_dir(), &entry.path).unwrap_or_default()
        }
    }

    fn measure_builder_use(&self) {
        if let Some(entry) = self.running_sign_in() {
            crate::builder_load::finish(
                self.run_dir(),
                &entry.to_string(),
                &self.sign_in_reading(&entry),
                self.conf.i(crate::account_pick::Params::SAMPLES_KEY) as f64,
            );
        }
    }

    /// The sign-in's quota is used up until `at` (epoch; `0` when its message gave no time, then
    /// the provider's window from now): its reading says so, and nothing is free on it until then.
    fn record_used_up(&self, entry: &spira_config::SignInEntry, at: i64) {
        let now = self.now();
        let section = self.s.tool_sign_in.as_ref().and_then(|s| s.tool.as_ref());
        let window = section
            .and_then(|(_, t)| t.quota_window_secs)
            .map_or(spira_config::tool_usage::DEFAULT_QUOTA_WINDOW_SECS, |s| {
                s as i64
            });
        let until = if at > now { at } else { now + window };
        let read_by_tool = section.is_some_and(|(_, t)| !t.usage_command.is_empty());
        let wrote = if read_by_tool {
            spira_config::tool_usage::record_used_up(
                self.run_dir(),
                &spira_config::tool_usage::key(entry),
                until,
                now,
            )
        } else {
            spira_config::claude_usage::record_used_up(self.run_dir(), &entry.path, until, now)
        };
        self.log(&match wrote {
            Ok(()) => format!(
                "CAPACITY: {entry} is used up until {}; one probe is due then",
                util::iso_utc(until)
            ),
            Err(e) => format!(
                "CAPACITY: {entry} used up until {}, not recorded: {e}",
                util::iso_utc(until)
            ),
        });
    }

    pub(crate) fn running_sign_in(&self) -> Option<spira_config::SignInEntry> {
        let (tool, path) = match &self.s.tool_sign_in {
            Some(t) => (t.tool.as_ref()?.0.clone(), t.dir.clone()),
            None => (
                spira_config::CLAUDE_TOOL.to_string(),
                self.s.claude_config_dir.clone()?,
            ),
        };
        Some(spira_config::SignInEntry { tool, path })
    }

    fn alert_sign_in(&self, entry: &spira_config::SignInEntry) {
        let command = format!("dwarf capacity {} {entry}", crate::signed_out::CLEAR_VERB);
        let subj = format!("sign-in {entry} cannot sign in and is out of rotation");
        let body = format!("## Note\nA builder session on {entry} could not sign in. The sign-in is out of rotation for every rune that lists it, with no timed retry. No session or claim was charged to the item.\n\nSign in to it again, then put it back:\n\n    {command}\n");
        let _ = self.d.exec.exec(
            "env",
            &s(&[
                "SPIRA_MAIL_ALLOW_BLOCKING=1",
                "mail",
                "send",
                "concierge",
                "--from",
                "Dwarf <dwarf@spira>",
                "--subject",
                &subj,
                "--kind",
                "question",
                "--default",
                &format!("sign in again, then run: {command}"),
            ]),
            Some(body.into_bytes()),
            None,
        );
    }

    /// The build folder is given back only here: the fast tier compiles in it, and a released
    /// folder may be trimmed or leased to another session.
    pub fn teardown(&mut self, rc: i32) -> i32 {
        let rc = self.settle(rc);
        self.release_build_dir();
        rc
    }

    fn settle(&mut self, rc: i32) -> i32 {
        let mut rc = rc;
        let id = self.s.bead.clone();
        let f = self.rune.name.clone();
        self.stop_heartbeat();
        self.measure_builder_use();
        let lc = self.lc_bead(&id);
        self.s.submitted_at = lc
            .as_ref()
            .filter(|r| r.state == "SUBMITTED")
            .and_then(|r| r.since)
            .filter(|&at| at >= self.s.claimed_at.unwrap_or(0));
        if lc.as_ref().is_some_and(|r| r.working()) {
            self.phase("teardown");
        }
        self.remove_session_containers();
        self.fixture_drop();
        self.remove_tmpdir();
        self.remove_scratch();
        let _ = std::fs::remove_file(self.run_dir().join("dwarf").join(format!("{id}.lease")));
        self.restore_world();
        self.judge_submit_blocked();
        let _ = std::env::set_current_dir(&self.s.repo);
        if self.s.claim_lost {
            return self.finish(rc, "claim-lost");
        }

        // The bead's state is its lifecycle row's, never bd's status (design §3.4, sp-mve9i):
        // `st` is the ledger's word. A session hands its bead on only through the work verbs
        // (every session runs restricted since sp-v62vn), which the disposition reads as
        // `submitted` — there is no "the model closed the bead" branch here any more.
        let st = decide::ledger_word(lc.as_ref()).to_string();
        // Operator-wait is the lifecycle record's (sp-v62vn follow-up): the model asks
        // through `work ask`/`work blocked`, whose broker places an `ask` hold on this bead's
        // row. A pool claim releases a bead already carrying a non-wait hold (run.rs
        // blocking_holds), so its ask hold was placed during this session, or raced the claim
        // unseen when the store could not tell (sp-druc64). One a directed claim inherited
        // counts only once it is raised again.
        let asked = lc.as_ref().is_some_and(|r| {
            r.held("ask")
                && self
                    .s
                    .inherited_ask
                    .is_none_or(|at| r.ask_since != Some(at))
        });
        let disposition = lc.as_ref().and_then(|r| r.disposition.as_deref());
        let disposition_note = lc
            .as_ref()
            .and_then(|r| r.disposition_note.clone())
            .unwrap_or_default();
        let logf = self
            .s
            .logf
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_default();

        let mut i = DispositionIn {
            status: st.clone(),
            session_rc: self.s.session_rc,
            committed: false,
            session_started: self.s.session_started,
            harness_red: self.s.harness_red.is_some(),
            lease_refused: self.s.lease_refused.is_some(),
            result_pending: self.s.result_pending.is_some(),
            ..Default::default()
        };
        let (mut reset, mut thrash_note, mut thrash_tip, mut streak) =
            (String::new(), String::new(), String::new(), 0i64);
        let (mut lapsed_quiet, mut lapsed_last) = (String::new(), String::new());
        let mut unlanded_reason = String::new();
        let work = self.s.work.clone();
        let short_tip = |this: &Self| {
            let o = this.d.git.git(
                work.as_deref().unwrap_or(Path::new(system_paths::DEV_NULL)),
                &["rev-parse", "--short", "HEAD"],
            );
            if o.success() {
                o.text()
            } else {
                "?".into()
            }
        };
        // The cut point of the branch from main; equal to the tip when the item committed nothing.
        let cut_point = |this: &Self| {
            let dir = work.as_deref().unwrap_or(Path::new(system_paths::DEV_NULL));
            let repo_disp = this.s.repo.display().to_string();
            let mut main = spira_config::repos::qualify_base_ref(&this.s.base, &repo_disp);
            if main.is_empty() {
                main = this.s.base.clone();
            }
            let mb = this.d.git.git(dir, &["merge-base", "HEAD", &main]);
            if !mb.success() {
                return String::new();
            }
            let o = this
                .d
                .git
                .git(dir, &["rev-parse", "--short", mb.text().trim()]);
            if o.success() {
                o.text()
            } else {
                String::new()
            }
        };
        // Full hash, matching session_start_tip's own format (sp-1zxru-2) — short_tip's
        // truncated form is for notes/thrash-tip identity, not this equality check.
        let full_tip = |this: &Self| {
            let o = this.d.git.git(
                work.as_deref().unwrap_or(Path::new(system_paths::DEV_NULL)),
                &["rev-parse", "HEAD"],
            );
            if o.success() {
                o.text().trim().to_string()
            } else {
                "?".into()
            }
        };
        let requeue_cause = self.s.requeue_cause.clone();
        // `Some(0)` ("hit, but no
        // resetsAt") still counts as a capacity return — see capacity.rs's own doc.
        let sent_back_why = self.stop.sent_back_why();
        i.sent_back = sent_back_why.is_some();
        let saga = self.s.logf.as_deref().map(saga::saga_path);
        let session =
            ledger::session(saga.as_deref(), &self.conf.trace_mark()).unwrap_or_else(|refusal| {
                self.log(&format!("{f}: {id}: {refusal}"));
                None
            });
        let cr = session.as_deref().and_then(crate::capacity::refused_until);
        let quota_ended = session.as_deref().and_then(crate::capacity::quota_ended);
        let failed_sign_in = session
            .as_deref()
            .filter(|s| decide::sign_in_failed(s))
            .and_then(|_| self.running_sign_in());
        if i.sent_back {
            // the row is already back in the queue: nothing to gather, nothing to charge
        } else if self.s.silent_start {
            i.silent_start = true;
        } else if self.handed_on(&id) {
            i.handed_on = true;
        } else if self.s.usage_refusal.is_some() {
            i.usage_refused = true;
        } else if let Some(r) = cr {
            i.capacity = true;
            reset = r.to_string();
        } else if let Some(secs) = quota_ended.filter(|_| self.running_sign_in().is_some()) {
            i.capacity = true;
            reset = secs.map_or(0, |s| self.now() + s).to_string();
        } else if failed_sign_in.is_some() {
            i.sign_in_failed = true;
        } else if disposition == Some("slain") {
            i.slain = true;
        } else if disposition == Some("thrash") {
            i.thrash = true;
            thrash_note = disposition_note.clone();
            let tip = short_tip(self);
            thrash_tip = own_tip(&tip, cut_point(self).trim());
            let n = if thrash_note.is_empty() {
                "?"
            } else {
                &thrash_note
            };
            streak = self
                .sv(
                    "thrash_streak_bump",
                    &s(&[&id, &tip, n, cut_point(self).trim()]),
                )
                .text()
                .trim()
                .parse()
                .unwrap_or(0);
            i.thrash_charged = streak >= self.conf.i("SPIRA_THRASH_STREAK_CAP");
        } else if disposition == Some("lapsed") {
            i.lapsed = true;
            match disposition_note.split_once('\t') {
                Some((q, l)) => {
                    lapsed_quiet = q.into();
                    lapsed_last = l.into();
                }
                None => {
                    lapsed_quiet = disposition_note.clone();
                    lapsed_last = disposition_note.clone();
                }
            }
        } else if self.ask_blocked(&id) {
            i.decision_blocked = true;
        } else if self.s.session_rc == 124 && !self.s.committed {
            // timeout — decided from session_rc / committed
        } else if requeue_cause.is_some() {
            // a harness requeue — the cause is passed below
        } else if asked {
            i.operator_wait = true;
        } else if self.sv("lc_bead_verified", &s(&[&id])).success() {
            i.submitted = true;
        } else if self.s.logf.as_deref().is_some_and(|log| {
            decide::yielded_headless(&saga::saga_path(log), &self.conf.trace_mark())
        }) {
            i.yield_headless = true;
        } else if !self.s.session_started {
            i.activation = self.activation_during_run();
        } else {
            // The dwarf's own last word, gathered here and used only if the disposition
            // below lands on NoProgress (sp-1zxru) — never consulted for the decision
            // itself, which stays session_outcome's and committed's alone.
            unlanded_reason = decide::last_assistant_text(session.as_deref()).unwrap_or_default();
            i.outcome = Some(decide::session_outcome(session.as_deref()).to_string());
        }
        // SESSION_RC, committed and REQUEUE_CAUSE are passed whatever was gathered, as
        // dwarf.sh passed them; the precedence lives in decide::disposition.
        i.committed = self.s.committed;
        // sp-1zxru-2: THIS session's own tip movement — session_start_tip was read
        // right before the model's turn (run.rs::work); read again now, after it.
        i.tip_moved = decide::tip_moved(&self.s.session_start_tip, &full_tip(self));
        i.requeue_cause = requeue_cause;
        let d = decide::disposition(&i);
        let cause = d.requeue_cause.clone().unwrap_or_default();
        let status = d.ledger_status.clone();
        let thrash_minutes = self.conf.i("SPIRA_THRASH_MINUTES");
        // These two notes carry the reason themselves. Any other disposition can follow a setup
        // failure that came after `session_started` was set but before the launch.
        if !matches!(d.note, NoteKey::PreSession | NoteKey::HarnessRed) {
            if let Some(why) = &self.s.pre_session_why {
                self.note(&format!("Pre-session death (rc={rc}): the dwarf died before its Claude session started.\nReason: {why}"));
            }
        }
        match d.note {
            NoteKey::SentBack => {
                let why = sent_back_why.unwrap_or_default();
                self.note(&format!("Session stopped: this bead was sent back ({why}) after `work submit` while the session still ran. Branch spira/{id} is kept; anything uncommitted is left in the worktree."));
                self.log(&format!("{f}: {id} sent back while the session ran — stopped, nothing released, no attempt charged"));
                return self.finish(rc, &status);
            }
            NoteKey::SilentStart => {
                self.release();
                self.bump_requeue(&cause);
                self.log(&format!(
                    "{f}: {id} released — no launch wrote a first line, no attempt charged"
                ));
                return self.finish(rc, &status);
            }
            NoteKey::HandedOn => {
                self.log(&format!("{f}: {id} is handed on — releasing it"));
                self.release();
                return self.finish(0, &status);
            }
            NoteKey::Capacity => {
                let at: i64 = reset.trim().parse().unwrap_or(0);
                let account = crate::capacity::Account {
                    rune: self.f(),
                    dir: self.s.claude_config_dir.as_deref(),
                    agent: self.s.own_agent.as_deref(),
                };
                let pause = account.pause_file(&self.conf);
                let scope = account.scope();
                let listed = self.running_sign_in();
                if let Some(entry) = &listed {
                    self.record_used_up(entry, at);
                } else if let Some(line) = crate::capacity::pause_set_in(
                    &pause,
                    scope.as_deref(),
                    &self.conf.ledger(),
                    self.now(),
                    self.conf.capacity_backoff(),
                    at,
                    &id,
                    &self.bus,
                ) {
                    self.log(&line);
                }
                self.release();
                self.bump_requeue(&cause);
                self.note(&match listed {
                    Some(entry) => format!("Returned unchanged by dwarf: the quota of {entry} was used up mid-session, so this bead was never judged. No attempt was charged and nothing about the work is implied. The sign-in has no room until its reset; the bead is claimable now, on another sign-in."),
                    None => "Returned unchanged by dwarf: the account's capacity window was spent mid-session, so this bead was never judged. No attempt was charged and nothing about the work is implied. Calling is paused until the window reopens.".to_string(),
                });
                self.log(&format!("{f}: {id} returned unchanged — the account ran out of capacity, no attempt charged"));
                return self.finish(rc, &status);
            }
            NoteKey::UsageRefused => {
                let entry = self
                    .running_sign_in()
                    .map_or("the sign-in".to_string(), |e| e.to_string());
                let why = usage_why(self.s.usage_refusal.as_ref());
                self.release();
                self.bump_requeue(&cause);
                self.note(&format!("Returned unchanged by dwarf: the box on {entry} started no session because {why}. No attempt was charged, nothing about the work is implied, and the item is claimable now."));
                self.log(&format!("{f}: {id} returned unchanged — {entry}: {why}; no session started, no attempt charged"));
                return self.finish(rc, &status);
            }
            NoteKey::SignIn => {
                let Some(entry) = failed_sign_in else {
                    return self.finish(rc, &status);
                };
                self.d.exec.exec(
                    "spira-lc",
                    &s(&[
                        "disposition",
                        &id,
                        "signin",
                        &format!("{entry} could not sign in"),
                        &self.s.holder,
                    ]),
                    None,
                    None,
                );
                self.release();
                self.bump_requeue(&cause);
                let first = crate::signed_out::set(
                    &self.conf.capacity_pause(),
                    &entry,
                    &crate::util::iso_utc(self.now()),
                )
                .unwrap_or_else(|e| {
                    self.log(&format!(
                        "{f}: {entry} could not be marked out of rotation: {e}"
                    ));
                    true
                });
                if first {
                    self.alert_sign_in(&entry);
                }
                self.log(&format!("{f}: {id} released — {entry} could not sign in and is out of rotation; no session or claim charged"));
                return self.finish(rc, &status);
            }
            NoteKey::Slain => {
                self.release();
                self.bump_requeue(&cause);
                if self.checkpoint_across_stop() {
                    self.log(&format!(
                        "{f}: {id} slain by a world stop — checkpointed, no attempt charged"
                    ));
                    return self.finish(rc, &status);
                }
                let why = if disposition_note.trim().is_empty() {
                    "no reason was recorded with the stop request"
                } else {
                    disposition_note.as_str()
                };
                self.note(&format!(
                    "Session stopped: {} ({}) at {}. Reason: {why}. Released, no attempt charged.",
                    self.s.dwarf,
                    self.s.holder,
                    crate::util::iso_utc(self.now())
                ));
                self.log(&format!("{f}: {id} slain — released, no attempt charged"));
                return self.finish(rc, &status);
            }
            NoteKey::ThrashCharged => {
                self.release();
                self.bump_requeue(&cause);
                let n = if thrash_note.is_empty() {
                    "?"
                } else {
                    &thrash_note
                };
                self.note(&format!("STICKING POINT: {n}\n\nRequeued (thrash): the deliverable did not move for {thrash_minutes}m while turns advanced, and this is the {streak}th consecutive thrash with branch {} {} — nothing has been committed since the last one. An attempt IS charged this time: the sticking point above is the next dwarf's first move, not something to rediscover by reading back through this bead's notes.", self.s.branch, stuck_at(&thrash_tip)));
                self.log(&format!("{f}: {id} thrash-requeued — attempt charged (streak {streak}, {} unchanged; last: {n})", stuck_at(&thrash_tip)));
                return self.finish(rc, &status);
            }
            NoteKey::Thrash => {
                self.release();
                self.bump_requeue(&cause);
                let n = if thrash_note.is_empty() {
                    "?"
                } else {
                    &thrash_note
                };
                self.note(&format!("Requeued (thrash): the deliverable did not move for {thrash_minutes}m while turns advanced. Last action: {n}. No attempt charged — the next dwarf should start from this sticking point."));
                self.log(&format!("{f}: {id} thrash-requeued — no attempt charged (streak {streak}, {}; last: {n})", stuck_at(&thrash_tip)));
                return self.finish(rc, &status);
            }
            NoteKey::Lapsed => {
                let q = if lapsed_quiet.is_empty() {
                    "?"
                } else {
                    &lapsed_quiet
                };
                let l = if lapsed_last.is_empty() {
                    "?"
                } else {
                    &lapsed_last
                };
                self.sdo("bump_lapsed", &s(&[&id, l]));
                let tip = short_tip(self);
                self.sdo("write_lapse_record", &s(&[&id, q, l, &tip]));
                self.note(&format!("Lease lapsed: the trace was silent for {q}s (limit {}s). Last: {l}. Branch spira/{id} preserved. Attempt 2 should start from where attempt 1 wedged.", self.rune.lease_seconds()));
                self.log(&format!(
                    "{f}: {id} lease lapsed — attempt charged (quiet {q}s)"
                ));
                self.release();
                return self.finish(rc, &status);
            }
            NoteKey::DecisionBlocked => {
                self.release();
                self.bump_requeue(&cause);
                let ask = self.conf.ask_label();
                self.note(&format!("Released by dwarf: blocked on an open decision bead ({ask} label) — waiting for operator input. No attempt charged; the bead becomes ready when the decision is resolved."));
                self.log(&format!(
                    "{f}: {id} has open decision blocker — released, no attempt charged"
                ));
                return self.finish(rc, &status);
            }
            NoteKey::Timeout => {
                let t = self
                    .rune
                    .timeout_seconds
                    .map(|t| t.to_string())
                    .unwrap_or_else(|| "?".into());
                self.note(&format!("Timeout: the session was killed by the lane cap ({t}s) with nothing committed. This is the harness's clock ending the turn, not a verdict about the work. No attempt charged."));
                self.log(&format!("{f}: {id} timed out — no attempt charged"));
                self.release();
                self.bump_requeue(&cause);
                return self.finish(rc, &status);
            }
            NoteKey::Requeue => {
                self.bump_requeue(&cause);
                let n = self.sv("requeues_of", &s(&[&id])).text();
                self.note(&format!("Requeue {n} ({cause}): {} The session did the work and closed the bead; the harness put it back. NO attempt was charged and nothing about the work is implied.", self.s.requeue_why));
                self.log(&format!(
                    "{f}: {id} requeued by the harness ({cause}, count {n}) — no attempt charged"
                ));
                self.release();
                return self.finish(rc, &status);
            }
            NoteKey::OperatorWait => {
                self.bump_requeue(&cause);
                self.note("Released by dwarf: the session asked a question (work ask or work blocked) and exited awaiting the answer; the bead's lifecycle row carries the ask hold. No attempt charged; the bead becomes claimable when the reply lifts the hold.");
                self.log(&format!("{f}: {id} operator-wait — asked a question (ask hold on the row), released, no attempt charged"));
                self.release();
                return self.finish(rc, &status);
            }
            NoteKey::Submitted => {
                if self.has_own_commit() {
                    if let Some(prev) = self.unchanged_tip_red() {
                        let tip = self.head_tip();
                        let red = crate::fast_tier::Red { harness: false, killed_by: None, could_not_run: false, text: format!("resubmitted tip {tip} unchanged since its fast-tier red; change the tip before submitting. That red:\n{prev}") };
                        self.refuse_handoff(&red);
                        return self.finish(rc, "open");
                    }
                    if let Some(red) = self.fast_tier_red() {
                        if crate::fast_tier::certify_anyway(&red) {
                            let first = red.text.lines().next().unwrap_or_default();
                            self.log(&format!("{f}: {id} fast tier cut short — {first}; dwarf signalled: {:?} — handed to certification, no attempt charged", self.stop.signalled()));
                            let kept = self.keep_fast_tier_output(&red);
                            self.note(&format!("Fast tier was killed or could not run, so it did not judge the branch ({first}); certification judges it. {kept}"));
                        } else {
                            if let Some((prereq, tip)) = self.conflicting_blocker(&red) {
                                self.wait_for_blocker(&prereq, &tip, &red);
                                return self.finish(rc, "open");
                            }
                            self.refuse_handoff(&red);
                            return self.finish(rc, "open");
                        }
                    }
                }
                self.note(&format!("{} and marked submitted; the landing pass closes this bead when it lands, citing the merge commit. No attempt charged.", bead::HARNESS_SUBMIT_NOTE));
                self.log(&format!("{f}: {id} submitted — no attempt charged"));
                self.release();
                // The dwarf exits with its own rc (0: the bead was handed on, so the unit never
                // goes FAILED), but the ledger's `done` line records the MODEL's real exit code
                // (UC-dwarf-execution-18) — a session that submitted and then exited 1 is a fact
                // the ledger keeps, not one the dwarf's success erases.
                self.remove_identity();
                self.ledger_done(self.s.session_rc, &status);
                return rc;
            }
            NoteKey::YieldHeadless => {
                self.note("Yield-headless: the session ended its turn waiting for a background task notification. This session runs headless — there is no notification channel, so the session terminated and its background tasks were killed. Attempt charged; commit before any long step rather than backgrounding and yielding.");
                self.log(&format!("{f}: {id} yield-headless — ended turn waiting for background task, attempt charged"));
                self.release();
                return self.finish(rc, &status);
            }
            NoteKey::ResultPending => {
                let why = self.s.result_pending.clone().unwrap_or_default();
                let said = if self.stop.result_synced() {
                    format!("The session's result was synced to Home and its submit is not yet applied ({why}); its attempt holds the submit pending under the same claim and the harness sends it until it is answered. The item is not released and no attempt is charged.")
                } else {
                    format!("The session's result could not be synced to Home ({why}); its attempt holds it pending under the same claim and the harness imports and submits it once the sync settles. The item is not released and no attempt is charged.")
                };
                self.note(&said);
                self.log(&format!(
                    "{f}: {id} result pending — {why}; claim kept, no attempt charged"
                ));
                return self.finish(rc, &status);
            }
            NoteKey::LeaseRefused => {
                let why = self.s.lease_refused.clone().unwrap_or_default();
                // The claim is already on the events trail; unexempted, the next one charges it.
                self.bump_requeue(&cause);
                self.release();
                self.note(&format!("Released by dwarf: repo:{}'s build folders were all leased, so no session started. No attempt was charged and nothing about the work is implied; the bead is claimable again once a folder is released.", self.s.repo_name));
                self.log(&format!("{f}: {id} {why} — released, no attempt charged"));
                return self.finish(rc, &status);
            }
            NoteKey::HarnessRed => {
                let why = self.s.harness_red.clone().unwrap_or_default();
                let (happened, fixed) = if self.s.session_broke {
                    ("the session ended", "the harness fault is fixed")
                } else {
                    (
                        "the dwarf could not start its session",
                        "the harness config is fixed",
                    )
                };
                if rc == 0 {
                    rc = 1;
                }
                self.bump_requeue(&cause);
                self.release();
                let rc = self.finish(rc, &status);
                let threshold = self.conf.i("SPIRA_RAPID_RECUR_THRESHOLD");
                let lines = self.recent_done_lines(&id, threshold.max(0) as usize);
                let streak = decide::harness_red_streak(
                    &lines.iter().map(String::as_str).collect::<Vec<_>>(),
                );
                if threshold <= 0 || streak < threshold {
                    self.note(&format!("Harness red (rc={rc}): {happened} — {why}. NO attempt was charged and nothing about the work is implied; this repeats until {fixed}."));
                    self.log(&format!(
                        "{f}: {id} harness red (rc={rc}): {why} — no attempt charged"
                    ));
                    return rc;
                }
                if self.lc_bead(&id).is_some_and(|r| r.held("ask")) {
                    self.note(&format!("Harness red (rc={rc}): {happened} — {why}. NO attempt was charged. The row already carries an ask hold, so no further ask was filed."));
                    return rc;
                }
                let first: String = why
                    .lines()
                    .next()
                    .unwrap_or("")
                    .trim()
                    .chars()
                    .take(200)
                    .collect();
                let (subj, failed) = if self.s.session_broke {
                    (
                        format!("harness red: {f} session on {id} ended: {first}"),
                        format!("{id} had {streak} harness reds in a row; in the last the session ended:"),
                    )
                } else {
                    (
                        format!("harness red: {f} cannot start {id}: {first}"),
                        format!("{id} failed to start its session {streak} times in a row with a harness red; the last failure was:"),
                    )
                };
                let body = format!("## Note\n{failed}\n\n{why}\n\nNo attempt was charged for any of them. The bead is held and is not claimable again until the hold is lifted.\n");
                let _ = self.d.exec.exec(
                    "env",
                    &s(&[
                        "SPIRA_MAIL_ALLOW_BLOCKING=1",
                        "mail",
                        "send",
                        "concierge",
                        "--from",
                        "Dwarf <dwarf@spira>",
                        "--subject",
                        &subj,
                        "--kind",
                        "question",
                        "--default",
                        "fix the harness fault named above, then lift the hold",
                        "--bead",
                        &id,
                    ]),
                    Some(body.into_bytes()),
                    None,
                );
                let held = self.hold_unless_terminal(
                    &id,
                    "manual",
                    &format!("harness-red streak {streak}: {first}"),
                    "dwarf",
                    &["--purpose", "sequence"],
                );
                if let Some(held) = held.filter(|h| h.code != 0) {
                    self.log(&format!(
                        "{f}: {id} manual hold refused (rc={}): {}",
                        held.code,
                        held.stdout.trim()
                    ));
                }
                self.note(&format!("Harness red (rc={rc}): {happened} — {why}. After {streak} consecutive harness reds the bead is held and the Concierge asked; it is not claimable again until the hold is lifted. NO attempt was charged."));
                self.log(&format!("{f}: {id} harness red streak {streak}/{threshold}: {first} — held, Concierge asked, no attempt charged"));
                return rc;
            }
            NoteKey::ActivationStopped => {
                let sha = i.activation.clone().unwrap_or_default();
                self.bump_requeue(&cause);
                self.release();
                self.note(&format!("Stopped by release activation {sha} before its session started. Released, no attempt charged."));
                self.log(&format!("{f}: {id} stopped by release activation {sha} before its session started — released, no attempt charged"));
                return self.finish(rc, &status);
            }
            NoteKey::PreSession => {
                if rc == 0 {
                    rc = 1;
                }
                let why = pre_session_reason(self.s.pre_session_why.as_deref());
                self.note(&format!("Pre-session death (rc={rc}): the dwarf died during setup before its Claude session started. Attempt charged — this failure repeats until the box state changes.{why}"));
                self.log(&format!(
                    "{f}: {id} pre-session death (rc={rc}) — attempt charged"
                ));
                self.release();
                return self.finish(rc, &status);
            }
            NoteKey::Unlanded => {
                let o = i.outcome.clone().unwrap_or_default();
                self.note_blind_rework();
                self.note(&format!("Unlanded ({o}): the session ran to its own end and left this bead open. That is a verdict about the work; the next claim counts toward the poison threshold via the events trail."));
                self.log(&format!("{f}: {id} not closed ({o}), released"));
                self.release();
            }
            // sp-1zxru: ran to its own end, left the bead in_progress, but nothing it
            // did moved the branch. This is the harness's loop (law-attempts-count-
            // the-harness), not a judged attempt — release() alone would put it right
            // back in front of the next call (dwarf-ledger.log: resumed every ~75s).
            // Reuses the thrash streak (same own-work-keyed counter thrash_streak_bump
            // already maintains) to tell "stuck again on the same own work" from "moved
            // on", and bump_requeue's exempt cause so the events fold never charges it
            // or lets CHECK 4 count it toward the attempts ask.
            NoteKey::NoProgress => {
                let o = i.outcome.clone().unwrap_or_default();
                let real_tip = short_tip(self);
                let base = cut_point(self);
                let tip = own_tip(&real_tip, base.trim());
                let reason = {
                    let r = unlanded_reason.trim().lines().next().unwrap_or("").trim();
                    let r: String = r.chars().take(300).collect();
                    if r.is_empty() {
                        "no reason given".to_string()
                    } else {
                        r
                    }
                };
                self.report_refused_submit(&id, &reason);
                let streak: i64 = self
                    .sv(
                        "thrash_streak_bump",
                        &s(&[&id, &real_tip, &reason, base.trim()]),
                    )
                    .text()
                    .trim()
                    .parse()
                    .unwrap_or(0);
                let cap = self.conf.i("SPIRA_THRASH_STREAK_CAP");
                self.bump_requeue(&cause);
                self.release();
                if streak >= cap {
                    let subj = format!("dwarf cannot progress: {reason}");
                    let body = format!(
                        "## Note\n{id} has made no progress across {streak} consecutive no-progress exits, branch {} {}. Each exit was held for a backoff instead of resumed, and no attempt was charged for any of them. The dwarf's own last word: {reason}\n\nChange the approach, split the bead, or drop it. This bead is blocked on this question until it is closed.\n",
                        self.s.branch,
                        stuck_at(&tip)
                    );
                    // A question with a blocking edge: the bead is unclaimable until the
                    // Concierge answers (law-a-retry-must-change-an-input).
                    let _ = self.d.exec.exec(
                        "env",
                        &s(&[
                            "SPIRA_MAIL_ALLOW_BLOCKING=1",
                            "mail",
                            "send",
                            "concierge",
                            "--from",
                            "Dwarf <dwarf@spira>",
                            "--subject",
                            &subj,
                            "--kind",
                            "question",
                            "--default",
                            "split or drop the bead; it cannot progress with unchanged inputs",
                            "--bead",
                            &id,
                        ]),
                        Some(body.into_bytes()),
                        None,
                    );
                    let why = format!("no-progress streak {streak}, {}: the Concierge lifts this once the bead's inputs have changed ({reason})", stuck_at(&tip));
                    let held = self.hold_unless_terminal(
                        &id,
                        "manual",
                        &why,
                        "dwarf",
                        &["--purpose", "sequence"],
                    );
                    if let Some(held) = held.filter(|h| h.code != 0) {
                        self.log(&format!(
                            "{f}: {id} manual hold refused (rc={}): {}",
                            held.code,
                            held.stdout.trim()
                        ));
                    }
                    self.note(&format!("{}{o}): {reason}\n\nAfter {streak} consecutive no-progress exits ({}), routed to the Concierge as a blocking question: the bead is not claimable again until it is answered. No attempt charged.", bead::HARNESS_NO_PROGRESS_NOTE, stuck_at(&tip)));
                    self.log(&format!("{f}: {id} no-progress streak {streak}/{cap}, {} — routed to the Concierge, no attempt charged", stuck_at(&tip)));
                } else {
                    let backoff_min = decide::no_progress_backoff_minutes(streak);
                    let until_epoch = self.now() + backoff_min * 60;
                    let until = util::iso_utc(until_epoch);
                    // A timed `wait` hold on the lifecycle row: claim reads the expiry from its
                    // reason, so nothing has to lift it and no bd status or defer is written.
                    let held = self.hold_unless_terminal(
                        &id,
                        "wait",
                        &format!(
                            "{} no-progress: {reason}",
                            spira_store::lc_state::snooze_reason(until_epoch)
                        ),
                        "dwarf",
                        &[],
                    );
                    if let Some(held) = held.filter(|h| h.code != 0) {
                        self.log(&format!(
                            "{f}: {id} snooze hold refused (rc={}): {}",
                            held.code,
                            held.stdout.trim()
                        ));
                    }
                    self.note(&format!("{}{o}): {reason}\n\nHeld for {backoff_min}m (no-progress streak {streak}, {}) — not re-claimed until {until}. No attempt charged.", bead::HARNESS_NO_PROGRESS_NOTE, stuck_at(&tip)));
                    self.log(&format!("{f}: {id} no-progress streak {streak}, {} — held {backoff_min}m until {until}, no attempt charged", stuck_at(&tip)));
                }
            }
            NoteKey::NotJudged => {
                let o = i.outcome.clone().unwrap_or_default();
                self.bump_requeue(&cause);
                let red = if o == "refused" {
                    format!(
                        "Harness red (session exit rc={}, no transcript). ",
                        self.s.session_rc
                    )
                } else {
                    String::new()
                };
                self.note(&format!("{red}Not judged ({o}): the worker did not survive to judge this bead, so NO attempt was charged and nothing about the work is implied. See {logf}."));
                self.log(&format!(
                    "{f}: {id} never judged ({o}) — no attempt charged"
                ));
                self.release();
            }
        }

        let final_rc = self.s.session_rc;
        self.remove_identity();
        self.ledger_done(final_rc, if st.is_empty() { "?" } else { &st });
        final_rc
    }

    fn owns_identity(&self, p: &Path) -> bool {
        if let Ok(raw) = std::fs::read_to_string(strand::probe::session_file(p)) {
            let recorded = raw.trim();
            if !recorded.is_empty() && recorded != self.s.holder {
                return false;
            }
        }
        if let Ok(raw) = std::fs::read_to_string(p) {
            let recorded = raw.trim();
            if !recorded.is_empty() && recorded != self.pid.to_string() {
                return false;
            }
        }
        true
    }

    pub(crate) fn remove_identity(&self) {
        if let Some(p) = &self.s.pidfile {
            if self.owns_identity(p) {
                let _ = std::fs::remove_file(p);
                let _ = std::fs::remove_file(strand::probe::session_file(p));
                let _ = std::fs::remove_file(strand::probe::lease_file(p));
                let _ = std::fs::remove_file(p.with_extension("name"));
                let _ = std::fs::remove_file(unit_model::fleet::start_record(p));
            }
        }
        let mail = self.conf.s("SPIRA_MAIL");
        if !self.s.bead.is_empty() {
            let o = self.d.exec.exec(
                "bead.sh",
                &s(&["amend", "--settle", &self.s.bead]),
                None,
                None,
            );
            if o.code != 0 {
                self.log(&format!(
                    "{}: {}: amendments not settled: bead.sh amend --settle exit {}: {}",
                    self.f(),
                    self.s.bead,
                    o.code,
                    o.stderr.trim().replace('\n', "; ")
                ));
            }
            crate::mailbox::close(&mail, &self.s.bead);
        }
    }

    /// The sha of a release activation that was running at any moment of this dwarf's life.
    fn activation_during_run(&self) -> Option<String> {
        let state = release::deploy::state_dir(self.run_dir());
        let at = |t: i64| u64::try_from(t).unwrap_or(0);
        match release::waiting::ran_between(&state, at(self.t0), at(self.now())) {
            Ok(sha) => sha,
            Err(e) => {
                self.log(&format!("{}: activation record unreadable: {e}", self.f()));
                None
            }
        }
    }

    /// The disposition branches that `exit $rc` inside the case: identity removed LAST, then
    /// the ledger line.
    fn finish(&self, rc: i32, status: &str) -> i32 {
        // dwarf.sh exited inside the case without removing the pidfile or the mailbox; the
        // pidfile is removed here after every bead operation (DESIGN.md §2.10.7).
        self.remove_identity();
        self.ledger_done(rc, status);
        self.wake_ship_pass();
        rc
    }

    /// A session's end wakes one detached pass, in a unit of its own so it outlives this one.
    /// Off while `SPIRA_LAKE_URL` is empty.
    fn wake_ship_pass(&self) {
        if self.conf.or("SPIRA_LAKE_URL", "").is_empty() {
            return;
        }
        let Ok(env) = spira_config::release_env::dwarf_unit_env() else {
            return;
        };
        let Ok(mut argv) = crate::direct::call_flags(&env, &runtime::units::UnitProps::default())
        else {
            return;
        };
        let exe = std::env::current_exe()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|_| "dwarf".into());
        let mut head = s(&["--user", "--collect", "--quiet"]);
        head.push(format!("--unit=spira-ship-pass-{}", self.now()));
        head.append(&mut argv);
        head.extend([exe, "ship-pass".to_string()]);
        let o = self.d.exec.exec("systemd-run", &head, None, None);
        if !o.success() {
            self.log(&format!("{}: ship-pass did not start", self.f()));
        }
    }
}

fn pre_session_reason(why: Option<&str>) -> String {
    why.map(|w| format!("\nReason: {w}")).unwrap_or_default()
}

/// How a streak identity reads in a note or log line.
fn stuck_at(identity: &str) -> String {
    if identity.is_empty() {
        "no commits of its own".into()
    } else {
        format!("stuck at {identity}")
    }
}

/// The branch's own tip, or empty when it has no commit beyond the base it was cut from.
fn own_tip(tip: &str, base: &str) -> String {
    let known = |t: &str| !t.is_empty() && t != "?";
    if known(tip) && known(base) && tip == base {
        String::new()
    } else {
        tip.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(taqz5tw)]
    #[test]
    fn two_beads_refused_inside_the_window_are_one_page_naming_the_latest_first() {
        let log = "2027-01-15T07:55:00Z SUBMIT REFUSED sp-b: work submit refuses\n\
                   2027-01-15T08:00:00Z SUBMIT REFUSED sp-a: work submit refuses for good\n";
        let page = page_over(log, "2027-01-15T07:50:00Z").expect("two beads are a page");
        assert_eq!(page, "P0 SUBMIT BLOCKED: work submit refused for sp-a and sp-b within 10 minutes: work submit refuses for good");
        assert_eq!(
            page_over(log, "2027-01-15T07:56:00Z"),
            None,
            "a refusal before the window is not a second bead"
        );
    }

    #[test_id(t2bdp19)]
    #[test]
    fn removing_the_session_tmpdir_leaves_a_newer_sibling_of_the_same_user_alone() {
        let dir = testkit::TempDir::new("sweep");
        let own = dir.path().join("sp-x-123");
        let sibling = dir.path().join("tl-run.7m7bqt");
        std::fs::create_dir_all(own.join("a")).unwrap();
        std::fs::write(own.join("a/f"), vec![0u8; 4096]).unwrap();
        std::fs::create_dir_all(&sibling).unwrap();
        std::fs::write(sibling.join("conf"), "x").unwrap();
        let bytes = remove_session_tmpdir(&own);
        assert!(bytes >= 4096);
        assert!(!own.exists());
        assert!(sibling.join("conf").is_file());
    }

    #[test_id(txkp39h)]
    #[test]
    fn a_read_only_staged_tree_in_the_session_tmpdir_is_removed() {
        use std::os::unix::fs::PermissionsExt;
        let dir = testkit::TempDir::new("ro");
        let staged = dir.path().join("t/db11/bin");
        std::fs::create_dir_all(&staged).unwrap();
        std::fs::write(staged.join("f"), "x").unwrap();
        std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o555)).unwrap();
        remove_session_tmpdir(&dir.path().join("t"));
        assert!(!dir.path().join("t").exists());
    }

    #[test_id(tze7y6w)]
    #[test]
    fn a_symlink_in_the_session_tmpdir_is_unlinked_not_followed() {
        let dir = testkit::TempDir::new("link");
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("keep"), "x").unwrap();
        let own = dir.path().join("own");
        std::fs::create_dir_all(&own).unwrap();
        std::os::unix::fs::symlink(&outside, own.join("l")).unwrap();
        remove_session_tmpdir(&own);
        assert!(!own.exists());
        assert!(outside.join("keep").is_file());
    }

    #[test_id(td4vv2b)]
    #[test]
    fn the_session_tmpdir_lies_inside_the_worktree() {
        let w = Path::new("w/wt");
        assert!(Run::session_tmpdir(w).starts_with(w));
    }

    #[test_id(t1vmp6x)]
    #[test]
    fn making_the_session_tmpdir_writes_a_self_ignoring_gitignore_and_keeps_an_existing_one() {
        let dir = testkit::TempDir::new("gi");
        Run::make_session_tmpdir(dir.path()).unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.path().join(".runtime/.gitignore")).unwrap(),
            "*\n"
        );
        let kept = testkit::TempDir::new("gi");
        std::fs::create_dir(kept.path().join(".runtime")).unwrap();
        std::fs::write(kept.path().join(".runtime/.gitignore"), "other\n").unwrap();
        Run::make_session_tmpdir(kept.path()).unwrap();
        assert_eq!(
            std::fs::read_to_string(kept.path().join(".runtime/.gitignore")).unwrap(),
            "other\n"
        );
    }

    #[test_id(tabf5za)]
    #[test]
    fn a_session_tmpdir_that_cannot_be_created_is_reported_with_its_path() {
        let dir = testkit::TempDir::new("blocked");
        std::fs::write(dir.path().join(".runtime"), "a file, not a directory").unwrap();
        let (path, _) = Run::make_session_tmpdir(dir.path()).unwrap_err();
        assert!(path.starts_with(dir.path()));
        let ok = testkit::TempDir::new("ok");
        assert!(Run::make_session_tmpdir(ok.path()).unwrap().is_dir());
    }
}
