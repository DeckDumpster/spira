//! Which bead, and the atomic claim of it (DESIGN.md §4.1).
//!
//! Ranking is `spira-claim`'s: the ready set goes to it on STDIN and the epic lookup and the
//! resumable set in FILES — never argv (sp-o4trx: the claim outage was argv E2BIG). The one
//! thing left here is resumability, which needs the repo map and git and which spira-claim
//! by design leaves to its caller. Nothing in this module knows about briefs or runes
//! (sp-f0qhr).

use crate::bd::BeadRow;
use crate::ports::{Exec, Git};
use crate::util::Out;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// One `spira-claim select --top-tier` line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TierLine {
    pub id: String,
    pub branch: String,
    pub repo: String,
    pub eprio: String,
    pub estarted: String,
    pub bprio: String,
}

pub fn parse_tier(text: &str) -> Vec<TierLine> {
    text.lines()
        .filter_map(|l| {
            let p: Vec<&str> = l.split('|').collect();
            if p.len() < 6 || p[0].is_empty() {
                return None;
            }
            Some(TierLine {
                id: p[0].into(),
                branch: p[1].into(),
                repo: p[2].into(),
                eprio: p[3].into(),
                estarted: p[4].into(),
                bprio: p[5].into(),
            })
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Selection {
    /// Ranked ids, best first, and which of them are resumable (and the tier label).
    Ranked {
        ids: Vec<String>,
        resumable: Vec<String>,
        tier: Option<String>,
    },
    /// A lookup or rank that never completed: `awake <f> claim-error <why>`, exit 1.
    ClaimError { log: String, ledger: String },
}

pub struct Selector<'a> {
    pub exec: &'a dyn Exec,
    pub git: &'a dyn Git,
    pub claim_bin: &'a str,
    pub rune: &'a str,
    pub scratch: &'a Path,
    pub pid: u32,
    /// spira_config::repos (sp-o88bx, "wave 4.12") in-process, instead of the
    /// `_dwarf_repo_info` bash seam this used to shell into.
    pub repos: &'a spira_config::repos::Registry,
}

impl Selector<'_> {
    fn file(&self, stem: &str) -> PathBuf {
        self.scratch.join(format!(".{stem}.{}", self.pid))
    }

    fn select_args(&self, base: &[&str]) -> Vec<String> {
        // The ready set is the machine's: `select` judges blockers by its rows too
        // (`--blockers machine`), the rule the ready set was built with (sp-s9675.2).
        let mut a = crate::ports::s(base);
        a.extend(crate::ports::s(&["--blockers", "machine"]));
        a
    }

    pub fn select(&self, ready_json: &str) -> Selection {
        let ready = ready_json.as_bytes().to_vec();
        let lk = self.exec.exec(
            self.claim_bin,
            &["epics".to_string()],
            Some(ready.clone()),
            None,
        );
        if !lk.success() {
            return Selection::ClaimError {
                log: format!(
                    "{}: claim-error epic_parent_lookup failed (rc={}) — not reporting idle for a lookup that never completed",
                    self.rune, lk.code
                ),
                ledger: format!("claim-error epic_parent_lookup failed rc={}", lk.code),
            };
        }
        let lk_file = self.file("epic-lookup");
        let rs_file = self.file("resumable");
        let _ = std::fs::write(&lk_file, lk.stdout.as_bytes());
        let lkf = lk_file.display().to_string();

        // The top tier only: resumability costs one git process per candidate.
        let tier = self.exec.exec(
            self.claim_bin,
            &self.select_args(&["select", "--rune", self.rune, "--epics", &lkf, "--top-tier"]),
            Some(ready.clone()),
            None,
        );
        let band = if tier.success() {
            parse_tier(&tier.stdout)
        } else {
            Vec::new()
        };
        let (resumable, tier_label) = self.resumable(&band);

        let _ = std::fs::write(&rs_file, resumable.join(","));
        let rsf = rs_file.display().to_string();
        let ranked = self.exec.exec(
            self.claim_bin,
            &self.select_args(&[
                "select",
                "--rune",
                self.rune,
                "--epics",
                &lkf,
                "--resumable",
                &rsf,
            ]),
            Some(ready),
            None,
        );
        let _ = std::fs::remove_file(&lk_file);
        let _ = std::fs::remove_file(&rs_file);
        if !ranked.success() {
            return Selection::ClaimError {
                log: format!(
                    "{}: claim-error epic_rank_rows failed (rc={}) — not reporting idle for a rank that never completed",
                    self.rune, ranked.code
                ),
                ledger: format!("claim-error epic_rank_rows failed rc={}", ranked.code),
            };
        }
        let ids = ranked
            .stdout
            .lines()
            .filter_map(|l| l.split('\t').nth(5))
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect();
        Selection::Ranked {
            ids,
            resumable,
            tier: tier_label,
        }
    }

    /// Every top-tier candidate whose branch is ahead of its base — all of them, not just the
    /// first, so a lost race falls through to the next resumable one (sp-3ntca).
    fn resumable(&self, band: &[TierLine]) -> (Vec<String>, Option<String>) {
        if band.is_empty() {
            return (Vec::new(), None);
        }
        let mut names: Vec<String> = band.iter().map(|t| t.repo.clone()).collect();
        names.sort();
        names.dedup();
        // `_dwarf_repo_info <names…>`: root + base ref per name, skipping any name whose
        // root does not resolve to a real checkout — same filter the bash composite made.
        let repos: BTreeMap<String, (String, String)> = names
            .iter()
            .filter_map(|n| {
                let root = self.repos.root(n)?;
                if !Path::new(&root).join(".git").exists() {
                    return None;
                }
                let base = spira_config::repos::landref(self.repos, &root).unwrap_or_default();
                Some((n.clone(), (root, base)))
            })
            .collect();
        let (mut ids, mut label) = (Vec::new(), None);
        for t in band {
            let br = if t.branch.is_empty() {
                format!("spira/{}", t.id)
            } else {
                t.branch.clone()
            };
            let Some((root, base)) = repos.get(&t.repo) else {
                continue;
            };
            if base.is_empty() {
                continue;
            }
            let n = self.git.git(
                Path::new(root),
                &["rev-list", "--count", &format!("{base}..{br}")],
            );
            let n: i64 = if n.success() {
                n.text().trim().parse().unwrap_or(0)
            } else {
                0
            };
            if n > 0 {
                ids.push(t.id.clone());
                label = Some(format!(
                    "P{}{}/P{}",
                    t.eprio,
                    if t.estarted == "0" { "/started" } else { "" },
                    t.bprio
                )); // not a path: a priority label
            }
        }
        (ids, label)
    }
}

/// The claim loop's result.
#[derive(Debug, Clone, PartialEq)]
pub struct Claimed {
    pub id: String,
    pub repo: String,
    pub row: BeadRow,
    pub raw: String,
}

/// One attempt's answer, spira-lc's own exit codes: 0 applied, 3 refused, else cannot tell.
pub const LC_APPLIED: i32 = 0;
pub const LC_REFUSED: i32 = 3;

/// The row was read before any Claim and is no longer READY/REWORK: another dwarf holds it,
/// so no Claim was sent and nothing is released.
pub const LC_TAKEN: i32 = 4;

/// Held while one dwarf of a rune reads the ready set, ranks it and claims, so the next dwarf
/// of that rune reads a set that already shows this dwarf's claim.
pub struct Turn(#[allow(dead_code)] std::fs::File);

/// The rune's turn, or `None` when it stays taken for `deadline` (or the lock file cannot be
/// opened): the caller then claims unserialised and the store's compare-and-set stays the
/// authority. A helper thread blocks on the lock; a turn that arrives after the deadline is
/// dropped by that thread, never held.
pub fn take_turn(dir: &Path, rune: &str, deadline: Duration) -> Option<Turn> {
    use std::os::fd::AsRawFd;
    let f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join(format!(".claim-turn.{rune}")))
        .ok()?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        // SAFETY: flock on a descriptor this thread owns.
        if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX) } == 0 {
            let _ = tx.send(Turn(f));
        }
    });
    rx.recv_timeout(deadline).ok() // clock-safe: caps the wait for the lock, the signal
}

/// Sends the Claim `send` makes only if `id`'s row, read now, is still claimable. A row that
/// cannot be read is not evidence either way, so the claim goes ahead and the store decides.
pub fn unless_taken(
    directed: bool,
    exec: &dyn Exec,
    id: &str,
    tries: u32,
    delay: Duration,
    sleep: &(dyn Fn(Duration) + Sync),
    send: impl FnOnce() -> Attempt,
) -> Attempt {
    if directed {
        return send();
    }
    match ask_row(exec, id, tries, delay, sleep) {
        Ok(Some(r)) if !r.claimable() => Attempt {
            rc: LC_TAKEN,
            reason: format!(
                "{id} reads {} held by {:?}, not READY or REWORK",
                r.state, r.holder
            ),
        },
        _ => send(),
    }
}

/// The candidate was passed over before any Claim was sent: its launch profile is out of
/// capacity, cannot be read, or runs on an executor that is no longer registered. The row is untouched.
pub const LC_SKIPPED: i32 = 5;

/// A claim whose answer could not be read, and whose read-back could not tell either: the
/// dwarf may hold the bead, so the loop stops rather than claim a second (sp-druc64).
pub const LC_UNKNOWN: i32 = -1;

/// What `spira-lc holds <id>` said: the hold names, or that the store could not tell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Holds {
    Known(Vec<String>),
    Unknown(String),
}

/// One bead's lifecycle row, read as `spira-lc show <id>`'s JSON and nothing else: a non-zero
/// exit, or stdout that is not the `{"bead": …}` object, is no answer (an error is never data,
/// whatever stream it arrived on, and no word in it is matched). `Ok(None)`: the machine
/// answered and has no row for `id`.
fn show_row(o: &Out) -> Result<Option<spira_store::lc_state::Row>, String> {
    let said = || {
        o.stderr
            .lines()
            .chain(o.stdout.lines())
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or("")
            .to_string()
    };
    match o.code {
        0 => spira_store::lc_state::parse_show(&o.stdout).map_err(|e| format!("{e} ({})", said())),
        1 => Ok(None),
        rc => Err(format!("rc={rc}: {}", said())),
    }
}

/// `spira-lc show <id>`, retried on a non-answer with a doubling backoff from `delay`, `tries` in all.
pub(crate) fn ask_row(
    exec: &dyn Exec,
    id: &str,
    tries: u32,
    delay: Duration,
    sleep: &(dyn Fn(Duration) + Sync),
) -> Result<Option<spira_store::lc_state::Row>, String> {
    let mut wait = delay;
    let mut why = String::new();
    for i in 1..=tries.max(1) {
        match show_row(&exec.exec("spira-lc", &crate::ports::s(&["show", id]), None, None)) {
            Ok(row) => return Ok(row),
            Err(e) => why = e,
        }
        if i < tries {
            sleep(wait);
            wait = wait.saturating_mul(2);
        }
    }
    Err(why)
}

/// The holds on a bead, `wait` excluded (it does not block a claim), from the row's typed
/// `holds` field. A store that cannot tell is retried; one that still cannot tell, or that has
/// no row for the bead, is `Unknown`, never a list of hold names.
pub fn read_holds(
    exec: &dyn Exec,
    id: &str,
    tries: u32,
    delay: Duration,
    sleep: &(dyn Fn(Duration) + Sync),
) -> Holds {
    match ask_row(exec, id, tries, delay, sleep) {
        Ok(Some(r)) => Holds::Known(r.holds.into_iter().filter(|h| h != "wait").collect()),
        Ok(None) => Holds::Unknown(format!("spira-lc has no lifecycle row for {id}")),
        Err(why) => Holds::Unknown(why),
    }
}

/// A claim attempt's exit, settled: applied and refused stand; "cannot tell" (the reply may
/// have been lost after the write landed) is settled by reading the row back — WORKING under
/// `holder` is applied, anything else read is refused, and a read-back that cannot tell
/// either is `LC_UNKNOWN`, so the loop never claims a second bead while it may hold one.
pub fn settle_claim(
    rc: i32,
    exec: &dyn Exec,
    id: &str,
    holder: &str,
    tries: u32,
    delay: Duration,
    sleep: &(dyn Fn(Duration) + Sync),
) -> i32 {
    if rc == LC_APPLIED || rc == LC_REFUSED {
        return rc;
    }
    match ask_row(exec, id, tries, delay, sleep) {
        Ok(Some(r)) if r.working() && r.holder.as_deref() == Some(holder) => LC_APPLIED,
        Ok(_) => LC_REFUSED,
        Err(_) => LC_UNKNOWN,
    }
}

/// The row a claim just won reads WORKING under `holder`: a resume of a REWORK bead is a
/// Claim like any other, and a session started on a row still REWORK has a submit refused.
pub fn verify_held(
    exec: &dyn Exec,
    id: &str,
    holder: &str,
    tries: u32,
    delay: Duration,
    sleep: &(dyn Fn(Duration) + Sync),
) -> Result<(), String> {
    match ask_row(exec, id, tries, delay, sleep)? {
        Some(r) if r.working() && r.holder.as_deref() == Some(holder) => Ok(()),
        Some(r) => Err(format!(
            "{id} reads {} held by {:?} at version {:?}, not WORKING under {holder}",
            r.state, r.holder, r.version
        )),
        None => Err(format!("{id} has no lifecycle row")),
    }
}

/// Which WORKING row, if any, `mine`'s name holds under another session still running, read
/// from `spira-lc list --state WORKING`'s JSON rows. Err when the machine cannot answer: a
/// claim that cannot check for a double hold refuses rather than assume there is none.
pub fn double_hold(
    exec: &dyn Exec,
    mine: &str,
    live: &dyn Fn(&str) -> bool,
) -> Result<Option<String>, String> {
    let o = exec.exec(
        "spira-lc",
        &crate::ports::s(&["list", "--state", "WORKING"]),
        None,
        None,
    );
    if o.code != 0 {
        return Err(format!(
            "spira-lc list --state WORKING exited {}: {}",
            o.code,
            o.first_err_line()
        ));
    }
    let rows = spira_store::lc_state::parse_rows(&o.stdout)?;
    Ok(rows.into_iter().find_map(|r| {
        let holder = r.holder.as_deref().filter(|_| r.working())?;
        (live(holder) && spira_config::session::same_name_other_session(holder, mine))
            .then_some(r.bead_id)
    }))
}

/// Splits `rune-ready --json --dropped` into the ready rows' JSON and one line per REWORK bead
/// the claim path left out. A bare array (no `dropped`) passes through whole.
pub fn split_ready(json: &str, who: &str) -> (String, Vec<String>) {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(json) else {
        return (json.to_string(), Vec::new());
    };
    let Some(rows) = v.get("rows").filter(|_| v.get("dropped").is_some()) else {
        return (json.to_string(), Vec::new());
    };
    let lines = v["dropped"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|d| {
            format!(
                "{who}: REWORK {} not offered to this claim: {}",
                d["id"].as_str().unwrap_or("?"),
                d["rule"].as_str().unwrap_or("?")
            )
        })
        .collect();
    (rows.to_string(), lines)
}

/// One claim attempt's exit code and, for a refusal, the lifecycle's own words.
pub struct Attempt {
    pub rc: i32,
    pub reason: String,
}

impl From<i32> for Attempt {
    fn from(rc: i32) -> Self {
        Attempt {
            rc,
            reason: String::new(),
        }
    }
}

/// The lifecycle claim loop: one Claim event per ranked candidate until one applies. A refused
/// candidate goes to `release` before the next is tried (false: cannot confirm, stop), so a
/// claim that applied and was then refused is never left held. The row is the claim, so a refusal is the bead no longer READY/REWORK — another dwarf won it — and
/// the next candidate is tried. Returns the claimed id, the log lines, and whether every
/// attempt was "cannot tell" (a machine that never answered is not an idle queue).
pub fn lc_claim_loop<A: Into<Attempt>>(
    ids: &[String],
    resumable: &[String],
    tier: Option<&str>,
    who: &str,
    mut release: impl FnMut(&str) -> bool,
    mut attempt: impl FnMut(&str) -> A,
) -> (Option<String>, Vec<String>, bool) {
    let mut logs = Vec::new();
    let mut answered = false;
    for id in ids {
        let Attempt { rc, reason } = attempt(id).into();
        match rc {
            LC_APPLIED => {
                if resumable.iter().any(|r| r == id) {
                    logs.push(format!("{who}: resuming {id} ({}) — it already has work on its branch", tier.unwrap_or("top rank")));
                } else {
                    logs.push(format!("{who}: claiming {id} (priority-first rank)"));
                }
                return (Some(id.clone()), logs, false);
            }
            LC_REFUSED => {
                answered = true;
                if !release(id) {
                    logs.push(format!("{who}: the refused candidate {id} could not be confirmed released — it may be held, so no other candidate is claimed"));
                    return (None, logs, true);
                }
                let reason = if reason.trim().is_empty() { "no reason returned".to_string() } else { reason.trim().to_string() };
                logs.push(format!("{who}: the lifecycle machine refused ranked candidate {id}: {reason} — trying the next ranked candidate"));
            }
            LC_TAKEN => {
                answered = true;
                let reason = reason.trim();
                logs.push(format!("{who}: ranked candidate {id} is already taken ({reason}) — no Claim sent, trying the next ranked candidate"));
            }
            LC_SKIPPED => {
                answered = true;
                logs.push(format!("{who}: {}", reason.trim()));
            }
            LC_UNKNOWN => {
                logs.push(format!(
                    "{who}: the claim of {id} went unanswered and its row cannot be read back — it may be held, so no other candidate is claimed"
                ));
                return (None, logs, true);
            }
            rc => logs.push(format!("{who}: the lifecycle machine could not be reached for ranked candidate {id} (rc={rc}) — trying the next ranked candidate")),
        }
    }
    (None, logs, !ids.is_empty() && !answered)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[test_id(t34hl4o)]
    #[test]
    fn split_ready_separates_rows_from_the_rework_beads_left_out() {
        let (rows, lines) = split_ready(
            r#"{"rows":[{"id":"sp-f"}],"dropped":[{"id":"sp-r","rule":"occupied"}]}"#,
            "b",
        );
        assert_eq!(rows, r#"[{"id":"sp-f"}]"#);
        assert_eq!(
            lines,
            ["b: REWORK sp-r not offered to this claim: occupied"]
        );
        assert_eq!(
            split_ready(r#"[{"id":"sp-f"}]"#, "b"),
            (r#"[{"id":"sp-f"}]"#.to_string(), vec![])
        );
    }

    struct FakeExec {
        #[allow(clippy::type_complexity)]
        calls: Mutex<Vec<(String, Vec<String>, Option<String>)>>,
        epics: Out,
        tier: Out,
        rank: Out,
    }
    impl Exec for FakeExec {
        fn exec(
            &self,
            prog: &str,
            args: &[String],
            stdin: Option<Vec<u8>>,
            _cwd: Option<&Path>,
        ) -> Out {
            let sin = stdin.map(|b| String::from_utf8(b).unwrap());
            self.calls
                .lock()
                .unwrap()
                .push((prog.to_string(), args.to_vec(), sin));
            if args[0] == "epics" {
                return self.epics.clone();
            }
            if args.iter().any(|a| a == "--top-tier") {
                return self.tier.clone();
            }
            // The resumable file must exist while spira-claim reads it.
            let i = args.iter().position(|a| a == "--resumable").unwrap();
            let f = std::fs::read_to_string(&args[i + 1]).unwrap();
            let mut o = self.rank.clone();
            o.stdout = o.stdout.replace("{RES}", &f);
            o
        }
    }
    /// Each test its own scratch dir: the selector names its files `.<stem>.<pid>`, and
    /// parallel tests share one pid, so a shared dir let one test delete another's file.
    fn scratch(name: &str) -> testkit::TempDir {
        testkit::TempDir::new(&format!("dwarf-claim-{name}"))
    }
    struct FakeGit(i64);
    impl Git for FakeGit {
        fn git(&self, _d: &Path, args: &[&str]) -> Out {
            assert_eq!(args[0], "rev-list");
            Out::ok(format!("{}\n", self.0))
        }
    }

    fn sel<'a>(
        e: &'a FakeExec,
        repos: &'a spira_config::repos::Registry,
        g: &'a FakeGit,
        dir: &'a Path,
    ) -> Selector<'a> {
        Selector {
            exec: e,
            git: g,
            claim_bin: "spira-claim",
            rune: "builder",
            scratch: dir,
            pid: 7,
            repos,
        }
    }

    #[test_id(tc8tdx7)]
    #[test]
    fn lookup_or_rank_failure_is_claim_error_not_idle() {
        let dir = scratch("t2");
        let e = FakeExec {
            calls: Mutex::new(vec![]),
            epics: Out::fail(2, "x"),
            tier: Out::ok(""),
            rank: Out::ok(""),
        };
        let repos = spira_config::repos::Registry::default();
        let g = FakeGit(0);
        match sel(&e, &repos, &g, &dir).select("[]") {
            Selection::ClaimError { ledger, .. } => {
                assert_eq!(ledger, "claim-error epic_parent_lookup failed rc=2")
            }
            o => panic!("{o:?}"),
        }
        let e2 = FakeExec {
            calls: Mutex::new(vec![]),
            epics: Out::ok("{}"),
            tier: Out::fail(2, ""),
            rank: Out::fail(7, ""),
        };
        match sel(&e2, &repos, &g, &dir).select("[]") {
            Selection::ClaimError { ledger, log } => {
                assert_eq!(ledger, "claim-error epic_rank_rows failed rc=7");
                assert!(log.contains("not reporting idle"));
            }
            o => panic!("{o:?}"),
        }
    }

    #[test_id(te9hk3y)]
    #[test]
    fn lc_claim_loop_takes_the_first_applied_and_never_steals_a_refused_one() {
        let ids = vec![
            "sp-held".to_string(),
            "sp-down".into(),
            "sp-ok".into(),
            "sp-never".into(),
        ];
        let mut tried = Vec::new();
        let (c, logs, unreachable) = lc_claim_loop(
            &ids,
            &["sp-ok".into()],
            Some("P1/P2"),
            "builder/eitri",
            |_| true,
            |id| {
                tried.push(id.to_string());
                match id {
                    "sp-held" => LC_REFUSED,
                    "sp-down" => 2,
                    _ => LC_APPLIED,
                }
            },
        );
        assert_eq!(c.as_deref(), Some("sp-ok"));
        assert!(!unreachable);
        assert_eq!(
            tried,
            vec!["sp-held", "sp-down", "sp-ok"],
            "stops at the first applied claim"
        );
        assert!(
            logs[0].contains("refused ranked candidate sp-held"),
            "{logs:?}"
        );
        assert!(
            logs[1].contains("could not be reached for ranked candidate sp-down (rc=2)"),
            "{logs:?}"
        );
        assert_eq!(
            logs[2],
            "builder/eitri: resuming sp-ok (P1/P2) — it already has work on its branch"
        );
    }

    #[test_id(ttk18ud)]
    #[test]
    fn a_refused_candidates_log_line_carries_the_lifecycles_reason_word_for_word() {
        let ids = vec!["sp-a".to_string()];
        let said = "refused: judged not claimable (blocked by sp-b)";
        let (_, logs, _) = lc_claim_loop(
            &ids,
            &[],
            None,
            "b/x",
            |_| true,
            |_| Attempt {
                rc: LC_REFUSED,
                reason: format!("{said}\n"),
            },
        );
        assert!(
            logs[0].contains(&format!("refused ranked candidate sp-a: {said} —")),
            "{logs:?}"
        );
    }

    #[test_id(tbkwzey)]
    #[test]
    fn a_claim_refused_after_it_applied_is_released_before_the_next_so_exactly_one_is_held() {
        let me = "dwarf-nordri@1.2";
        let st = Store::ready(&["sp-first", "sp-b", "sp-c"]);
        let ids = vec!["sp-first".to_string(), "sp-b".into(), "sp-c".into()];
        let (won, _, _) = lc_claim_loop(
            &ids,
            &[],
            None,
            "b/nordri",
            |id| {
                let mut rows = st.rows.lock().unwrap();
                if rows[id] == ("WORKING".to_string(), me.to_string()) {
                    rows.insert(id.to_string(), ("READY".into(), String::new()));
                }
                true
            },
            |id| {
                let rc = st.claim(id, me);
                if id == "sp-first" {
                    return LC_REFUSED;
                }
                rc
            },
        );
        assert_eq!(won.as_deref(), Some("sp-b"));
        assert_eq!(
            st.held_by(me),
            vec!["sp-b"],
            "the refused-after-applied claim is handed back"
        );
    }

    #[test_id(totmtq5)]
    #[test]
    fn a_refused_claim_that_cannot_be_confirmed_released_claims_nothing_else() {
        let ids = vec!["sp-a".to_string(), "sp-b".into()];
        let mut tried = Vec::new();
        let (c, logs, unreachable) = lc_claim_loop(
            &ids,
            &[],
            None,
            "b/x",
            |_| false,
            |id| {
                tried.push(id.to_string());
                LC_REFUSED
            },
        );
        assert!(c.is_none() && unreachable, "{logs:?}");
        assert_eq!(tried, vec!["sp-a"]);
    }

    #[test_id(t6fftje)]
    #[test]
    fn lc_claim_loop_that_never_heard_the_machine_is_not_idle() {
        let ids = vec!["sp-a".to_string(), "sp-b".into()];
        let (c, _, unreachable) = lc_claim_loop(&ids, &[], None, "b/x", |_| true, |_| 2);
        assert!(c.is_none() && unreachable);
        let (c, _, unreachable) = lc_claim_loop(&ids, &[], None, "b/x", |_| true, |_| LC_REFUSED);
        assert!(c.is_none() && !unreachable, "refusals are an answer: idle");
        let (c, _, unreachable) = lc_claim_loop(
            &[],
            &[],
            None,
            "b/x",
            |_| true,
            |_| -> i32 { unreachable!() },
        );
        assert!(c.is_none() && !unreachable);
    }

    /// The scripted store the claim and holds tests run against: a row per bead, a reply
    /// that can be lost after its write landed, and `spira-lc holds`/`show` answers that can
    /// be "cannot tell" for a number of calls.
    #[derive(Default)]
    struct Store {
        rows: Mutex<BTreeMap<String, (String, String)>>,
        /// Claims the compare-and-set turned away: the store's refusal record.
        refused: Mutex<Vec<String>>,
        lost_reply: Vec<String>,
        holds: Vec<String>,
        cannot_tell_holds: Mutex<u32>,
        cannot_tell_show: Mutex<u32>,
        /// What the client-side `spira-lc holds` text view prints instead of the hold names:
        /// a usage line, or nothing at all when its own `show` failed (exit 0 either way).
        holds_text: Option<String>,
        /// `spira-lc list --state WORKING`'s answer, when a test scripts it.
        list: Option<Out>,
        calls: Mutex<Vec<String>>,
    }
    impl Store {
        fn ready(ids: &[&str]) -> Store {
            let s = Store::default();
            for id in ids {
                s.rows
                    .lock()
                    .unwrap()
                    .insert(id.to_string(), ("READY".into(), String::new()));
            }
            s
        }
        /// lib.sh's lc_claim_bead against this store: the write lands, then the reply may be lost.
        fn claim(&self, id: &str, holder: &str) -> i32 {
            let mut rows = self.rows.lock().unwrap();
            let r = rows.get_mut(id).unwrap();
            if r.0 != "READY" && r.0 != "REWORK" {
                self.refused.lock().unwrap().push(id.to_string());
                return LC_REFUSED;
            }
            *r = ("WORKING".into(), holder.into());
            if self.lost_reply.iter().any(|l| l == id) {
                2
            } else {
                LC_APPLIED
            }
        }
        /// `work submit`: accepted only from WORKING under the submitter.
        fn submit(&self, id: &str, holder: &str) -> Result<(), String> {
            let rows = self.rows.lock().unwrap();
            match rows.get(id) {
                Some((st, h)) if st == "WORKING" && h == holder => Ok(()),
                Some((st, _)) => Err(format!("IllegalTransition from {st}")),
                None => Err("no row".into()),
            }
        }
        fn held_by(&self, holder: &str) -> Vec<String> {
            self.rows
                .lock()
                .unwrap()
                .iter()
                .filter(|(_, (st, h))| st == "WORKING" && h == holder)
                .map(|(id, _)| id.clone())
                .collect()
        }
        fn take(n: &Mutex<u32>) -> bool {
            let mut n = n.lock().unwrap();
            if *n > 0 {
                *n -= 1;
                return true;
            }
            false
        }
    }
    impl Exec for Store {
        fn exec(
            &self,
            prog: &str,
            args: &[String],
            _stdin: Option<Vec<u8>>,
            _cwd: Option<&Path>,
        ) -> Out {
            assert_eq!(prog, "spira-lc");
            self.calls.lock().unwrap().push(args.join(" "));
            let cannot = || Out {
                code: 2,
                stdout: "cannot tell: deadline\n".into(),
                stderr: "cannot tell: deadline".into(),
            };
            match args[0].as_str() {
                "holds" => {
                    if Store::take(&self.cannot_tell_holds) {
                        return cannot();
                    }
                    Out::ok(
                        self.holds_text
                            .clone()
                            .unwrap_or_else(|| self.holds.join("\n")),
                    )
                }
                "show" => {
                    if Store::take(&self.cannot_tell_show) || Store::take(&self.cannot_tell_holds) {
                        return cannot();
                    }
                    let rows = self.rows.lock().unwrap();
                    let (st, h) = rows.get(&args[1]).cloned().unwrap_or_default();
                    Out::ok(serde_json::json!({"bead": {"bead_id": args[1], "state": st, "holder": h, "holds": self.holds, "version": "7"}}).to_string())
                }
                "list" => self.list.clone().expect("unscripted spira-lc list"),
                other => panic!("unscripted spira-lc {other}"),
            }
        }
    }

    fn no_sleep(_: Duration) {}

    #[test_id(t6hbcf0)]
    #[test]
    fn holds_answering_cannot_tell_is_never_a_hold() {
        let st = Store {
            cannot_tell_holds: Mutex::new(u32::MAX),
            ..Store::ready(&["sp-a"])
        };
        let h = read_holds(&st, "sp-a", 3, Duration::ZERO, &no_sleep);
        assert!(
            matches!(&h, Holds::Unknown(why) if why.contains("cannot tell")),
            "cannot tell must read as unknown, not as hold names: {h:?}"
        );
        assert_eq!(
            st.calls.lock().unwrap().len(),
            3,
            "cannot tell is retried, then given up as unknown"
        );
    }

    #[test_id(t0svj9a)]
    #[test]
    fn holds_cannot_tell_then_an_answer_is_that_answer() {
        let st = Store {
            cannot_tell_holds: Mutex::new(1),
            holds: vec!["ask".into(), "wait".into()],
            ..Store::ready(&["sp-a"])
        };
        let slept = Mutex::new(Vec::new());
        let h = read_holds(&st, "sp-a", 3, Duration::from_secs(1), &|d| {
            slept.lock().unwrap().push(d)
        });
        assert_eq!(h, Holds::Known(vec!["ask".into()]));
        assert_eq!(
            *slept.lock().unwrap(),
            vec![Duration::from_secs(1)],
            "one backoff before the retry"
        );
        let st = Store {
            holds: vec![],
            ..Store::ready(&["sp-a"])
        };
        assert_eq!(
            read_holds(&st, "sp-a", 3, Duration::ZERO, &no_sleep),
            Holds::Known(vec![])
        );
    }

    #[test_id(tb0beeh)]
    #[test]
    fn a_claim_whose_reply_is_lost_holds_exactly_that_one_bead() {
        let me = "dwarf-eitri@1.2";
        let st = Store {
            lost_reply: vec!["sp-a".into()],
            ..Store::ready(&["sp-a", "sp-b", "sp-c"])
        };
        let ids = vec!["sp-a".to_string(), "sp-b".into(), "sp-c".into()];
        let (won, _, unreachable) = lc_claim_loop(
            &ids,
            &[],
            None,
            "b/eitri",
            |_| true,
            |id| {
                let rc = st.claim(id, me);
                settle_claim(rc, &st, id, me, 3, Duration::ZERO, &no_sleep)
            },
        );
        assert_eq!(
            st.held_by(me),
            vec!["sp-a"],
            "the lost-reply claim landed: the dwarf holds it and nothing else"
        );
        assert_eq!(won.as_deref(), Some("sp-a"));
        assert!(!unreachable);
    }

    #[test_id(t2bvw8z)]
    #[test]
    fn resuming_a_rework_bead_leaves_its_row_working_under_this_holder_and_its_submit_is_accepted()
    {
        let me = "dwarf-eitri@1.2";
        let st = Store::default();
        st.rows
            .lock()
            .unwrap()
            .insert("sp-a".into(), ("REWORK".into(), String::new()));
        assert!(
            st.submit("sp-a", me).is_err(),
            "a REWORK row refuses a submit"
        );
        assert!(
            verify_held(&st, "sp-a", me, 1, Duration::ZERO, &no_sleep).is_err(),
            "REWORK is not held"
        );
        let ids = vec!["sp-a".to_string()];
        let (won, logs, _) = lc_claim_loop(
            &ids,
            &["sp-a".into()],
            None,
            "b/eitri",
            |_| true,
            |id| {
                let rc = st.claim(id, me);
                settle_claim(rc, &st, id, me, 1, Duration::ZERO, &no_sleep)
            },
        );
        assert_eq!(won.as_deref(), Some("sp-a"));
        assert!(logs.iter().any(|l| l.contains("resuming sp-a")), "{logs:?}");
        assert_eq!(
            verify_held(&st, "sp-a", me, 1, Duration::ZERO, &no_sleep),
            Ok(())
        );
        assert_eq!(st.held_by(me), vec!["sp-a"]);
        assert_eq!(st.submit("sp-a", me), Ok(()));
    }

    #[test_id(tlpd3ph)]
    #[test]
    fn a_claim_that_left_the_row_in_rework_is_refused_with_the_rows_state_and_version() {
        let st = Store::default();
        st.rows
            .lock()
            .unwrap()
            .insert("sp-a".into(), ("REWORK".into(), String::new()));
        let why =
            verify_held(&st, "sp-a", "dwarf-eitri@1.2", 1, Duration::ZERO, &no_sleep).unwrap_err();
        assert!(why.contains("REWORK") && why.contains("\"7\""), "{why}");
    }

    #[test_id(t75rccg)]
    #[test]
    fn a_row_held_by_another_holder_is_not_verified_held() {
        let st = Store::default();
        st.rows
            .lock()
            .unwrap()
            .insert("sp-a".into(), ("WORKING".into(), "dwarf-other@9.9".into()));
        let why =
            verify_held(&st, "sp-a", "dwarf-eitri@1.2", 1, Duration::ZERO, &no_sleep).unwrap_err();
        assert!(
            why.contains("WORKING") && why.contains("dwarf-other@9.9") && why.contains("\"7\""),
            "{why}"
        );
    }

    #[test_id(tc6wnp3)]
    #[test]
    fn a_lost_claim_reply_that_cannot_be_read_back_claims_nothing_else() {
        let me = "dwarf-eitri@1.2";
        let st = Store {
            lost_reply: vec!["sp-a".into()],
            cannot_tell_show: Mutex::new(u32::MAX),
            ..Store::ready(&["sp-a", "sp-b"])
        };
        let ids = vec!["sp-a".to_string(), "sp-b".into()];
        let (won, logs, unreachable) = lc_claim_loop(
            &ids,
            &[],
            None,
            "b/eitri",
            |_| true,
            |id| {
                let rc = st.claim(id, me);
                settle_claim(rc, &st, id, me, 2, Duration::ZERO, &no_sleep)
            },
        );
        assert_eq!(
            st.held_by(me),
            vec!["sp-a"],
            "never a second claim while the first is unknown"
        );
        assert!(won.is_none() && unreachable, "{logs:?}");
    }

    #[test_id(t5m3x35)]
    #[test]
    fn a_lost_claim_reply_that_did_not_land_tries_the_next() {
        let me = "dwarf-eitri@1.2";
        let st = Store::ready(&["sp-b"]);
        st.rows
            .lock()
            .unwrap()
            .insert("sp-a".into(), ("WORKING".into(), "dwarf-other@9.9".into()));
        let ids = vec!["sp-a".to_string(), "sp-b".into()];
        let (won, _, _) = lc_claim_loop(
            &ids,
            &[],
            None,
            "b/eitri",
            |_| true,
            |id| {
                let rc = if id == "sp-a" { 2 } else { st.claim(id, me) };
                settle_claim(rc, &st, id, me, 3, Duration::ZERO, &no_sleep)
            },
        );
        assert_eq!(won.as_deref(), Some("sp-b"));
        assert_eq!(st.held_by(me), vec!["sp-b"]);
    }

    #[test_id(t051zp4)]
    #[test]
    fn holds_are_the_rows_typed_field_never_words_on_stdout() {
        // `spira-lc holds` once printed its usage text at exit 0, and the words read as holds.
        let st = Store {
            holds_text: Some("usage: spira-lc holds <bead-id>\n".into()),
            ..Store::ready(&["sp-a"])
        };
        assert_eq!(
            read_holds(&st, "sp-a", 1, Duration::ZERO, &no_sleep),
            Holds::Known(vec![])
        );
        let st = Store {
            holds: vec!["poison".into(), "wait".into()],
            holds_text: Some("usage\n".into()),
            ..Store::ready(&["sp-a"])
        };
        assert_eq!(
            read_holds(&st, "sp-a", 1, Duration::ZERO, &no_sleep),
            Holds::Known(vec!["poison".into()])
        );
    }

    #[test_id(tacfgr8)]
    #[test]
    fn holds_whose_row_cannot_be_read_is_unknown_even_at_exit_0() {
        // The client-side `holds` answers exit 0 with empty output when its own show fails.
        let st = Store {
            holds_text: Some(String::new()),
            cannot_tell_show: Mutex::new(u32::MAX),
            ..Store::ready(&["sp-a"])
        };
        let h = read_holds(&st, "sp-a", 2, Duration::ZERO, &no_sleep);
        assert!(
            matches!(h, Holds::Unknown(_)),
            "a row that cannot be read is not a row with no holds: {h:?}"
        );
    }

    fn working(id: &str, holder: &str) -> serde_json::Value {
        serde_json::json!({"bead_id": id, "state": "WORKING", "holder": holder})
    }

    #[test_id(tb76w75)]
    #[test]
    fn double_hold_reads_the_typed_working_rows() {
        let me = "dwarf-eitri@100.5";
        let rows = serde_json::json!([
            working("sp-x", "dwarf-other@7.7"),
            working("sp-y", "dwarf-eitri@200.9")
        ])
        .to_string();
        let st = Store {
            list: Some(Out::ok(rows.clone())),
            ..Store::default()
        };
        assert_eq!(
            double_hold(&st, me, &|_| true),
            Ok(Some(String::from("sp-y")))
        );
        assert_eq!(
            double_hold(&st, me, &|_| false),
            Ok::<_, String>(None),
            "a dead session's row is the reaper's"
        );
        let st = Store {
            list: Some(Out::ok(String::from("[]"))),
            ..Store::default()
        };
        assert_eq!(double_hold(&st, me, &|_| true), Ok::<_, String>(None));
    }

    #[test_id(tg4gbn6)]
    #[test]
    fn double_hold_that_cannot_read_the_rows_refuses() {
        let me = "dwarf-eitri@100.5";
        let st = Store {
            list: Some(Out {
                code: 2,
                stdout: String::new(),
                stderr: "cannot tell: deadline".into(),
            }),
            ..Store::default()
        };
        assert!(
            double_hold(&st, me, &|_| true).is_err(),
            "no answer is not 'no double hold'"
        );
        let st = Store {
            list: Some(Out::ok(String::from("sp-y\tWORKING\tdwarf-eitri@200.9\n"))),
            ..Store::default()
        };
        assert!(
            double_hold(&st, me, &|_| true).is_err(),
            "a text view is not the typed rows"
        );
    }

    /// One dwarf's choose-and-claim: the rune's turn, the ready set read now, ranked in id
    /// order, and the claim loop with each Claim guarded by `unless_taken`.
    fn dwarf_pass(store: &Store, dir: &Path, holder: &str) -> Option<String> {
        let turn = take_turn(dir, "builder", Duration::from_secs(60));
        assert!(turn.is_some(), "the turn is awaited, not given up");
        let ready: Vec<String> = store
            .rows
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, (st, _))| st == "READY")
            .map(|(id, _)| id.clone())
            .collect();
        let (won, _, _) = lc_claim_loop(
            &ready,
            &[],
            None,
            holder,
            |_| true,
            |id| {
                unless_taken(false, store, id, 1, Duration::ZERO, &no_sleep, || {
                    store.claim(id, holder).into()
                })
            },
        );
        won
    }

    fn five_dwarves_over(items: &[&str]) -> (Store, Vec<Option<String>>) {
        let store = Store::ready(items);
        let dir = scratch("turns");
        let won: Vec<Option<String>> = std::thread::scope(|sc| {
            let hs: Vec<_> = (0..5)
                .map(|n| {
                    let (store, dir) = (&store, dir.path());
                    sc.spawn(move || dwarf_pass(store, dir, &format!("dwarf-{n}@1.1")))
                })
                .collect();
            hs.into_iter().map(|h| h.join().unwrap()).collect()
        });
        (store, won)
    }

    #[test_id(t1sp7oy)]
    #[test]
    fn five_dwarves_over_five_ready_items_each_claim_a_different_one_and_nothing_is_refused() {
        let items = ["sp-1", "sp-2", "sp-3", "sp-4", "sp-5"];
        let (store, won) = five_dwarves_over(&items);
        let mut got: Vec<String> = won
            .into_iter()
            .map(|w| w.expect("every dwarf won"))
            .collect();
        got.sort();
        assert_eq!(got, items);
        let holders: std::collections::BTreeSet<String> = store
            .rows
            .lock()
            .unwrap()
            .values()
            .map(|(st, h)| {
                assert_eq!(st, "WORKING");
                h.clone()
            })
            .collect();
        assert_eq!(holders.len(), 5);
        assert!(store.refused.lock().unwrap().is_empty());
    }

    #[test_id(tc1v3qn)]
    #[test]
    fn five_dwarves_over_three_ready_items_leave_two_idle_and_nothing_is_refused() {
        let (store, won) = five_dwarves_over(&["sp-1", "sp-2", "sp-3"]);
        assert_eq!(won.iter().filter(|w| w.is_some()).count(), 3);
        assert_eq!(won.iter().filter(|w| w.is_none()).count(), 2);
        assert_eq!(
            store.held_by("dwarf-0@1.1").len()
                + store.held_by("dwarf-1@1.1").len()
                + store.held_by("dwarf-2@1.1").len()
                + store.held_by("dwarf-3@1.1").len()
                + store.held_by("dwarf-4@1.1").len(),
            3
        );
        assert!(store.refused.lock().unwrap().is_empty());
    }

    #[test_id(ta5fn3x)]
    #[test]
    fn a_dwarf_choosing_after_another_took_the_top_item_sends_no_claim_for_it() {
        let store = Store::ready(&["sp-top", "sp-next"]);
        assert_eq!(store.claim("sp-top", "dwarf-a@1.1"), LC_APPLIED);
        let ranked = vec!["sp-top".to_string(), "sp-next".into()];
        let (won, logs, unreachable) = lc_claim_loop(
            &ranked,
            &[],
            None,
            "b",
            |_| true,
            |id| {
                unless_taken(false, &store, id, 1, Duration::ZERO, &no_sleep, || {
                    store.claim(id, "dwarf-b@1.1").into()
                })
            },
        );
        assert_eq!(won.as_deref(), Some("sp-next"));
        assert!(!unreachable);
        assert!(
            logs.iter().any(|l| l.contains("sp-top is already taken")),
            "{logs:?}"
        );
        assert!(
            store.refused.lock().unwrap().is_empty(),
            "no Claim reached the store for sp-top"
        );
    }

    #[test_id(tqc6ml0)]
    #[test]
    fn a_turn_that_stays_taken_gives_up_at_its_deadline_and_is_free_once_dropped() {
        let dir = scratch("turn-held");
        let first = take_turn(dir.path(), "builder", Duration::from_secs(60)).unwrap();
        assert!(take_turn(dir.path(), "builder", Duration::from_millis(50)).is_none());
        assert!(take_turn(dir.path(), "tinker", Duration::from_secs(60)).is_some());
        drop(first);
        assert!(take_turn(dir.path(), "builder", Duration::from_secs(60)).is_some());
    }
}
