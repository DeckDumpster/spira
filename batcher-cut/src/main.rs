//! batcher — the merge-queue's round cutter, wired into the queue in place of batch.sh's
//! cut (sp-jzfog). Everything that decides what a round IS lives in the `batcher` crate's
//! pure core; everything here just gathers the core's inputs from git, testenv-batch, the
//! forge and the bead store, and carries out what the core decided.
//!
//!   batcher cut <repo>   [--run DIR] [--db DIR] [--home DIR] [--round-vm PATH]
//!
//! Common flags: --run (SPIRA_RUN), --db (SPIRA_DB), --home
//! (SPIRA_HOME, where lib.sh and forge.sh live). Repo config comes from lib.sh's own
//! SPIRA_REPO_MAP-backed lookups, not spira.toml — see find_repo.
//!
//!   batcher path-attribute <repo> --members id:tip,... --reds FILE [--record FILE]
//!
//! path-attribute is the deterministic attributor a red round runs before pausing: it reads
//! the reds file (`@@ <suite>` blocks of failure output), intersects the paths each red names
//! (else the suite's own source and `# covers:`) with each member's merge-base..tip diff, and
//! prints `verdict=auto-eject` with `eject=<id>\t<reason>` lines (exit 0), or
//! `verdict=ambiguous` with the candidate table (exit 3). `--record` appends the verdict.
//!
//! NOT COVERED: a main-red trigger has no producer wired here yet (always false).

use batcher::drive;
use batcher_cut::judge::{self, failed_attribution};
use batcher_cut::opts::{parse, Opts};
use batcher_cut::{endpass, gitport, io, pace, pairs, redtip, resolution, screen, vm, watchdog};
mod telemetry;
#[cfg(test)]
mod unmerged_eject_tests;

use spira_otel::exit::ExitCode;
use std::collections::BTreeMap;
use std::env;
use std::path::{Path, PathBuf};

use batcher::core::{
    combine, cut_event, ejected_event, should_cut, skipped_event, stack_sequencing, stacked_into,
    topo_order, CombineInput, Ejection, Member, MergeResult, TriggerInputs, TriggerReason,
};
use io::{Env, Land, Repo};
use spira_config::process::{cfg, cfg_parse};

fn usage() -> ExitCode {
    eprintln!("usage: batcher cut <repo> [--run DIR] [--db DIR] [--home DIR] [--round-vm PATH]");
    eprintln!("       batcher rounds|rounds-local|rounds-forge [--run DIR] [--db DIR] [--home DIR] [--round-vm PATH]");
    eprintln!("       batcher sift <repo> [--run DIR] [--db DIR] [--home DIR]");
    eprintln!("       batcher sifts [--run DIR] [--db DIR] [--home DIR]");
    eprintln!("       batcher path-attribute <repo> --members id:tip,... --reds FILE [--record FILE] [--run DIR] [--db DIR] [--home DIR]");
    eprintln!("       batcher attribute <repo> --members id:tip,... --wt DIR --base SHA [--batch ID] [--after-pass RESULTS] [--run DIR] [--db DIR] [--home DIR] [--round-vm PATH]");
    eprintln!("       batcher pairs <repo> [--json] [<bead>] [--run DIR] [--db DIR] [--home DIR]");
    eprintln!(
        "       batcher pause-set --repo R --by concierge|operator --reason TEXT [--run DIR]"
    );
    eprintln!("       batcher pause-show (--repo R | --all) [--run DIR]");
    eprintln!(
        "       batcher pause-lift --repo R --by concierge|operator --reason TEXT [--run DIR]"
    );
    eprintln!("       batcher recut --repo R --batch ID --by concierge|operator --reason \"<what changed>\" [--run DIR]   (cut the members of the ended round ID once more, and no others)");
    eprintln!("       batcher save-round --repo R --batch ID --out DIR [--run DIR] [--db DIR] [--home DIR]   (see: batcher save-round -h)");
    eprintln!("exit codes: 0 done (a lift with no pause says so and exits 0); 1 refused or failed; 2 usage");
    ExitCode::from(2)
}

/// The registry's row for `name`, as the rounds loop and the scheduler's tasks both read it.
fn find_repo(env_: &Env, name: &str) -> Result<Repo, String> {
    batcher_cut::find_repo(env_, name)
}

fn now() -> u64 {
    spira_config::vtime::now_epoch()
}

/// The seam's environment from the pinned config; `--round-vm` names another round-vm.
fn env_for(o: &Opts, home: PathBuf, run: PathBuf) -> Result<Env, String> {
    batcher_cut::env_from_cfg(home, run, o.round_vm.clone())
}

fn rounds_stop_note(run: &Path, repo: &str) -> Option<String> {
    spira_config::scoped_stop::stop_for(run, repo, "rounds")
        .map(|s| format!("batcher {repo}: rounds lane stopped on purpose by {} ({}) — no cut, and a landing does not lift it; lift with: queue round start {repo} --by <owner> --reason <why>", s.owner, s.reason))
}

fn cut_hold_note(queue_dir: &Path, repo: &str) -> Option<String> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    spira_config::cut_hold::held(queue_dir, repo, now).map(|h| {
        format!(
            "batcher {repo}: cut held by {} ({}) — no cut until it lifts or its holder ends",
            h.owner, h.reason
        )
    })
}

fn cut(o: &Opts) -> Result<(), pace::CutError> {
    let home = o.home.clone().ok_or("SPIRA_HOME unset (pass --home)")?;
    let run = o.run.clone().ok_or("SPIRA_RUN unset (pass --run)")?;
    if o.repo.is_empty() {
        return Err("repo name required".into());
    }
    let env_ = env_for(o, home, run)?;
    io::lc_forget(&env_);
    let repo = find_repo(&env_, &o.repo)?;
    if let Some(note) = rounds_stop_note(&env_.run, &repo.name) {
        println!("{note}");
        return Ok(());
    }
    if let Some(note) = cut_hold_note(&env_.queue_dir, &repo.name) {
        println!("{note}");
        return Ok(());
    }

    // The machine must answer before anything changes.
    if let Err(e) = io::lc_probe(&env_) {
        return Err(format!(
            "batcher cut {}: spira-lc is unreachable ({e}) — refused, nothing changed; fix the lifecycle machine",
            repo.name
        )
        .into());
    }

    // A forge batch the queue cannot read may still be open: the verdict settles it or says why.
    let forge_left = || io::read_open_batch(&env_, &repo.name).map_or(true, |o| o.is_some());
    if repo.land == Land::Local && forge_left() {
        if let Err(e) = settle_batch(&env_, &repo.name) {
            eprintln!(
                "batcher {}: forge batch left by a mode switch is unsettled: {e}",
                repo.name
            );
        }
    }

    let wait_secs = cfg_parse::<u64>("SPIRA_QUEUE_LOCK_WAIT")?;
    let Some(lock) = io::wait_lock(&env_, &repo.name, wait_secs)? else {
        return Err(format!(
            "{}: another operation holds the lock (waited {wait_secs}s)",
            repo.name
        )
        .into());
    };
    let _parked = io::park_queue_lock(lock);

    let (certified, pool_left) = io::certified_pool_left_out(&env_, &repo)?;
    let base_sha = io::resolve_base_sha(&repo)?;
    let changed: std::collections::BTreeMap<String, Vec<String>> = certified
        .iter()
        .map(|m| (m.id.clone(), io::changed_paths(&repo, &base_sha, &m.tip)))
        .collect();
    let certified_tips: Vec<(String, String)> = certified
        .iter()
        .map(|m| (m.id.clone(), m.tip.clone()))
        .collect();
    let screened = screen::cut_pool_screening_latecomers(
        certified,
        io::sifted_tips(&env_)?,
        &changed,
        |ids| {
            let open = io::read_open_batch(&env_, &repo.name)?;
            screen::sift_repo(&env_, &repo, open.as_ref(), Some(ids))?;
            io::sifted_tips(&env_)
        },
    )?;
    let verdicts = pairs::pairs(&env_, &repo).unwrap_or_else(|e| {
        eprintln!(
            "batcher {}: pair verdicts unread, no conflict partner is waited for: {e}",
            repo.name
        );
        Vec::new()
    });
    let (screened, pool_left) =
        pairs::hold_for_partners(&certified_tips, screened, pool_left, &verdicts);
    let kept_sets = match io::waiting_ids(&env_, &repo) {
        Ok(waiting) => spira_config::kept_suspects::standing(&env_.run, &repo.name, &waiting),
        Err(_) => spira_config::kept_suspects::read(&env_.run, &repo.name),
    };
    let (screened, kept_held) = pairs::hold_kept_suspects(screened, &kept_sets);
    let pool_left: Vec<_> = pool_left.into_iter().chain(kept_held).collect();
    let tips: std::collections::BTreeMap<String, String> = screened
        .iter()
        .map(|m| (m.id.clone(), m.tip.clone()))
        .collect();
    let (screened, withheld) = redtip::withhold(&env_.run, &repo.name, screened);
    for (id, tip, first) in &withheld {
        println!(
            "batcher {}: {id} left out: its tip {tip} is unchanged since a red attributed to it",
            repo.name
        );
        if *first {
            let note = format!("Left out of every round until its branch has a new commit: a red was attributed to spira/{id} at {tip} and the tip has not changed since.");
            match io::bead_note(&env_, id, &note) {
                Ok(()) => redtip::mark_filed(&env_.run, &repo.name, id, tip),
                Err(e) => eprintln!("batcher {}: {id} not noted: {e}", repo.name),
            }
        }
    }
    let screened = match spira_config::red_set_record::read(&env_.run, &repo.name) {
        Some((pr, members)) => {
            let red = batcher::core::BisectState {
                members: members.iter().map(|(id, _)| id.clone()).collect(),
                tips: members.iter().cloned().collect(),
            };
            let (kept, held, stale) = batcher::core::red_set_withhold(screened, &red);
            for id in &held {
                println!(
                    "batcher {}: {id} left out: bisecting the unattributed red of batch PR {pr} ({} of its members unchanged)",
                    repo.name,
                    held.len() + kept.iter().filter(|m| red.tips.get(&m.id) == Some(&m.tip)).count()
                );
            }
            if stale {
                spira_config::red_set_record::remove(&env_.run, &repo.name);
            }
            kept
        }
        None => screened,
    };
    let (pool, kind, joined) =
        batcher::core::select_round_sharing(batcher::core::base_fix_lane(screened), &changed);
    let (pool, first_blocked) = batcher::core::refuse_blocked(pool);
    let mut refused: Vec<String> = first_blocked.iter().map(|r| r.to_string()).collect();
    let ordered = batcher::core::inner_before_outer(
        batcher::core::topo_order(&pool),
        &pairs::containments(&pool, &verdicts),
    );
    let (pool, full) = batcher::core::cap_round(ordered, state_store::limits::MAX_CUT_MEMBERS);
    refused.extend(full);
    let (pool, blocked) = batcher::core::refuse_blocked(pool);
    let blocked_all: Vec<_> = first_blocked
        .into_iter()
        .chain(blocked.iter().cloned())
        .collect();
    refused.extend(blocked.iter().map(|r| r.to_string()));
    for r in &refused {
        println!("batcher {}: {r}", repo.name);
    }
    io::announce_left_out(
        &env_,
        &repo,
        &io::cut_left_out(pool_left, &tips, &blocked_all),
    );
    if let batcher::core::RoundKind::Feature(root) = &kind {
        println!(
            "batcher {}: feature round {root} ({} members)",
            repo.name,
            pool.len()
        );
    }
    let open = if repo.land == Land::Local {
        None
    } else {
        io::read_open_batch(&env_, &repo.name)?
    };

    if let Some(batch) = io::abandon_hold(&env_, &repo) {
        println!("batcher {}: round {batch} was not abandoned — no cut stacks on it; the abandon is retried each pass", repo.name);
        return Ok(());
    }

    let inputs = TriggerInputs {
        pool: &pool,
        main_red: false,
        batch_open: open.is_some(),
    };
    let Some(reason) = should_cut(&inputs) else {
        println!("{}", skipped_event("no trigger").text);
        return Ok(());
    };

    match open {
        Some(ob) => {
            println!(
                "batcher {}: batch PR {} is open — the next round is cut once it lands",
                repo.name, ob.pr
            );
            Ok(())
        }
        None => cut_new_round(&env_, &repo, &pool, &reason, &joined),
    }
}

/// What a round looks like once it has a decision to land: the surviving members (a subset
/// of what went in, once attribution ejected any owner) and how long that took, so the
/// caller can record both without a second pass over the same data.
struct StableRound {
    members: Vec<Member>,
    /// The head the round judged green — the corpus's own head, or the survivors' head whose
    /// owned suites re-ran green — and a branch naming it: the one tree this round may
    /// certify (queue/DESIGN.md §8 D12).
    head: String,
    /// The longest per-red attribution wall of the round (red streamed → settled) — None
    /// when the corpus was green and attribution never ran.
    attribution_seconds: Option<u64>,
    /// Wall time from the first red to the round's decision — None for the same reason.
    regreen_seconds: Option<u64>,
    /// The round staged behind this one while its suites ran, if the verb wrote one.
    staged: Option<String>,
    /// The deny list the round ran with; None for an attested round, whose pass ran elsewhere.
    deny: Option<vm::DenySnapshot>,
    /// (test, member) of each claimed row the round left standing.
    claimed: Vec<(String, String)>,
}

/// The effects of a round besides running suites (drive::RoundOps), on this box.
struct LiveOps<'a> {
    env: &'a Env,
    repo: &'a Repo,
    wt: &'a Path,
    start_sha: String,
    round_branch: String,
    evidence: String,
    pass: Option<PathBuf>,
    changed: BTreeMap<String, Vec<String>>,
    own_commits: vm::RoundCommits,
    tips: BTreeMap<String, String>,
    first_red: Option<u64>,
    batch: Option<&'a str>,
    /// Members whose conflict a mender settles before the first pass; out of the tree until then.
    pending: std::collections::BTreeSet<String>,
    /// A mend of this round left a tip the round now carries.
    mended: bool,
    send_back: Option<String>,
    mend_pass: std::cell::Cell<u32>,
    lifted: io::LiftedRows,
    returns_read: std::cell::RefCell<Option<(std::time::Instant, Vec<batcher::mender::Failure>)>>,
    red_kept: Option<PathBuf>,
    round: String,
}

/// How long the round waits on its menders; the declared key, never a fallback.
fn mend_deadline() -> Result<i64, String> {
    cfg_parse::<i64>("SPIRA_BATCHER_MEND_DEADLINE_SECS")
}

/// How long a red's mender row may wait to be picked up; the declared key, never a fallback.
fn pickup_deadline() -> Result<i64, String> {
    cfg_parse::<i64>("SPIRA_MENDER_PICKUP_SECS")
}

fn batch_pass(env: &io::Env, batch: &str) -> Result<u32, String> {
    let shown = io::lcq_held(env, &["show-batch", batch])?;
    serde_json::from_str::<serde_json::Value>(&shown)
        .ok()
        .and_then(|v| v.get("pass").and_then(serde_json::Value::as_u64))
        .map(|p| p as u32)
        .ok_or_else(|| format!("spira-lc show-batch {batch}: no pass in the reply"))
}

/// The returns a `mending list` answer holds across every pass of the batch, and the newest pass one was returned on.
fn returned_from_listing(
    json: &str,
) -> Result<(Option<u32>, Vec<batcher::mender::Failure>), String> {
    let returned = endpass::returns_by_pass(endpass::parse_rows(json)?);
    Ok((
        returned.iter().map(|(p, _)| *p).max(),
        returned.into_iter().map(|(_, f)| f).collect(),
    ))
}

impl LiveOps<'_> {
    /// The red pass's test output, kept in the round's record before a later pass replaces it.
    fn red_output(&mut self) -> Option<PathBuf> {
        if self.red_kept.is_none() {
            let evidence = PathBuf::from(&self.evidence);
            let from = self.pass.clone().unwrap_or_else(|| evidence.clone());
            self.red_kept = io::keep_red_pass(&self.env.run, self.batch, &from, &evidence);
        }
        self.red_kept.clone()
    }

    fn keep_own_commits(&self) {
        if let Err(e) = vm::keep_round_commits(Path::new(&self.evidence), &self.own_commits) {
            eprintln!(
                "batcher {}: could not keep the round's own commits for attribution: {e}",
                self.repo.name
            );
        }
    }
}

impl LiveOps<'_> {
    /// The first pass's hold: waits on the pass-0 merge rows and decides who runs, mended tips in.
    fn hold_on_merges(&mut self, batch: &str, members: &[Member]) -> Result<drive::Mended, String> {
        let mut lc = endpass::LcMenders {
            env: self.env,
            batch,
            pass: 0,
            serve: None,
        };
        let deadline = mend_deadline()?;
        let failures = match endpass::settle_merges(&mut lc, deadline, pickup_deadline()?)? {
            Some(failures) => failures,
            None => endpass::unopened_merge_failures(&self.pending),
        };
        let owners = endpass::mended_owners(&failures);
        let mut mended = BTreeMap::new();
        if !owners.is_empty() {
            let env = self.env;
            let ids = owners.join(",");
            let reply = endpass::retried(&mut lc, deadline, |_| {
                io::lcq(env, &["mending", "tips", "--batch", batch, "--beads", &ids])
            })?;
            mended = endpass::mended_tips(&reply, &owners, members)?;
            for m in members {
                if let Some(tip) = mended.get(&m.id) {
                    for note in
                        resolution::mender_proof_notes(self.env, self.wt, &m.id, &m.tip, tip)
                    {
                        let _ = io::bead_note(self.env, &m.id, &note);
                    }
                }
            }
        }
        let decision = batcher::mender::decide(members, &mended, &failures);
        Ok(drive::Mended {
            next: decision.next,
            failures: failures.clone(),
            unattributed: decision.unattributed,
            suites: failures.into_iter().map(|f| f.suite).collect(),
        })
    }

    /// The mender of `red` on the batch's current pass, opened when the pass did not open it,
    /// waited on to its deadline.
    fn wait_on_mender(
        &mut self,
        batch: &str,
        red: &str,
        serve: &mut dyn FnMut(),
    ) -> Result<batcher::mender::Failure, String> {
        let deadline = if drive::is_test_phase(red) {
            cfg_parse::<i64>("SPIRA_MENDER_DEADLINE_SECS")?
        } else {
            mend_deadline()?
        };
        let env = self.env;
        let mut lc = endpass::LcMenders {
            env,
            batch,
            pass: 0,
            serve: Some(serve),
        };
        let (repo, mend_pass) = (self.repo, &self.mend_pass);
        endpass::open_and_answer(
            &mut lc,
            red,
            deadline,
            pickup_deadline()?,
            |lc| {
                lc.pass = batch_pass(env, batch)?;
                mend_pass.set(lc.pass);
                Ok(())
            },
            || io::round_failed(env, repo, batch, red),
        )
    }

    fn read_returns(&self, batch: &str) -> Result<Vec<batcher::mender::Failure>, String> {
        let (pass, returned) =
            returned_from_listing(&io::lcq(self.env, &["mending", "list", "--batch", batch])?)?;
        if let Some(pass) = pass {
            self.mend_pass.set(pass);
        }
        Ok(returned)
    }

    fn eject_failed(&self, id: &str, batch: &str, e: String) -> String {
        let said = io::eject_failure(id, batch, e);
        if io::HeldEject::parse(&said).is_some() {
            println!(
                "batcher {}: eject of {id} from {batch} held: a pass of the round is running",
                self.repo.name
            );
        } else {
            println!("batcher {}: {said}", self.repo.name);
        }
        said
    }

    fn eject_with(
        &mut self,
        member: &Member,
        suites: &[String],
        fails: &[(String, String)],
        owner: bool,
        returned: Option<&str>,
        resolution: Option<(
            &batcher::pathattr::ResolutionPaths,
            batcher::pathattr::Fault,
        )>,
    ) -> Result<(), String> {
        if owner {
            redtip::record(&self.env.run, &self.repo.name, &member.id, &member.tip);
            for suite in suites {
                let _ = spira_config::proof::record_failing_tests(
                    &self.env.run,
                    &member.id,
                    suite,
                    &[],
                );
            }
            let files = self.changed.get(&member.id).cloned().unwrap_or_default();
            io::record_ejection(
                self.env,
                &member.id,
                &member.tip,
                &files,
                (Path::new(&self.evidence), self.pass.as_deref()),
                suites,
                fails,
            );
            io::reference_round_logs(
                self.env,
                &mut self.send_back,
                Path::new(&self.evidence),
                self.pass.as_deref(),
                &member.id,
            );
        }
        match self.batch {
            Some(batch) => {
                let ejected = match returned {
                    Some(lead) => io::round_eject_returned(
                        self.env, self.repo, batch, &member.id, suites, fails, lead,
                    ),
                    None => io::round_eject(
                        self.env, self.repo, batch, &member.id, suites, fails, owner, resolution,
                    ),
                };
                if let Err(e) = ejected {
                    return Err(self.eject_failed(&member.id, batch, e));
                }
            }
            None => io::eject_member(
                self.env,
                &self.repo.name,
                &member.id,
                suites,
                fails,
                owner,
                resolution,
            ),
        }
        println!(
            "{}",
            ejected_event(&Ejection {
                id: member.id.clone(),
                suites: suites.to_vec()
            })
            .text
        );
        self.lifted
            .restore_rows_of(&member.id, Path::new(&self.evidence))
    }
}

/// The `round-attribution` row of one answer: `owner` is who the judge returned, else empty.
fn answer_fields(repo: &str, round: &str, a: &drive::Answer) -> Vec<(&'static str, String)> {
    vec![
        ("repo", repo.to_string()),
        ("round", round.to_string()),
        ("suite", a.red.clone()),
        ("outcome", a.said.to_string()),
        ("owner", a.owners.join(",")),
        ("attribution_secs", a.secs.to_string()),
    ]
}

impl drive::RoundOps for LiveOps<'_> {
    fn eject(&mut self, member: &Member, suites: &[String], owner: bool) -> Result<(), String> {
        let fails: Vec<(String, String)> = suites
            .iter()
            .filter_map(|s| {
                io::suite_first_fail(Path::new(&self.evidence), self.pass.as_deref(), s)
                    .map(|l| (s.clone(), l))
            })
            .collect();
        self.eject_with(member, suites, &fails, owner, None, None)
    }

    fn record_failing(&mut self, member: &Member, check: &str, ids: &[String]) {
        if let Err(e) =
            spira_config::proof::record_failing_tests(&self.env.run, &member.id, check, ids)
        {
            eprintln!("batcher: failing tests of {} not recorded: {e}", member.id);
        }
    }

    fn eject_returned(
        &mut self,
        member: &Member,
        suites: &[String],
        why: &str,
    ) -> Result<(), String> {
        let fails: Vec<(String, String)> = suites
            .iter()
            .filter_map(|s| {
                io::suite_first_fail(Path::new(&self.evidence), self.pass.as_deref(), s)
                    .map(|l| (s.clone(), l))
            })
            .collect();
        let lead = io::returned_lead(
            suites,
            self.mend_pass.get(),
            self.batch.unwrap_or_default(),
            why,
        );
        self.eject_with(member, suites, &fails, true, Some(&lead), None)
    }

    fn eject_seeded(&mut self, member: &Member, why: &str) -> Result<(), String> {
        let suites = [drive::SEEDS.to_string()];
        self.eject_with(member, &suites, &[], true, Some(why), None)
    }

    fn package_graph(&self) -> Option<batcher::unitattr::PackageGraph> {
        // EXTERNAL: cargo — the workspace's package graph
        let out = gitport::output(
            spira_config::bounded::bounded("cargo")
                .current_dir(self.wt)
                .args([
                    "metadata",
                    "--format-version",
                    "1",
                    "--no-deps",
                    "--offline",
                ]),
        )
        .ok()?;
        out.status
            .success()
            .then(|| io::package_graph(&String::from_utf8_lossy(&out.stdout)))
            .flatten()
    }

    fn settle_merges(&mut self, members: &[Member]) -> Option<Result<drive::Mended, String>> {
        let batch = self.batch.filter(|_| !self.pending.is_empty())?;
        let held = self.hold_on_merges(batch, members);
        self.pending.clear();
        Some(held)
    }

    fn eject_unmerged(&mut self, member: &Member, why: &str) -> Result<(), String> {
        let batch = self
            .batch
            .ok_or_else(|| format!("{} has no round to leave", member.id))?;
        let note = format!("{} leaves round {batch}: no mender resolved its conflict, so it needs a rebase.\n{why}", member.id);
        let unissued = |step: &str, e: String| {
            let said = io::eject_unissued(&member.id, batch, step, &e);
            println!("batcher {}: {said}", self.repo.name);
            said
        };
        io::bead_note(self.env, &member.id, &note)
            .map_err(|e| unissued("its note was not written", e))?;
        io::send_back_unmerged(self.env, &member.id, &member.tip)
            .map_err(|e| unissued("it was not sent back", e))?;
        io::round_eject_unmerged(self.env, self.repo, batch, &member.id, &note)
            .map_err(|e| self.eject_failed(&member.id, batch, e))
    }

    fn rebuild(&mut self, survivors: &[Member]) -> Result<Vec<Member>, String> {
        let rebuilt = merge_round(
            self.env,
            self.repo,
            self.wt,
            &self.start_sha,
            survivors.to_vec(),
            &self.own_commits,
        );
        self.keep_own_commits();
        rebuilt
    }

    fn base_moved(&mut self, members: &[Member]) -> Result<Option<(String, Vec<Member>)>, String> {
        let sha = io::resolve_base_sha(self.repo)?;
        if sha == self.start_sha {
            return Ok(None);
        }
        self.start_sha = sha.clone();
        self.changed = members
            .iter()
            .map(|m| (m.id.clone(), io::changed_paths(self.repo, &sha, &m.tip)))
            .collect();
        let rebuilt = merge_round(
            self.env,
            self.repo,
            self.wt,
            &sha,
            members.to_vec(),
            &self.own_commits,
        )?;
        Ok(Some((sha, rebuilt)))
    }

    fn incident(&mut self, kind: &str, suites: &[String], detail: &str) {
        let evidence = if detail.is_empty() {
            self.evidence.clone()
        } else {
            format!("{detail}\n{}", self.evidence)
        };
        let what = match kind {
            "unattributed" => "local red could not be attributed to anyone",
            "mender-page" => "the menders' passes ended in a box fault the loop cannot fix",
            drive::CONFIG_DELTA => "the merged config delta does not apply",
            drive::ATTRIBUTION_STALLED => "the attribution leg made no progress past its bound",
            _ => "workspace failed to build",
        };
        match io::file_local_red_incident(
            self.env,
            self.repo,
            suites,
            &self.round_branch,
            &evidence,
            kind,
        ) {
            Ok(id) => println!(
                "batcher {}: {what} ({}) — raised {id}",
                self.repo.name,
                suites.join(",")
            ),
            Err(e) => println!(
                "batcher {}: {what} ({}) — could not raise it: {e}",
                self.repo.name,
                suites.join(",")
            ),
        }
    }

    fn branch_heads(&self, members: &[Member]) -> BTreeMap<String, String> {
        let mut heads = io::repo_branch_tips(self.repo).unwrap_or_default();
        heads.retain(|id, _| members.iter().any(|m| &m.id == id));
        heads
    }

    fn adding(&self, suite: &str, members: &[batcher::core::Id]) -> Vec<batcher::core::Id> {
        let path = format!("spira/{suite}");
        members
            .iter()
            .filter(|m| {
                self.tips
                    .get(*m)
                    .is_some_and(|t| io::adds_path(&self.repo.path, &self.start_sha, t, &path))
            })
            .cloned()
            .collect()
    }

    fn disable_flips(&mut self, tests: &[(String, String)]) -> Result<(), String> {
        let registry = spira_config::release_env::tool("test-registry")?;
        let red = self.red_output();
        let (env, repo, branch) = (self.env, self.repo, self.round_branch.clone());
        let rows = io::disable_flips_quoting(
            env,
            repo,
            &registry,
            Path::new(&self.evidence),
            &branch,
            red.as_deref(),
            tests,
        )?;
        if let Some(batch) = self.batch {
            let judged: Vec<String> = tests.iter().map(|(t, _)| t.clone()).collect();
            io::keep_flip_judgement(&self.env.run, batch, &judged)?;
        }
        for r in rows {
            println!(
                "batcher {}: {} flipped — disabled until {}, follow-up {}",
                repo.name,
                r.test,
                io::date_of(r.until),
                r.bead
            );
        }
        Ok(())
    }

    fn flip_judgements(&self) -> Vec<Vec<String>> {
        self.batch
            .map(|batch| io::flip_judgements(&self.env.run, batch))
            .unwrap_or_default()
    }

    fn probe_dir(&self) -> Option<PathBuf> {
        self.batch
            .map(|batch| self.env.run.join("rounds").join(format!("{batch}.probes")))
    }

    fn round_reach(&mut self) -> Option<drive::RoundReach> {
        // EXTERNAL: git — the round tree's change against its base
        let diff = gitport::output(
            spira_config::bounded::bounded("git")
                .arg("-C")
                .arg(self.wt)
                .args([
                    "diff",
                    "--raw",
                    "-z",
                    "--no-renames",
                    &self.start_sha,
                    "HEAD",
                ]),
        )
        .ok()
        .filter(|o| o.status.success())?;
        // EXTERNAL: cargo — the workspace's members and their edges
        let meta = gitport::output(
            spira_config::bounded::bounded("cargo")
                .current_dir(self.wt)
                .args([
                    "metadata",
                    "--format-version",
                    "1",
                    "--no-deps",
                    "--offline",
                ]),
        )
        .ok()
        .filter(|o| o.status.success())?;
        let reach = gate::compose::reach(
            &diff.stdout,
            &String::from_utf8_lossy(&meta.stdout),
            self.wt,
        )
        .ok()?;
        Some(drive::RoundReach {
            reading: reach.reading(),
            crates: reach.crates,
        })
    }

    fn unreached_reruns(&self) -> Vec<drive::UnreachedRerun> {
        let Some(dir) = self.probe_dir() else {
            return vec![];
        };
        let Ok(entries) = std::fs::read_dir(&dir) else {
            return vec![];
        };
        entries
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("unreached-"))
            .filter_map(|e| std::fs::read_to_string(e.path()).ok())
            .filter_map(|t| drive::UnreachedRerun::from_json(&t).ok())
            .collect()
    }

    fn record_unreached(&mut self, rerun: &drive::UnreachedRerun) -> Result<(), String> {
        let dir = self.probe_dir().ok_or("the round has no probe directory")?;
        let dir = dir.display().to_string();
        std::fs::create_dir_all(&dir).map_err(|e| format!("{dir}: {e}"))?;
        let to = drive::UnreachedRerun::path(&dir, &rerun.suite);
        let tmp = format!("{to}.tmp");
        std::fs::write(&tmp, rerun.to_json())
            .and_then(|()| std::fs::rename(&tmp, &to))
            .map_err(|e| format!("{to}: {e}"))
    }

    fn first_run_output(&mut self, tests: &[String]) -> String {
        let Some(red) = self.red_output() else {
            return String::new();
        };
        tests
            .iter()
            .filter_map(|t| spira_config::red_pass::failing_block(&red, t))
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn file_unreached_flips(&mut self, flips: &[(String, String)]) -> Result<(), String> {
        let red = self.red_output();
        let (env, repo, branch) = (self.env, self.repo, self.round_branch.clone());
        io::file_unreached_flips_with(
            &io::StoreRecords::new(env.home.clone()),
            &repo.name,
            &mut |test, reading| {
                io::file_unreached_flip_bead(env, repo, test, &branch, reading, red.as_deref())
            },
            flips,
            &mut |test, bead| {
                println!(
                    "batcher {}: {test} was red and green on a rerun of the same tree — fix item {bead}",
                    repo.name
                );
            },
        )
    }

    fn await_rerun_red_mender(
        &mut self,
        red: &str,
        _members: &[Member],
        _rerun: &drive::UnreachedRerun,
        serve: &mut dyn FnMut(),
    ) -> Result<batcher::mender::Failure, String> {
        let batch = self.batch.ok_or("the round has no batch")?;
        io::round_reask(self.env, self.repo, batch, red)?;
        self.wait_on_mender(batch, red, serve)
    }

    fn record_answer(&mut self, a: &drive::Answer) {
        let asked = now().saturating_sub(a.secs);
        self.first_red = Some(self.first_red.map_or(asked, |f| f.min(asked)));
        let round = self
            .batch
            .map_or_else(|| self.round.clone(), str::to_string);
        io::tsd_append(
            self.env,
            "round-attribution",
            &answer_fields(&self.repo.name, &round, a),
        );
    }

    fn await_red_mender(
        &mut self,
        red: &str,
        _members: &[Member],
        serve: &mut dyn FnMut(),
    ) -> Result<batcher::mender::Failure, String> {
        let batch = self.batch.ok_or("the round has no batch")?;
        self.wait_on_mender(batch, red, serve)
    }

    fn mended_tips(&mut self, members: &[Member]) -> Result<BTreeMap<String, String>, String> {
        let Some(batch) = self.batch else {
            return Ok(BTreeMap::new());
        };
        let ids: Vec<String> = members.iter().map(|m| m.id.clone()).collect();
        let env = self.env;
        let mut lc = endpass::LcMenders {
            env,
            batch,
            pass: self.mend_pass.get(),
            serve: None,
        };
        let beads = ids.join(",");
        let reply = endpass::retried(&mut lc, mend_deadline()?, |_| {
            io::lcq(
                env,
                &["mending", "tips", "--batch", batch, "--beads", &beads],
            )
        })?;
        let tips = endpass::mended_tips(&reply, &ids, members)?;
        self.mended |= !tips.is_empty();
        Ok(tips)
    }

    fn carry_expired_mend(
        &mut self,
        reds: &[&str],
        members: &[Member],
    ) -> Result<drive::Carried, String> {
        let Some(batch) = self.batch else {
            return Ok(Default::default());
        };
        let env = self.env;
        let round = batcher_cut::expired::Round {
            name: &self.repo.name,
            repo: &self.repo.path,
            base: &self.start_sha,
            batch,
            pass: self.mend_pass.get(),
        };
        let carried =
            batcher_cut::expired::carry(&mut |args| io::lcq(env, args), &round, reds, members)?;
        self.mended |= !carried.tips.is_empty();
        Ok(carried)
    }

    fn prior_pass_without_verdict(&mut self) -> Result<Option<String>, String> {
        let Some(batch) = self.batch else {
            return Ok(None);
        };
        let listed = io::lcq_held(self.env, &["list", "--batches", "--batch", batch])?;
        endpass::pass_without_verdict(&listed, batch)
    }

    fn live_mender_reds(&mut self) -> Result<Vec<String>, String> {
        let Some(batch) = self.batch else {
            return Ok(vec![]);
        };
        let env = self.env;
        let mut lc = endpass::LcMenders {
            env,
            batch,
            pass: 0,
            serve: None,
        };
        endpass::retried(&mut lc, mend_deadline()?, |_| {
            Ok(endpass::live_reds(
                &endpass::all_rows(env, batch)?,
                batch_pass(env, batch)?,
            ))
        })
    }

    fn mender_returns(&self) -> Vec<batcher::mender::Failure> {
        let Some(batch) = self.batch else {
            return vec![];
        };
        let every = std::time::Duration::from_secs(endpass::POLL_SECS as u64);
        if let Some((at, read)) = &*self.returns_read.borrow() {
            if at.elapsed() < every {
                return read.clone();
            }
        }
        let read = self.read_returns(batch).unwrap_or_else(|e| {
            eprintln!(
                "batcher {}: reading the mending rows mid-pass: {e}",
                self.repo.name
            );
            vec![]
        });
        *self.returns_read.borrow_mut() = Some((std::time::Instant::now(), read.clone()));
        read
    }
}

/// The commit `rev` names in `repo`, if any.
fn git_rev(repo: &Repo, rev: &str) -> Option<String> {
    let o = gitport::output(
        spira_config::bounded::bounded("git")
            .arg("-C")
            .arg(&repo.path)
            .args(["rev-parse", "--verify", "-q", rev]),
    )
    .ok()?;
    o.status
        .success()
        .then(|| String::from_utf8_lossy(&o.stdout).trim().to_string())
}

/// Resets the round worktree to `start_sha` and merges `members` in order. Same closure rule
/// as the initial cut (core::combine): a member whose tip merged Empty because a stacked
/// dependent already carried it is kept; one Empty for any other reason, or a fresh
/// conflict, drops out.
fn merge_round(
    env_: &Env,
    repo: &Repo,
    wt: &Path,
    start_sha: &str,
    members: Vec<Member>,
    own: &vm::RoundCommits,
) -> Result<Vec<Member>, String> {
    merge_round_keeping(env_, repo, wt, start_sha, members, own, &Default::default())
}

/// [`merge_round`] keeping `pending` members that do not merge: their conflict is a mender's, so
/// they stay in the round out of the tree.
fn merge_round_keeping(
    env_: &Env,
    repo: &Repo,
    wt: &Path,
    start_sha: &str,
    mut members: Vec<Member>,
    own: &vm::RoundCommits,
    pending: &std::collections::BTreeSet<String>,
) -> Result<Vec<Member>, String> {
    io::worktree_reset(repo, wt, start_sha)?;
    let merges: BTreeMap<String, MergeResult> = members
        .iter()
        .map(|m| (m.id.clone(), io::merge_member(env_, wt, &m.id, &m.tip)))
        .collect();
    let before = members.clone();
    members.retain(|m| match merges.get(&m.id) {
        Some(MergeResult::Ok) => true,
        Some(MergeResult::Empty) => stacked_into(&before, &m.id),
        _ => pending.contains(&m.id),
    });
    match io::fold_config_delta(env_, wt, &members) {
        Ok(sha) => own.borrow_mut().extend(sha),
        Err(e) => eprintln!("batcher {}: config delta not folded: {e}", repo.name),
    }
    Ok(members)
}

fn staged_worktree(env_: &Env, repo: &Repo) -> PathBuf {
    env_.run
        .join("worktree")
        .join(format!(".batcher-{}-staged", repo.name))
}

/// What stabilizing a round came to. `Emptied` means every culprit was ejected, so the pool
/// holds only survivors and the next cut is owed at once; `Blocked` means something is still red.
enum Stabilized {
    Stable(StableRound),
    Blocked,
    /// Nothing was judged: the round is abandoned and no member is charged.
    Held(String),
    Emptied,
    Abandoned,
}

/// Enforces law-a-round-takes-certified-tips (amended 2026-09-27): a round that is red on its
/// own corpus is never sent on. The corpus runs on the round VM with concurrent attribution
/// (DESIGN.md §4): each red is attributed while the corpus still runs; every owner is ejected
/// with its suites; only those suites re-run on the survivors' release build. Flaky and base
/// reds do not block (a base red is raised as an incident); an unattributed red or a workspace that
/// does not build does. Returns `Blocked` or `Emptied` for a round that cannot land — the caller opens
/// no PR and changes no open-batch record, as if the round had never been cut.
fn append_round(env_: &Env, deny: Option<&vm::DenySnapshot>, fields: &[(&str, String)]) {
    let mut all = fields.to_vec();
    all.extend(deny.into_iter().flat_map(|d| d.fields()));
    io::tsd_append_round(env_, &all);
}

fn clear_claimed_rows(env_: &Env, repo: &Repo, round: &str, claims: &[(String, String)]) {
    if claims.is_empty() {
        return;
    }
    let registry = match spira_config::release_env::tool("test-registry") {
        Ok(r) => r,
        Err(e) => {
            return println!(
                "batcher {}: landed but claimed registry rows were not cleared: {e}",
                repo.name
            )
        }
    };
    let failed = io::activate_claimed_with(
        &mut |test, reason| io::registry_activate(&registry, env_, test, reason),
        round,
        claims,
    );
    for (test, why) in failed {
        println!(
            "batcher {}: landed but claimed row {test} was not cleared: {why}",
            repo.name
        );
    }
}

fn resolve_deny(env_: &Env, at: u64) -> Result<vm::DenySnapshot, pace::CutError> {
    snapshot_from(io::deny_list_snapshot(env_, at), at)
}

fn snapshot_from(
    resolved: Result<String, String>,
    at: u64,
) -> Result<vm::DenySnapshot, pace::CutError> {
    let text = resolved.map_err(|e| {
        pace::CutError::new(
            pace::CutKind::Other,
            format!("no round cut — the deny list could not be resolved: {e}"),
        )
    })?;
    Ok(vm::DenySnapshot {
        text,
        at,
        lifted: vec![],
        claimed: vec![],
    })
}

#[allow(clippy::too_many_arguments)]
fn stabilize_unlocked(
    env_: &Env,
    repo: &Repo,
    wt: &Path,
    start_sha: &str,
    starting: Vec<Member>,
    batch: Option<&str>,
    stage: &[Member],
    deny: &vm::DenySnapshot,
) -> Result<Stabilized, pace::CutError> {
    let wait_secs = cfg_parse::<u64>("SPIRA_QUEUE_LOCK_WAIT")?;
    io::unlocked(env_, &repo.name, batch, wait_secs, || {
        stabilize_round(env_, repo, wt, start_sha, starting, batch, stage, deny)
    })?
}

#[allow(clippy::too_many_arguments)]
fn stabilize_round(
    env_: &Env,
    repo: &Repo,
    wt: &Path,
    start_sha: &str,
    starting: Vec<Member>,
    batch: Option<&str>,
    stage: &[Member],
    deny: &vm::DenySnapshot,
) -> Result<Stabilized, pace::CutError> {
    let own_commits = vm::RoundCommits::default();
    let pending: std::collections::BTreeSet<String> = match batch {
        Some(b) => endpass::pending_merges(&endpass::all_rows(env_, b)?),
        None => Default::default(),
    };
    let mut members =
        merge_round_keeping(env_, repo, wt, start_sha, starting, &own_commits, &pending)?;
    if let Some(batch) = batch {
        let held: Vec<(String, String)> = members
            .iter()
            .map(|m| (m.id.clone(), m.tip.clone()))
            .collect();
        let marked = io::gate_red_marks(env_, &held);
        if !marked.is_empty() {
            for (id, mark) in &marked {
                match io::round_eject_gate_red(env_, repo, batch, id, mark) {
                    Ok(()) => println!("batcher {}: ejected {id} from round {batch} — its own gate was red at this tip ({mark})", repo.name),
                    Err(e) => println!("batcher {}: could not eject gate-red {id} from round {batch}: {e}", repo.name),
                }
            }
            members.retain(|m| !marked.iter().any(|(id, _)| *id == m.id));
            members =
                merge_round_keeping(env_, repo, wt, start_sha, members, &own_commits, &pending)?;
        }
    }
    if members.is_empty() {
        println!(
            "{}",
            skipped_event("round emptied rebuilding the tree").text
        );
        return Ok(Stabilized::Emptied);
    }
    let round = now().to_string();
    let round_branch = format!("spira/batcher-attr/{}-{round}", repo.name);
    io::set_branch(repo, &round_branch, &io::head_of(wt)?)?;

    if repo.land == Land::Forge
        || (repo.land == Land::Local
            && (gate::own::declares_own_testenv(wt) || io::policy_governs(repo)))
    {
        let head = io::head_of(wt)?;
        return Ok(Stabilized::Stable(StableRound {
            members,
            head,
            attribution_seconds: None,
            regreen_seconds: None,
            staged: None,
            deny: None,
            claimed: vec![],
        }));
    }
    let changed: BTreeMap<String, Vec<String>> = members
        .iter()
        .map(|m| (m.id.clone(), io::changed_paths(repo, start_sha, &m.tip)))
        .collect();

    let member_ids: Vec<String> = members.iter().map(|m| m.id.clone()).collect();
    let rows = deny.test_rows();
    let claims: Vec<(String, String)> = members
        .iter()
        .flat_map(|m| {
            io::member_claims(repo, start_sha, &m.tip, &rows)
                .into_iter()
                .map(|t| (t, m.id.clone()))
        })
        .collect();
    let (lifted_deny, lifted) = deny.lifting(&member_ids, &claims);
    let deny = &lifted_deny;
    let mut runner = vm::VmRunner::new(env_, repo, wt, start_sha, &round, changed.clone())?
        .with_round_commits(own_commits.clone())
        .in_batch(batch)
        .with_deny_list(deny)?;
    if let Err(e) = vm::keep_round_commits(&runner.results, &own_commits) {
        eprintln!(
            "batcher {}: could not keep the round's own commits for attribution: {e}",
            repo.name
        );
    }
    let stage_bg = match batch {
        Some(_) if !stage.is_empty() && !env_.hypervisor.fits_a_staged_round() => {
            println!("batcher {}: no round staged — the hypervisor cannot hold the staged round beside this one and a CI runner", repo.name);
            None
        }
        Some(_) if !stage.is_empty() => {
            match io::round_stage_spawn(env_, repo, &staged_worktree(env_, repo), stage) {
                Ok(bg) => Some(bg),
                Err(e) => {
                    println!("batcher {}: {e} — no round staged", repo.name);
                    None
                }
            }
        }
        _ => None,
    };
    let mut ops = LiveOps {
        env: env_,
        repo,
        wt,
        start_sha: start_sha.to_string(),
        round_branch: round_branch.clone(),
        evidence: runner.results.display().to_string(),
        pass: None,
        round,
        changed,
        own_commits,
        tips: members
            .iter()
            .map(|m| (m.id.clone(), m.tip.clone()))
            .collect(),
        first_red: None,
        batch,
        pending,
        mended: false,
        send_back: None,
        mend_pass: Default::default(),
        lifted: io::LiftedRows::new(lifted),
        returns_read: Default::default(),
        red_kept: None,
    };
    let end = drive::attribute_round(&mut runner, &mut ops, &[], members);
    runner.close();
    let harness_fault = runner.harness_fault();
    if let (Some(b), false) = (batch, matches!(end, Ok(drive::RoundEnd::Land { .. }))) {
        io::keep_round_results(
            &env_.run,
            b,
            &runner.results,
            Some(&io::rounds_prune(env_, b)),
        );
    }
    let staged = stage_bg.and_then(|bg| io::round_stage_done(repo, bg));
    let end = end.map_err(|e| {
        pace::CutError::new(
            if harness_fault {
                pace::CutKind::Infra
            } else {
                pace::CutKind::Other
            },
            e,
        )
    });
    match end? {
        drive::RoundEnd::Land {
            members,
            attribution_secs,
        } => {
            let head = io::head_of(wt)?;
            if git_rev(repo, &round_branch).as_deref() != Some(head.as_str()) {
                io::set_branch(repo, &format!("{round_branch}-survivors"), &head)?;
            }
            Ok(Stabilized::Stable(StableRound {
                members,
                head,
                attribution_seconds: attribution_secs,
                regreen_seconds: ops.first_red.map(|f| now().saturating_sub(f)),
                staged,
                claimed: ops.lifted.standing_claims(),
                deny: Some(vm::DenySnapshot {
                    lifted: deny.lifted.clone(),
                    claimed: deny.claimed.clone(),
                    ..vm::DenySnapshot::from_pass(&runner.results).unwrap_or_else(|| deny.clone())
                }),
            }))
        }
        drive::RoundEnd::Blocked(why) | drive::RoundEnd::EjectRefused(why) => {
            println!("batcher {}: round blocked — {why}", repo.name);
            Ok(Stabilized::Blocked)
        }
        drive::RoundEnd::Faulted(why)
        | drive::RoundEnd::Environment(why)
        | drive::RoundEnd::Stalled(why)
        | drive::RoundEnd::SetupFault(why) => {
            println!("batcher {}: {why}", repo.name);
            Ok(Stabilized::Held(why))
        }
        drive::RoundEnd::Emptied(why) => {
            println!("batcher {}: round emptied — {why}", repo.name);
            Ok(Stabilized::Emptied)
        }
        drive::RoundEnd::FlipLimit { tests } => {
            println!("batcher {}: the round flipped on a different test in every pass ({}) — stopped, no member charged", repo.name, tests.join(","));
            Ok(Stabilized::Blocked)
        }
        drive::RoundEnd::Abandoned => {
            println!(
                "batcher {}: the round was abandoned while it ran — stopped, no verdict written",
                repo.name
            );
            Ok(Stabilized::Abandoned)
        }
    }
}

/// A re-cut is owed, not a pause: the same members go again and their red to a mender again.
fn end_unjudged(env_: &Env, repo: &Repo, batch: &str, why: &str) {
    io::round_release_unjudged(env_, repo, batch, why);
    io::write_local_verdict(env_, &repo.name, io::RECUT_VERDICT, why);
}

/// queue.local's terminal step: `terminal_ready` gates the round on the every-member-named,
/// bins-present contract before anything changes, then the round's own `queue round certify`
/// and `queue round land` do the rest. Never rebuilds binaries (law-deploy-the-tested-artifacts).
#[allow(clippy::too_many_arguments)]
fn finish_local_round(
    env_: &Env,
    repo: &Repo,
    wt: &Path,
    base_sha: &str,
    round_start: u64,
    stable: &StableRound,
    batch: &str,
    attested: bool,
) -> Result<Option<io::Promotion>, pace::CutError> {
    let head = io::head_of(wt)?;
    let named = io::named_ids(repo, base_sha, &head, &stable.members);
    let governed = io::policy_governs(repo);
    let bins_ok =
        io::bins_present(repo, wt, &head) || gate::own::declares_own_testenv(wt) || governed;

    let refuse = |msg: String| {
        println!("{msg}");
        io::round_abandon(env_, repo, batch, &msg, "refused");
        let at = now();
        pace::stop_on_repeat(&env_.run, &repo.name, batch, &msg, at);
        io::write_local_verdict(env_, &repo.name, "red", &msg);
        append_round(
            env_,
            stable.deny.as_ref(),
            &[
                ("repo", repo.name.clone()),
                ("verdict", "refused".to_string()),
                ("duration_ms", ((now() - round_start) * 1000).to_string()),
                ("base", base_sha.to_string()),
            ],
        );
        Ok(None)
    };

    if let Err(refusal) = batcher::core::terminal_ready(&stable.members, &named, bins_ok) {
        return refuse(format!(
            "batcher {}: refused to land locally at {head} — {refusal}",
            repo.name
        ));
    }

    let on_record = io::round_members(env_, repo, batch)?;
    let kept: Vec<&str> = stable.members.iter().map(|m| m.id.as_str()).collect();
    if on_record.iter().map(String::as_str).collect::<Vec<_>>() != kept {
        return refuse(format!(
            "batcher {}: refused to land locally at {head} — the round {batch} holds [{}] but the tree was built from [{}]",
            repo.name,
            on_record.join(" "),
            kept.join(" ")
        ));
    }

    // The batcher's own full-corpus run on `stable.head` is the round's certification
    // (queue/DESIGN.md §8 D12); the verb refuses any head but the round worktree's own.
    if attested {
        println!(
            "batcher {}: the staged pass certified the round's tree (attested at {})",
            repo.name, stable.head
        );
    } else {
        let attest = (!governed && !gate::own::declares_own_testenv(wt))
            .then_some((stable.head.as_str(), 0));
        match io::round_certify(env_, repo, batch, attest, Some(&head)) {
            io::Certified::Green => println!(
                "batcher {}: certified the round's tree (round GREEN at {})",
                repo.name, stable.head
            ),
            // Left open with its recorded red: the scheduler's batcher puts it to the judge.
            io::Certified::Red { output } => {
                let msg = format!(
                    "batcher {}: round {batch} is red at {head} and held for the judge ({output})",
                    repo.name
                );
                println!("{msg}");
                io::write_local_verdict(env_, &repo.name, "red", &msg);
                append_round(
                    env_,
                    stable.deny.as_ref(),
                    &[
                        ("repo", repo.name.clone()),
                        ("verdict", "held".to_string()),
                        ("duration_ms", ((now() - round_start) * 1000).to_string()),
                        ("base", base_sha.to_string()),
                    ],
                );
                return Ok(None);
            }
            io::Certified::Failed(e) => {
                let refused = refuse(format!(
                    "batcher {}: refused to land locally at {head} — cannot certify the round: {e}",
                    repo.name
                ));
                return match e.kind {
                    pace::CutKind::Infra => Err(e),
                    _ => refused,
                };
            }
        }
    }
    let stage_test =
        stable
            .staged
            .as_ref()
            .and_then(|_| match io::round_stage_test_spawn(env_, repo) {
                Ok(bg) => Some(bg),
                Err(e) => {
                    println!("batcher {}: {e}", repo.name);
                    None
                }
            });

    let certified: Vec<(String, String)> = stable
        .members
        .iter()
        .map(|m| (m.id.clone(), m.tip.clone()))
        .collect();
    io::lc_certify_round(env_, &certified, batch);

    let run = io::round_land(env_, repo, batch);
    let run = match run {
        Ok(r) => r,
        Err(e) => {
            if let Some(bg) = stage_test {
                io::round_stage_test_done(repo, bg);
            }
            return Err(e.into());
        }
    };
    let mut landed = run.outcome;
    let alarm = match landed {
        io::LandOutcome::Refused => Some(format!("refused: {}", run.refusal)),
        _ if !io::head_on_base(repo, &head) => {
            landed = io::LandOutcome::Refused;
            Some(format!(
                "queue round land exited as landed but {head} is not an ancestor of {}",
                repo.base
            ))
        }
        _ => None,
    };
    if let Some(detail) = alarm {
        match io::file_land_unverified_incident(env_, repo, &head, &detail) {
            Ok(id) => println!("batcher {}: round head {head} did not land ({detail}) — raised {id}", repo.name),
            Err(e) => println!("batcher {}: round head {head} did not land ({detail}) — could not file the alarm: {e}", repo.name),
        }
    }
    if landed == io::LandOutcome::DeployFault {
        match io::file_deploy_fault_incident(env_, repo, &head) {
            Ok(id) => println!("batcher {}: landed {head} but its release was not activated — raised {id}", repo.name),
            Err(e) => println!("batcher {}: landed {head} but its release was not activated — could not raise it: {e}", repo.name),
        }
    }
    if landed == io::LandOutcome::Refused {
        if let Some(bg) = stage_test {
            io::round_stage_test_done(repo, bg);
        }
        io::round_abandon(
            env_,
            repo,
            batch,
            "queue round land refused — the round did not land",
            "land-refused",
        );
        io::write_local_verdict(
            env_,
            &repo.name,
            "red",
            "queue round land refused — see its own stderr above",
        );
        append_round(
            env_,
            stable.deny.as_ref(),
            &[
                ("repo", repo.name.clone()),
                ("verdict", "refused".to_string()),
                ("duration_ms", ((now() - round_start) * 1000).to_string()),
                ("base", base_sha.to_string()),
            ],
        );
        return Ok(None);
    }

    clear_claimed_rows(env_, repo, batch, &stable.claimed);

    match io::unpause_after_land(env_) {
        Ok(io::Unpause::Cleared) => println!("batcher {}: landed; cut pause cleared", repo.name),
        Ok(io::Unpause::Held) => println!(
            "batcher {}: landed; cut pause stays (deliberate hold)",
            repo.name
        ),
        Ok(_) => {}
        Err(e) => println!(
            "batcher {}: landed but the cut pause was not cleared: {e}",
            repo.name
        ),
    }
    io::write_local_verdict(env_, &repo.name, "green", "");
    io::close_superseded_reds(repo, batch, &head);
    pace::Files::new(&env_.run, &repo.name).clear_refusals();
    println!(
        "batcher {}: landed locally at {head} — {} member(s)",
        repo.name,
        stable.members.len()
    );

    let mut fields = vec![
        ("repo", repo.name.clone()),
        ("verdict", "landed_local".to_string()),
        ("members", stable.members.len().to_string()),
        ("duration_ms", ((now() - round_start) * 1000).to_string()),
        ("base", base_sha.to_string()),
    ];
    if let Some(a) = stable.attribution_seconds {
        fields.push(("attribution_seconds", a.to_string()));
    }
    if let Some(r) = stable.regreen_seconds {
        fields.push(("regreen_seconds", r.to_string()));
    }
    append_round(env_, stable.deny.as_ref(), &fields);

    let Some(bg) = stage_test else {
        return Ok(None);
    };
    io::round_stage_test_done(repo, bg);
    Ok(io::round_promote(env_, repo))
}

fn cut_new_round(
    env_: &Env,
    repo: &Repo,
    pool: &[Member],
    reason: &TriggerReason,
    joined: &std::collections::BTreeMap<String, String>,
) -> Result<(), pace::CutError> {
    let end = cut_new_round_inner(env_, repo, pool, reason, joined);
    io::reap_attribution_branches("batcher", repo);
    end
}

fn cut_new_round_inner(
    env_: &Env,
    repo: &Repo,
    pool: &[Member],
    reason: &TriggerReason,
    joined: &std::collections::BTreeMap<String, String>,
) -> Result<(), pace::CutError> {
    let round_start = now();
    io::fetch_base(repo)?;
    let base_sha = io::resolve_base_sha(repo)?;

    // Prerequisite-first (design stacked-dependents-2026-09-28 §3, "Order"): sorting
    // topologically before order_key's own express/priority/arrival keys is what keeps a
    // stacked prerequisite's merge from landing after its dependent's, which is exactly what
    // used to make it look Empty and get dropped (sequenced below refuses a member whose
    // stack is stale before any of this ever reaches git).
    let sorted = topo_order(pool);
    let sequenced = stack_sequencing(&sorted);

    let wt = env_
        .run
        .join("worktree")
        .join(format!(".batcher-{}", repo.name));
    io::worktree_reset(repo, &wt, &base_sha)?;

    let round = format!("cut-{round_start}");
    let (merges, deleted) = resolution::merge_members(env_, repo, &wt, &sorted, &base_sha, &round);
    let winners: Vec<(String, String)> = sorted
        .iter()
        .filter(|m| merges.get(&m.id) == Some(&MergeResult::Ok))
        .map(|m| (m.id.clone(), m.tip.clone()))
        .collect();
    let mut siblings = BTreeMap::new();
    for m in &sorted {
        if merges.get(&m.id) != Some(&MergeResult::Conflict) || deleted.contains_key(&m.id) {
            continue;
        }
        let found = io::conflict_files(&wt, "HEAD", &m.tip)
            .and_then(|f| io::sibling_conflict(repo, &base_sha, &f, &winners));
        if let Some(found) = found {
            siblings.insert(m.id.clone(), found);
        }
    }

    let combined = combine(&CombineInput {
        pool: &sorted,
        merges: &merges,
        deleted_suites: &deleted,
        sequenced: &sequenced,
        siblings: &siblings,
    });
    for sa in &combined.set_aside {
        println!("{}", batcher::core::evicted_event(sa).text);
        if sa.reason == batcher::core::SetAsideReason::Empty {
            if let Some(m) = sorted.iter().find(|m| m.id == sa.id) {
                io::lc_land_on_base(env_, repo, &m.id, &m.tip, &base_sha);
            }
        }
    }
    if combined.merged.is_empty() {
        println!("{}", skipped_event("no members merged cleanly").text);
        return Ok(());
    }
    let deny = resolve_deny(env_, round_start)?;
    println!("{}", cut_event(reason, &combined, joined).text);

    let batch = if repo.land == Land::Local {
        Some(io::round_open(env_, repo, &wt, &combined.merged)?)
    } else {
        None
    };
    let abandon = |why: &str, cause: &str| {
        if let Some(b) = batch.as_deref() {
            io::round_abandon(env_, repo, b, why, cause);
        }
    };

    let merged_ids: Vec<&str> = combined.merged.iter().map(|m| m.id.as_str()).collect();
    let stage_pool: Vec<Member> = sorted
        .iter()
        .filter(|m| !merged_ids.contains(&m.id.as_str()))
        .cloned()
        .collect();
    let stable = match stabilize_unlocked(
        env_,
        repo,
        &wt,
        &base_sha,
        combined.merged.clone(),
        batch.as_deref(),
        &stage_pool,
        &deny,
    ) {
        Err(e) => {
            abandon(&e.msg, "error");
            return Err(e);
        }
        Ok(Stabilized::Stable(s)) => s,
        Ok(Stabilized::Abandoned) => return Ok(()),
        Ok(Stabilized::Emptied) => {
            abandon(
                "every member was ejected; the survivors are re-cut",
                "emptied",
            );
            io::write_local_verdict(
                env_,
                &repo.name,
                io::RECUT_VERDICT,
                "every member of the round was ejected",
            );
            append_round(
                env_,
                Some(&deny),
                &[
                    ("repo", repo.name.clone()),
                    ("verdict", "emptied".to_string()),
                    ("duration_ms", ((now() - round_start) * 1000).to_string()),
                    ("base", base_sha),
                ],
            );
            return Ok(());
        }
        Ok(Stabilized::Held(why)) => {
            if let Some(b) = batch.as_deref() {
                end_unjudged(env_, repo, b, &why);
            }
            append_round(
                env_,
                Some(&deny),
                &[
                    ("repo", repo.name.clone()),
                    ("verdict", "unjudged".to_string()),
                    ("duration_ms", ((now() - round_start) * 1000).to_string()),
                    ("base", base_sha),
                ],
            );
            return Ok(());
        }
        Ok(Stabilized::Blocked) => {
            abandon("the round was blocked before it could land", "blocked");
            io::write_local_verdict(
                env_,
                &repo.name,
                "red",
                "local corpus red — held before reaching CI",
            );
            append_round(
                env_,
                Some(&deny),
                &[
                    ("repo", repo.name.clone()),
                    ("verdict", "blocked".to_string()),
                    ("duration_ms", ((now() - round_start) * 1000).to_string()),
                    ("base", base_sha),
                ],
            );
            return Ok(());
        }
    };

    let moved = io::moved_members(repo, &base_sha, &stable.members);
    if !moved.is_empty() {
        let msg = format!(
            "batcher {}: refused to open — {} changed since the round was built (new patches); rebuild and retest",
            repo.name,
            moved.join(", ")
        );
        println!("{msg}");
        abandon(&msg, "moved");
        io::write_local_verdict(env_, &repo.name, "red", &msg);
        append_round(
            env_,
            Some(&deny),
            &[
                ("repo", repo.name.clone()),
                ("verdict", "refused".to_string()),
                ("duration_ms", ((now() - round_start) * 1000).to_string()),
                ("base", base_sha),
            ],
        );
        return Ok(());
    }

    if let Some(b) = batch.as_deref() {
        let mut next =
            finish_local_round(env_, repo, &wt, &base_sha, round_start, &stable, b, false)?;
        while let Some(p) = next {
            next = follow_promoted(env_, repo, pool, p)?;
        }
        return Ok(());
    }
    let batch_head = io::head_of(&wt)?;
    Ok(open_round_pr(
        env_,
        repo,
        &stable.members,
        &batch_head,
        round_start,
        stable.attribution_seconds,
        stable.regreen_seconds,
        stable.deny.as_ref(),
    )?)
}

/// The staged round `promote` cut after the round before it landed. Attested, its tree is the
/// one the staged pass judged and it lands on that; otherwise it gets its own pass here, as any
/// opened round does. Either way it ends as the rounds before it did, and may promote nothing
/// further: one stage is staged per cut.
fn follow_promoted(
    env_: &Env,
    repo: &Repo,
    pool: &[Member],
    p: io::Promotion,
) -> Result<Option<io::Promotion>, pace::CutError> {
    let round_start = now();
    let wt = staged_worktree(env_, repo);
    let base_sha = io::resolve_base_sha(repo)?;
    let abandon = |why: &str, cause: &str| io::round_abandon(env_, repo, &p.batch, why, cause);
    let mut members = Vec::new();
    for (id, tip) in &p.members {
        match pool.iter().find(|m| &m.id == id && &m.tip == tip) {
            Some(m) => members.push(m.clone()),
            None => {
                let why = format!("promoted round {} holds {id}@{tip}, which is not in the certified pool at that tip", p.batch);
                println!("batcher {}: {why}", repo.name);
                abandon(&why, "unpooled");
                return Ok(None);
            }
        }
    }
    let stable = if p.attested {
        StableRound {
            members,
            head: p.head.clone(),
            attribution_seconds: None,
            regreen_seconds: None,
            staged: None,
            deny: None,
            claimed: vec![],
        }
    } else {
        let deny = resolve_deny(env_, round_start)?;
        match stabilize_unlocked(
            env_,
            repo,
            &wt,
            &base_sha,
            members,
            Some(&p.batch),
            &[],
            &deny,
        ) {
            Err(e) => {
                abandon(&e.msg, "error");
                return Err(e);
            }
            Ok(Stabilized::Stable(s)) => s,
            Ok(Stabilized::Abandoned) => return Ok(None),
            Ok(Stabilized::Emptied) => {
                abandon(
                    "every member was ejected; the survivors are re-cut",
                    "emptied",
                );
                io::write_local_verdict(
                    env_,
                    &repo.name,
                    io::RECUT_VERDICT,
                    "every member of the round was ejected",
                );
                return Ok(None);
            }
            Ok(Stabilized::Held(why)) => {
                end_unjudged(env_, repo, &p.batch, &why);
                return Ok(None);
            }
            Ok(Stabilized::Blocked) => {
                abandon("the round was blocked before it could land", "blocked");
                io::write_local_verdict(
                    env_,
                    &repo.name,
                    "red",
                    "local corpus red — held before reaching CI",
                );
                return Ok(None);
            }
        }
    };
    let moved = io::moved_members(repo, &base_sha, &stable.members);
    if !moved.is_empty() {
        let msg = format!("batcher {}: refused to open — {} changed since the round was built (new patches); rebuild and retest", repo.name, moved.join(", "));
        println!("{msg}");
        abandon(&msg, "moved");
        io::write_local_verdict(env_, &repo.name, "red", &msg);
        return Ok(None);
    }
    finish_local_round(
        env_,
        repo,
        &wt,
        &base_sha,
        round_start,
        &stable,
        &p.batch,
        p.attested,
    )
}

#[allow(clippy::too_many_arguments)]
fn open_round_pr(
    env_: &Env,
    repo: &Repo,
    merged: &[Member],
    batch_head: &str,
    round_start: u64,
    attribution_seconds: Option<u64>,
    regreen_seconds: Option<u64>,
    deny: Option<&vm::DenySnapshot>,
) -> Result<(), String> {
    // The capture sits between the refusals and the open, so a refused round captures nothing.
    let base_sha = batcher_cut::round_pr_base(repo, merged, batch_head)?;
    let loom = spira_config::process::cfg("SPIRA_LOOM_ADDR").ok();
    let shots = io::batch_shots_section(
        &env_.testenv_bin,
        &env_.run,
        loom.as_deref(),
        &repo.name,
        &base_sha,
        batch_head,
    );
    batcher_cut::open_round_pr_on(
        env_,
        repo,
        merged,
        batch_head,
        &base_sha,
        &shots,
        round_start,
        attribution_seconds,
        regreen_seconds,
        deny,
    )?
    .1
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pass {
    Local,
    Forge,
    All,
}

#[derive(Debug, PartialEq, Eq)]
enum Step {
    Verdict,
    Cut,
}

/// What one pass does for `land`: a queue.forge repo settles its open batch and then cuts (which
/// opens the next one); a queue.local repo only cuts. A repo is never given the other mode's
/// steps, and a repo outside the pass's mode gets none.
fn plan(land: &str, pass: Pass) -> Vec<Step> {
    match (land, pass) {
        ("queue.local", Pass::Local | Pass::All) => vec![Step::Cut],
        ("queue", Pass::Forge | Pass::All) => vec![Step::Verdict, Step::Cut],
        _ => vec![],
    }
}

/// The operator's two holds: `SPIRA_BATCHER_ENABLE` holds the home repository's queue.local rounds
/// (the Concierge cuts those by hand) and no other repo's; `SPIRA_BATCHER_FORGE_ENABLE` holds
/// queue.forge batches. Neither implies the other.
#[derive(Clone, Copy)]
struct Switches {
    local: bool,
    forge: bool,
}

impl Switches {
    fn admits(self, land: &str, is_home: bool) -> bool {
        match land {
            "queue.local" => self.local || !is_home,
            _ => self.forge,
        }
    }
}

fn drive_pass(
    repos: &[(String, String)],
    home: &str,
    pass: Pass,
    on: Switches,
    mut run: impl FnMut(&str, &Step) -> Result<(), String>,
) -> Vec<String> {
    let mut failed = Vec::new();
    for (name, land) in repos {
        if !on.admits(land, name == home) {
            continue;
        }
        for step in plan(land, pass) {
            if let Err(e) = run(name, &step) {
                eprintln!("batcher rounds: {name}: {e}");
                if !failed.contains(name) {
                    failed.push(name.clone());
                }
            }
        }
    }
    failed
}

fn settle_batch(env_: &Env, name: &str) -> Result<(), String> {
    // batch-job: the verdict waits on CI and a red batch's replay; it ends when the batch settles
    // FORK-EDGE: machine leg queue verdict
    let st = gitport::status(std::process::Command::new(&env_.queue_bin).args(["verdict", name]))
        .map_err(|e| format!("queue verdict: {e}"))?;
    if st.success() {
        Ok(())
    } else {
        Err(format!(
            "queue verdict exited {}",
            st.code().map_or("by signal".to_string(), |c| c.to_string())
        ))
    }
}

fn paced_cut(env_: &Env, name: &str, one: &Opts) -> Result<(), pace::CutError> {
    let repo = find_repo(env_, name)?;
    let sm = pace::Seams {
        repo: name,
        now: now(),
        redrive_after: env_.orphan_redrive_after,
        pause_lift_after: env_.pause_lift_after,
    };
    let (fit, redrive, incident) = (
        |id: &str| io::round_certifiable(env_, &repo, id),
        |id: &str| io::redrive_round(&repo, id),
        |id: &str, why: &str| io::file_orphan_round_incident(env_, &repo, id, why),
    );
    let opened = |id: &str| io::round_is_opened(env_, &repo, id);
    let head_of = |id: &str| {
        io::open_rounds(env_, &repo)
            .ok()
            .and_then(|rs| rs.into_iter().find(|r| r.id == id))
            .map(|r| r.head)
    };
    let rounds = spira_pub::round::mirror("batcher-rounds", spira_config::process::cfg);
    let stalled =
        |id: &str| watchdog::stalled_in(&rounds, id, &head_of(id)?, now(), env_.round_slack);
    let abandon = |id: &str, why: &str| {
        io::round_abandon(
            env_,
            &repo,
            id,
            &format!("its pass stalled: {why}"),
            "stalled",
        )
    };
    let orphans = pace::Orphans {
        stalled: &stalled,
        abandon: &abandon,
        fit: &fit,
        redrive: &redrive,
        incident: &incident,
        opened: &opened,
    };
    pace::paced(
        &pace::Files::new(&env_.run, name),
        &sm,
        || io::open_round_id(env_, &repo),
        |id| io::certify_driven(env_, name, id),
        || io::read_local_verdict(env_, name),
        &orphans,
        || cut(one),
    )
}

/// One scheduler pass over the repo map. `Pass::Local` is the harness's VM rounds, run one repo
/// at a time; `Pass::Forge` settles and opens queue.forge batches. They run as separate units so
/// a long VM round never delays a forge batch. `SPIRA_BATCHER_ENABLE=0` holds only the home
/// repository's local rounds; `SPIRA_BATCHER_FORGE_ENABLE=0` holds only the forge batches.
fn rounds(o: &Opts, pass: Pass) -> Result<(), String> {
    let on = Switches {
        local: cfg("SPIRA_BATCHER_ENABLE")?.trim() != "0",
        forge: cfg("SPIRA_BATCHER_FORGE_ENABLE")?.trim() != "0",
    };
    if !on.local {
        println!("batcher rounds: SPIRA_BATCHER_ENABLE=0 — the operator cuts the home repository's local rounds");
    }
    if !on.forge {
        println!("batcher rounds: SPIRA_BATCHER_FORGE_ENABLE=0 — the operator cuts forge batches");
    }
    if pass == Pass::Forge && !on.forge {
        return Ok(());
    }
    let home = o.home.clone().ok_or("SPIRA_HOME unset (pass --home)")?;
    let run = o.run.clone().ok_or("SPIRA_RUN unset (pass --run)")?;
    let env_ = env_for(o, home, run)?;
    let reg = io::registry(&env_);
    let paced = cfg("SPIRA_ROUNDS_PACING")?.trim() == "1";
    let repos: Vec<(String, String)> = reg
        .all()
        .into_iter()
        .map(|n| {
            let l = reg.land(&n);
            (n, l)
        })
        .collect();
    let failed = drive_pass(&repos, reg.home_repo(), pass, on, |name, step| match step {
        Step::Verdict => {
            let armed = find_repo(&env_, name).and_then(|r| io::forge_arm_queue(&r));
            settle_batch(&env_, name).and(armed)
        }
        Step::Cut => {
            let one = Opts {
                cmd: "cut".into(),
                repo: name.to_string(),
                run: o.run.clone(),
                db: o.db.clone(),
                home: o.home.clone(),
                round_vm: o.round_vm.clone(),
                suites: None,
                members: None,
                reds: None,
                after_pass: None,
                record: None,
                wt: None,
                base: None,
                batch: None,
                by: None,
                reason: None,
                all: false,
                out: None,
                json: false,
                bead: None,
            };
            if paced && reg.land(name) == "queue.local" {
                paced_cut(&env_, name, &one).map_err(|e| e.msg)
            } else {
                cut(&one).map_err(|e| e.msg)
            }
        }
    });
    if failed.is_empty() {
        Ok(())
    } else {
        Err(format!("failed for: {}", failed.join(", ")))
    }
}

fn sift_one(o: &Opts) -> Result<(), String> {
    let home = o.home.clone().ok_or("SPIRA_HOME unset (pass --home)")?;
    let run = o.run.clone().ok_or("SPIRA_RUN unset (pass --run)")?;
    if o.repo.is_empty() {
        return Err("repo name required".into());
    }
    let env_ = env_for(o, home, run)?;
    let repo = find_repo(&env_, &o.repo)?;
    io::lc_forget(&env_);
    let open = io::read_open_batch(&env_, &repo.name)?;
    let out = screen::sift_repo(&env_, &repo, open.as_ref(), None)?;
    println!(
        "batcher {}: sift: {} sifted, {} sent back, {} superseded, {} held",
        repo.name,
        out.sifted.len(),
        out.sent_back.len(),
        out.superseded.len(),
        out.capped.len() + out.held.len()
    );
    Ok(())
}

fn sifts(o: &Opts) -> Result<(), String> {
    let home = o.home.clone().ok_or("SPIRA_HOME unset (pass --home)")?;
    let run = o.run.clone().ok_or("SPIRA_RUN unset (pass --run)")?;
    let env_ = env_for(o, home, run)?;
    let reg = io::registry(&env_);
    let mut failed = Vec::new();
    for name in reg.all() {
        if !matches!(reg.land(&name).as_str(), "queue" | "queue.local") {
            continue;
        }
        let one = Opts {
            cmd: "sift".into(),
            repo: name.clone(),
            run: o.run.clone(),
            db: o.db.clone(),
            home: o.home.clone(),
            round_vm: o.round_vm.clone(),
            suites: None,
            members: None,
            reds: None,
            after_pass: None,
            record: None,
            wt: None,
            base: None,
            batch: None,
            by: None,
            reason: None,
            all: false,
            out: None,
            json: false,
            bead: None,
        };
        if let Err(e) = sift_one(&one) {
            eprintln!("batcher sifts: {name}: {e}");
            failed.push(name);
        }
    }
    if failed.is_empty() {
        Ok(())
    } else {
        Err(format!("sift failed for: {}", failed.join(", ")))
    }
}

/// `batcher attribute <repo> --members id:tip,... --wt DIR --base SHA [--batch ID]`: the
/// attribution of a round whose corpus was red, as the scheduler's batcher tasks run it — one
/// unit leg, not a blocking pass. The round tree `--wt` holds `--members` merged on `--base`;
/// `drive::attribute_round` attributes each red on the round VM, ejects its owners (from round
/// `--batch` when one is open, else from the forge pool) or hands them to their menders, and
/// re-runs only the owners' suites on the survivors. The outcome is the last stdout line
/// (`attribute::Attribution::line`); exit 0 whenever an outcome was printed.
fn attribute(o: &Opts) -> Result<(), String> {
    let failed = attribute_run(o);
    if let Err(why) = &failed {
        let ended = match (o.batch.as_deref(), o.run.as_deref()) {
            (Some(batch), Some(run)) => spira_config::round_ended::is_ended(run, batch),
            _ => false,
        };
        let outcome = failed_attribution(ended, why.clone());
        println!("{}", outcome.line());
        if ended {
            return failed;
        }
        if let (Some(batch), Some(home), Some(run)) =
            (o.batch.as_deref(), o.home.clone(), o.run.clone())
        {
            if let Ok(env_) = env_for(o, home, run) {
                if let Ok(repo) = find_repo(&env_, &o.repo) {
                    io::round_attribution_failed(&env_, &repo, batch, why);
                }
            }
        }
    }
    failed
}

fn seeds_verb(o: &Opts) -> Result<(), String> {
    let home = o.home.clone().ok_or("SPIRA_HOME unset (pass --home)")?;
    let run = o.run.clone().ok_or("SPIRA_RUN unset (pass --run)")?;
    let wt = o.wt.clone().ok_or("--wt names the round tree")?;
    let base = o.base.clone().ok_or("--base names the round's base")?;
    let batch = o.batch.clone().ok_or("--batch names the round")?;
    let head = io::head_of(&wt).unwrap_or_else(|_| "?".into());
    let file = batcher_cut::seeds::verdict_file(&run, &batch);
    let write = |said: String| {
        let tmp = file.with_extension("seeds.tmp");
        std::fs::write(&tmp, said).map_err(|e| format!("{}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, &file).map_err(|e| format!("{}: {e}", file.display()))
    };
    let played = (|| {
        let env_ = env_for(o, home, run.clone())?;
        let repo = find_repo(&env_, &o.repo)?;
        Ok::<_, String>(batcher_cut::seeds::before_landing(
            &env_, &repo, &wt, &base, &batch,
        ))
    })();
    let said = match played {
        Err(e) => return write(format!("failed {head}\n{e}\n")).and(Err(e)),
        Ok(r) => r,
    };
    let said = match said {
        Ok(()) => format!("ok {head}\n"),
        Err(red) => format!("red {head}\n{red}\n"),
    };
    write(said)
}

fn attribute_run(o: &Opts) -> Result<(), String> {
    use batcher_cut::attribute::parse_members;
    let home = o.home.clone().ok_or("SPIRA_HOME unset (pass --home)")?;
    let run = o.run.clone().ok_or("SPIRA_RUN unset (pass --run)")?;
    if o.repo.is_empty() {
        return Err("repo name required".into());
    }
    let wt = o.wt.clone().ok_or("--wt names the round tree")?;
    let start_sha = o.base.clone().ok_or("--base names the round's base")?;
    let given = parse_members(o.members.as_deref().unwrap_or(""))?;
    if given.is_empty() {
        return Err("--members names no member".into());
    }
    let env_ = env_for(o, home, run)?;
    let repo = find_repo(&env_, &o.repo)?;
    println!("{}", attribute_in(o, env_, repo, wt, start_sha, given)?);
    Ok(())
}

fn attribute_in(
    o: &Opts,
    env_: Env,
    repo: Repo,
    wt: PathBuf,
    start_sha: String,
    given: Vec<(String, String)>,
) -> Result<String, String> {
    // The pool's own rows carry each member's stack and blockers (the attribution shape); a
    // member the pool no longer holds is attributed as an unstacked one at the given tip.
    let pool = io::certified_pool(&env_, &repo).unwrap_or_default();
    let members: Vec<Member> = given
        .iter()
        .map(|(id, tip)| {
            let known = pool.iter().find(|m| &m.id == id).cloned();
            Member {
                tip: tip.clone(),
                ..known.unwrap_or_else(|| judge::bare_member(id, tip))
            }
        })
        .collect();
    let round = now().to_string();
    let round_branch = format!("spira/batcher-attr/{}-{round}", repo.name);
    let listed = io::set_branch(&repo, &round_branch, &io::head_of(&wt)?).map(|()| Vec::new());
    let (seeded, after_pass) = match (o.batch.as_deref(), io::head_of(&wt)) {
        (Some(batch), Ok(head)) => {
            batcher_cut::seeds::standing(&env_.run, batch, &head, o.after_pass.as_deref())
        }
        _ => (None, o.after_pass.clone()),
    };
    let mut edge = LiveEdge {
        seeded,
        after_pass,
        o,
        env_: &env_,
        repo: &repo,
        wt: &wt,
        start_sha,
        round_branch,
        round,
        given,
    };
    judge::attribute(o, &mut edge, members, listed)
}

struct LiveEdge<'a> {
    o: &'a Opts,
    env_: &'a Env,
    repo: &'a Repo,
    wt: &'a Path,
    start_sha: String,
    round_branch: String,
    round: String,
    given: Vec<(String, String)>,
    seeded: Option<batcher_cut::seeds::SeedRed>,
    after_pass: Option<PathBuf>,
}

impl<'a> judge::Edge for LiveEdge<'a> {
    type Runner = vm::VmRunner<'a>;
    type Ops = LiveOps<'a>;

    fn seed_red(&self) -> Option<batcher_cut::seeds::SeedRed> {
        self.seeded.clone()
    }

    fn culprit(
        &self,
        red: &batcher_cut::seeds::SeedRed,
        members: &[Member],
    ) -> Result<Option<String>, String> {
        let tips: Vec<(String, String)> = members
            .iter()
            .map(|m| (m.id.clone(), m.tip.clone()))
            .collect();
        batcher_cut::seeds::culprit(self.env_, self.repo, self.wt, &self.start_sha, red, &tips)
    }

    fn current(&self, batch: &str) -> Result<Vec<String>, String> {
        io::open_rounds(self.env_, self.repo)?
            .into_iter()
            .find(|r| r.id == batch)
            .map(|r| r.members)
            .ok_or_else(|| format!("{batch} is not an open round"))
    }

    fn changed(&self, members: &[Member]) -> BTreeMap<String, Vec<String>> {
        members
            .iter()
            .map(|m| {
                (
                    m.id.clone(),
                    io::changed_paths(self.repo, &self.start_sha, &m.tip),
                )
            })
            .collect()
    }

    fn current_deny(&self) -> Result<vm::DenySnapshot, String> {
        resolve_deny(self.env_, now()).map_err(|e| e.msg)
    }

    fn open(
        &mut self,
        _suites: &[String],
        changed: BTreeMap<String, Vec<String>>,
        deny: &vm::DenySnapshot,
        own_commits: vm::RoundCommits,
    ) -> Result<(Self::Runner, Self::Ops), String> {
        let (o, env_, repo) = (self.o, self.env_, self.repo);
        if let Some(pass) = self
            .after_pass
            .as_deref()
            .filter(|p| !p.join(vm::ROUND_COMMITS_FILE).is_file())
        {
            eprintln!("batcher {}: {} holds no {}; the round's own commits are unknown to this attribution", repo.name, pass.display(), vm::ROUND_COMMITS_FILE);
        }
        let runner = vm::VmRunner::new(
            env_,
            repo,
            self.wt,
            &self.start_sha,
            &self.round,
            changed.clone(),
        )?
        .with_round_commits(own_commits.clone())
        .in_batch(o.batch.as_deref())
        .attribution()
        .after_pass(self.after_pass.clone())
        .with_deny_list(deny)?;
        if let Some(b) = o.batch.as_deref() {
            if self.seeded.is_some() || self.after_pass.is_some() {
                io::round_corpus_ended_red(env_, repo, b);
            }
            if let Some(pass) = self.after_pass.as_deref().filter(|p| p.is_dir()) {
                io::keep_attributed_pass(&env_.run, b, pass, Some(&io::rounds_prune(env_, b)));
            }
        }
        let ops = LiveOps {
            env: env_,
            repo,
            wt: self.wt,
            start_sha: self.start_sha.clone(),
            round_branch: self.round_branch.clone(),
            evidence: runner.results.display().to_string(),
            pass: self.after_pass.clone(),
            round: self.round.clone(),
            changed,
            own_commits,
            tips: self.given.iter().cloned().collect(),
            first_red: None,
            batch: o.batch.as_deref(),
            pending: Default::default(),
            mended: false,
            send_back: None,
            mend_pass: Default::default(),
            lifted: io::LiftedRows::default(),
            returns_read: Default::default(),
            red_kept: None,
        };
        let mut ops = ops;
        ops.red_output();
        Ok((runner, ops))
    }

    fn settle(
        &mut self,
        runner: &mut Self::Runner,
        _: &mut Self::Ops,
        end: Result<drive::RoundEnd, String>,
    ) -> Result<drive::RoundEnd, String> {
        let (o, env_) = (self.o, self.env_);
        runner.close();
        let end = match (&end, o.batch.as_deref()) {
            (Ok(drive::RoundEnd::Land { .. }), Some(b)) => {
                match io::keep_attribution_deny_list(&env_.run, b, &runner.results) {
                    Ok(()) => end,
                    Err(e) => Ok(drive::RoundEnd::Blocked(format!(
                        "the attribution's deny list could not be kept for the round: {e}"
                    ))),
                }
            }
            _ => end,
        };
        if let (Some(b), false) = (
            o.batch.as_deref(),
            matches!(end, Ok(drive::RoundEnd::Land { .. })),
        ) {
            io::keep_attribution_results(
                &env_.run,
                b,
                &runner.results,
                self.after_pass.is_some(),
                Some(&io::rounds_prune(env_, b)),
            );
        }
        end
    }

    fn mended(&self, ops: &Self::Ops) -> bool {
        ops.mended
    }

    fn head(&self) -> String {
        io::head_of(self.wt).unwrap_or_default()
    }
}

fn changed_paths(repo: &Repo, tip: &str) -> Result<Vec<String>, String> {
    let git = |args: &[&str]| {
        let o = gitport::output(
            spira_config::bounded::bounded("git")
                .arg("-C")
                .arg(&repo.path)
                .args(args),
        )
        .map_err(|e| format!("git: {e}"))?;
        if o.status.success() {
            Ok(String::from_utf8_lossy(&o.stdout).into_owned())
        } else {
            Err(format!(
                "git {}: {}",
                args.join(" "),
                String::from_utf8_lossy(&o.stderr).trim()
            ))
        }
    };
    let mb = git(&["merge-base", &repo.base, tip])?;
    let diff = git(&["diff", "--name-only", mb.trim(), tip])?;
    Ok(diff.lines().map(str::to_string).collect())
}

/// A member's tip is the resolution commit when the cut resolved its conflict: the conflict was
/// the certified tip's, its first parent.
fn certified_tip(repo: &Repo, id: &str, tip: &str) -> String {
    let mut tip = tip.to_string();
    loop {
        let git = |args: &[&str]| {
            let o = gitport::output(
                spira_config::bounded::bounded("git")
                    .arg("-C")
                    .arg(&repo.path)
                    .args(args),
            )
            .ok()
            .filter(|o| o.status.success())?;
            Some(String::from_utf8_lossy(&o.stdout).trim().to_string())
        };
        let resolved = git(&["log", "-1", "--format=%s", &tip])
            .is_some_and(|s| resolution::onto_label_of(&s, id).is_some());
        match git(&["rev-parse", &format!("{tip}^1")]).filter(|_| resolved) {
            Some(parent) => tip = parent,
            None => return tip,
        }
    }
}

/// Each (member, path) where a workspace-build red names a path the member's diff changed and the
/// member's certified tip conflicts with `base` on it once merge attributes are ignored.
fn settled_conflicts(
    repo: &Repo,
    base: &str,
    reds: &[batcher::pathattr::Red],
    members: &[batcher::pathattr::MemberPaths],
    tips: &[(String, String)],
) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for red in reds
        .iter()
        .filter(|r| r.suite == batcher::drive::WORKSPACE_BUILD)
    {
        for m in members {
            let named = batcher::pathattr::named_among(&red.evidence, &m.paths);
            let Some((_, tip)) = tips.iter().find(|(id, _)| *id == m.id) else {
                continue;
            };
            if named.is_empty() {
                continue;
            }
            let tip = certified_tip(repo, &m.id, tip);
            let Some(conflicts) = io::conflict_files_ignoring_attributes(&repo.path, base, &tip)
            else {
                continue;
            };
            for p in named.into_iter().filter(|p| conflicts.contains(p)) {
                let at = (m.id.clone(), p.clone());
                if !out.contains(&at) {
                    out.push(at);
                }
            }
        }
    }
    out
}

fn path_attribute(o: &Opts) -> Result<ExitCode, String> {
    use batcher::pathattr::{parse_reds, MemberPaths, Verdict};
    let home = o.home.clone().ok_or("SPIRA_HOME unset (pass --home)")?;
    let run = o.run.clone().ok_or("SPIRA_RUN unset (pass --run)")?;
    let reds_file = o.reds.as_ref().ok_or("--reds FILE required")?;
    let mut reds = parse_reds(
        &std::fs::read_to_string(reds_file).map_err(|e| format!("{}: {e}", reds_file.display()))?,
    )?;
    let env_ = env_for(o, home, run)?;
    let repo = find_repo(&env_, &o.repo)?;
    for r in &mut reds {
        if r.own.is_empty() {
            r.own = vec![format!("spira/{}", r.suite)];
        }
    }
    let mut members = Vec::new();
    let mut tips = Vec::new();
    for spec in o
        .members
        .as_deref()
        .unwrap_or("")
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let (id, tip) = spec
            .split_once(':')
            .ok_or_else(|| format!("--members: {spec:?} is not id:tip"))?;
        tips.push((id.to_string(), tip.to_string()));
        members.push(MemberPaths {
            id: id.to_string(),
            paths: changed_paths(&repo, tip)?,
            resolution: None,
        });
    }
    let base = o.base.clone().unwrap_or_else(|| repo.base.clone());
    let reads = batcher_cut::tree_reads::reads(
        &repo,
        &base,
        &tips
            .iter()
            .zip(&members)
            .map(|((_, tip), m)| (tip.clone(), m.paths.clone()))
            .collect::<Vec<_>>(),
    );
    let verdict = batcher::pathattr::attribute_reading(&reds, &members, &reads);
    let settled = settled_conflicts(&repo, &base, &reds, &members, &tips);
    let (code, line) = match &verdict {
        Verdict::Eject(owners) => {
            println!("verdict=auto-eject");
            for (id, why) in owners {
                println!("eject={id}\t{why}");
            }
            (
                0,
                format!(
                    "auto-eject {}",
                    owners
                        .iter()
                        .map(|(i, _)| i.as_str())
                        .collect::<Vec<_>>()
                        .join(",")
                ),
            )
        }
        Verdict::Ambiguous(rows) => {
            println!("verdict=ambiguous");
            for r in rows {
                let c: Vec<String> = r
                    .candidates
                    .iter()
                    .map(|(id, p)| format!("{id} [{}]", p.join(", ")))
                    .collect();
                println!(
                    "red={}\tcandidates={}",
                    r.suite,
                    if c.is_empty() {
                        "none".into()
                    } else {
                        c.join(" | ")
                    }
                );
            }
            (
                3,
                format!(
                    "ambiguous {}",
                    rows.iter()
                        .map(|r| r.suite.as_str())
                        .collect::<Vec<_>>()
                        .join(",")
                ),
            )
        }
    };
    for (id, path) in &settled {
        println!("conflict={id}\t{path}: {id}'s tip conflicts with the round's base here once merge attributes are ignored; a merge attribute or resolution settled it");
    }
    if let Some(rec) = &o.record {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(rec)
            .map_err(|e| format!("{}: {e}", rec.display()))?;
        writeln!(f, "{}\t{}\t{line}", now(), repo.name)
            .map_err(|e| format!("{}: {e}", rec.display()))?;
    }
    Ok(ExitCode::from(code))
}

fn main() -> std::process::ExitCode {
    if let Err(e) = spira_config::release_env::ensure_release_path() {
        eprintln!("batcher-cut: {e}");
        std::process::exit(2);
    }
    let first = std::env::args().nth(1);
    let _run = spira_store::askers::begin("batcher-cut", false);
    spira_otel::exit::finish(telemetry::run(&telemetry::sink(), first.as_deref(), || {
        dispatch().code()
    }))
}

fn person_flags(o: &Opts) -> Result<(String, String, String), String> {
    let run = o.run.clone().ok_or("SPIRA_RUN unset (pass --run)")?;
    if o.repo.is_empty() {
        return Err("--repo is required".into());
    }
    let by = o.by.clone().ok_or("--by is required")?;
    if !spira_otel::rounds::ACTORS.contains(&by.as_str()) || !spira_otel::rounds::is_hand(&by) {
        return Err(format!("--by {by:?} must be concierge or operator"));
    }
    let reason = o
        .reason
        .clone()
        .filter(|r| !r.trim().is_empty())
        .ok_or("--reason is required")?;
    Ok((run.to_string_lossy().into_owned(), by, reason))
}

fn pause_set(o: &Opts, out: &mut dyn std::io::Write) -> Result<(), String> {
    let (run, by, reason) = person_flags(o)?;
    let text = format!("hold:{}", pace::one_line(&reason));
    pace::Files::new(Path::new(&run), &o.repo).set_pause(&text, &by, &reason, now())?;
    writeln!(out, "batcher: {}: paused by {by} — {text}", o.repo).map_err(|e| e.to_string())
}

fn pause_lift(o: &Opts, out: &mut dyn std::io::Write) -> Result<(), String> {
    let (run, by, reason) = person_flags(o)?;
    let line = match pace::Files::new(Path::new(&run), &o.repo).lift_pause(&by, &reason, now())? {
        Some(held) => format!("batcher: {}: pause lifted by {by} after {held}s", o.repo),
        None => format!("batcher: {}: there was no pause", o.repo),
    };
    writeln!(out, "{line}").map_err(|e| e.to_string())
}

fn recut(o: &Opts, out: &mut dyn std::io::Write) -> Result<(), String> {
    let (run, by, reason) = person_flags(o)?;
    let batch = o.batch.as_deref().ok_or("--batch is required")?;
    let home = o.home.clone().ok_or("SPIRA_HOME unset (pass --home)")?;
    let env_ = env_for(o, home, PathBuf::from(&run))?;
    let repo = find_repo(&env_, &o.repo)?;
    let rows = io::lcq(&env_, &["list", "--batches", "--batch", batch])?;
    let members = ended_members(&rows, &repo.name, batch)?;
    let (pool, left) = io::certified_pool_left_out(&env_, &repo)?;
    let have: Vec<(String, String)> = pool.iter().map(|m| (m.id.clone(), m.tip.clone())).collect();
    let mut why = batcher_pure::cut::absent(&members, &have, &left);
    if why.is_empty() {
        let named = pool
            .into_iter()
            .filter(|m| members.iter().any(|(id, _)| id == &m.id))
            .collect();
        why = batcher_pure::cut::unselectable(named, &io::sifted_tips(&env_)?);
    }
    if !why.is_empty() {
        return Err(format!(
            "recut of {batch} refused, nothing changed: {}",
            why.join("; ")
        ));
    }
    pace::Files::new(Path::new(&run), &o.repo).allow_recut(batch, &members, &by, &reason, now())?;
    let ids: Vec<&str> = members.iter().map(|(id, _)| id.as_str()).collect();
    writeln!(
        out,
        "batcher: {}: {by} orders one cut of {batch}'s members and no others: {}; the next pass takes it",
        o.repo,
        ids.join(", ")
    )
    .map_err(|e| e.to_string())
}

/// The members and tips of round `batch` of `repo`, from `list --batches`; refused unless the
/// round ended without landing.
fn ended_members(rows: &str, repo: &str, batch: &str) -> Result<Vec<(String, String)>, String> {
    let rows: serde_json::Value =
        serde_json::from_str(rows).map_err(|e| format!("list --batches: {e}"))?;
    let row = rows
        .as_array()
        .into_iter()
        .flatten()
        .find(|r| r["batch_id"] == batch && r["repo"] == repo)
        .ok_or_else(|| format!("{repo} has no round {batch}"))?;
    match row["state"].as_str().unwrap_or_default() {
        "ABANDONED" | "DISCARDED" | "SETTLED" => {}
        "LANDED" => {
            return Err(format!(
                "round {batch} landed: there is nothing to cut again"
            ))
        }
        "GREEN" => {
            return Err(format!(
                "round {batch} is still open and green: `queue round land {batch}` lands it"
            ))
        }
        state => return Err(format!("round {batch} is still open ({state})")),
    }
    let members: Vec<(String, String)> = row["members"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| {
            Some((
                m["bead_id"].as_str()?.to_string(),
                m["tip"].as_str()?.to_string(),
            ))
        })
        .collect();
    if members.is_empty() {
        return Err(format!("round {batch} holds no member"));
    }
    Ok(members)
}

fn pause_show(o: &Opts, out: &mut dyn std::io::Write) -> Result<(), String> {
    let run = o.run.clone().ok_or("SPIRA_RUN unset (pass --run)")?;
    let repos: Vec<String> = if o.all {
        let mut names: Vec<String> = std::fs::read_dir(run.join("rounds-pace"))
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    } else if o.repo.is_empty() {
        return Err("--repo or --all is required".into());
    } else {
        vec![o.repo.clone()]
    };
    let mut shown = false;
    for r in &repos {
        let files = pace::Files::new(&run, r);
        if let Some(text) = files.pause_text() {
            shown = true;
            let kind = if text.starts_with("hold:") {
                "hold"
            } else {
                "red"
            };
            let since = files
                .pause_set_at()
                .map_or("unknown".to_string(), |t| t.to_string());
            writeln!(
                out,
                "{r}: paused kind={kind} since={since} text={}",
                text.trim()
            )
            .map_err(|e| e.to_string())?;
        } else if !o.all {
            writeln!(out, "{r}: no pause").map_err(|e| e.to_string())?;
        }
    }
    if o.all && !shown {
        writeln!(out, "no repo is paused").map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn save_round(o: &Opts) -> Result<(), String> {
    let home = o.home.clone().ok_or("SPIRA_HOME unset (pass --home)")?;
    let run = o.run.clone().ok_or("SPIRA_RUN unset (pass --run)")?;
    let batch = o.batch.as_deref().ok_or("--batch is required")?;
    let out = o.out.as_deref().ok_or("--out is required")?;
    if o.repo.is_empty() {
        return Err("--repo is required".into());
    }
    let env_ = env_for(o, home.clone(), run.clone())?;
    let repo = find_repo(&env_, &o.repo)?;
    let batches = io::lcq_held(&env_, &["list", "--batches", "--batch", batch])?;
    let results = io::round_results_dir(&run, batch);
    let deny = std::fs::read_to_string(home.join("spira/inventory-deny"))
        .map(|t| spira_lint::rules::inventory::deny_fragments(&t))
        .unwrap_or_default();
    let built = batcher_cut::replay::build(
        &batches,
        batch,
        &results,
        &batcher_cut::replay::RepoGit(&repo),
        &batcher_cut::replay::names_here(&run),
        &deny,
    )
    .map_err(|e| batcher_cut::replay::refuse(out, e))?;
    batcher_cut::replay::write(&built, out)?;
    println!(
        "batcher: round {batch} saved to {} ({} files)",
        out.display(),
        built.files.len()
    );
    Ok(())
}

fn pairs_verb(o: &Opts, out: &mut dyn std::io::Write) -> Result<(), String> {
    let home = o.home.clone().ok_or("SPIRA_HOME unset (pass --home)")?;
    let run = o.run.clone().ok_or("SPIRA_RUN unset (pass --run)")?;
    if o.repo.is_empty() {
        return Err("repo name required".into());
    }
    let env_ = env_for(o, home, run)?;
    let repo = find_repo(&env_, &o.repo)?;
    let (all, items, judged) = batcher_cut::pairs::examine(&env_, &repo)?;
    let failed = all.iter().find(|p| p.kind() == "unknown").cloned();
    let shown: Vec<_> = all
        .into_iter()
        .filter(|p| o.bead.as_deref().is_none_or(|b| p.names(b)))
        .collect();
    let w = |e: std::io::Error| e.to_string();
    if o.json {
        let rows: Vec<_> = shown.iter().map(|p| p.json()).collect();
        writeln!(
            out,
            "{}",
            serde_json::json!({"items": items, "pairs": judged, "rows": rows})
        )
        .map_err(w)?;
    } else {
        for p in &shown {
            writeln!(out, "{}", p.line()).map_err(w)?;
        }
        writeln!(out, "examined {items} items (SUBMITTED, CERTIFIED, IN_DELIVERY at their branch tip), {judged} pairs, {} shown", shown.len()).map_err(w)?;
    }
    match failed {
        Some(p) => Err(format!("{} and {}: {}", p.a, p.b, p.line())),
        None => Ok(()),
    }
}

/// `seeds-gate FILE HEAD SECS CMD...`: runs CMD once the seeds' verdict for HEAD is ok; a red
/// ends with the mender code and the verdict's text, none by the deadline with the lost code.
fn seeds_gate(args: &[String]) -> ExitCode {
    use std::os::unix::process::CommandExt;
    let [file, head, secs, cmd @ ..] = args else {
        eprintln!("usage: batcher seeds-gate FILE HEAD SECS CMD...");
        return ExitCode::FAILURE;
    };
    let within = std::time::Duration::from_secs(secs.parse().unwrap_or(0));
    let said = batcher_cut::seeds::await_verdict(std::path::Path::new(file), head, within);
    let code = |c: i32| ExitCode::from(c as u8);
    match said.as_deref() {
        Some(v) if v == format!("red {head}") => {
            let text = std::fs::read_to_string(file).unwrap_or_default();
            eprint!("{}", text.split_once('\n').map_or("", |(_, t)| t));
            code(io::CERTIFY_MENDER_RC)
        }
        Some(v) if v == format!("ok {head}") && !cmd.is_empty() => {
            let e = std::process::Command::new(&cmd[0]).args(&cmd[1..]).exec();
            eprintln!("batcher: {}: {e}", cmd[0]);
            code(io::CERTIFY_LOST_RC)
        }
        _ => {
            eprintln!("no seeded-run verdict for {head} in {file}");
            code(io::CERTIFY_LOST_RC)
        }
    }
}

fn dispatch() -> ExitCode {
    if std::env::args().nth(1).as_deref() == Some("seeds-gate") {
        return seeds_gate(&env::args().skip(2).collect::<Vec<_>>());
    }
    if std::env::args().nth(1).as_deref() == Some("save-round")
        && std::env::args()
            .nth(2)
            .is_some_and(|a| a == "-h" || a == "--help")
    {
        println!("{}", batcher_cut::replay::USAGE);
        return ExitCode::SUCCESS;
    }
    let o = match parse(&env::args().collect::<Vec<_>>())
        .and_then(|o| o.with_ambient(env::var_os("SPIRA_HOME").map(PathBuf::from)))
    {
        Ok(o) => o,
        Err(e) => {
            eprintln!("batcher: {e}");
            return usage();
        }
    };
    if o.cmd == "path-attribute" {
        return match path_attribute(&o) {
            Ok(code) => code,
            Err(e) => {
                eprintln!("batcher: {e}");
                ExitCode::FAILURE
            }
        };
    }
    let r = match o.cmd.as_str() {
        "cut" => cut(&o).map_err(|e| e.msg),
        "rounds" => rounds(&o, Pass::All),
        "rounds-local" => rounds(&o, Pass::Local),
        "rounds-forge" => rounds(&o, Pass::Forge),
        "attribute" => attribute(&o),
        "seeds" => seeds_verb(&o),
        "sift" => sift_one(&o),
        "sifts" => sifts(&o),
        "pairs" => pairs_verb(&o, &mut std::io::stdout()),
        "pause-set" => pause_set(&o, &mut std::io::stdout()),
        "pause-show" => pause_show(&o, &mut std::io::stdout()),
        "pause-lift" => pause_lift(&o, &mut std::io::stdout()),
        "recut" => recut(&o, &mut std::io::stdout()),
        "save-round" => save_round(&o),
        _ => return usage(),
    };
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("batcher: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod recut_tests {
    use super::ended_members;
    use spira_test_id::test_id;

    fn rows(state: &str) -> String {
        serde_json::json!([{
            "batch_id": "B1", "repo": "spira", "state": state,
            "members": [{"bead_id": "sp-a", "tip": "ta"}, {"bead_id": "sp-b", "tip": "tb"}],
        }])
        .to_string()
    }

    #[test_id(tkj4o6j)]
    #[test]
    fn a_recut_names_the_members_of_a_round_that_ended_without_landing() {
        let got = ended_members(&rows("ABANDONED"), "spira", "B1").unwrap();
        assert_eq!(
            got,
            [("sp-a".into(), "ta".into()), ("sp-b".into(), "tb".into())]
        );
    }

    #[test_id(tkj4o6k)]
    #[test]
    fn a_recut_of_a_round_it_cannot_cut_says_why() {
        for (state, why) in [
            ("GREEN", "queue round land B1"),
            ("CI_RUNNING", "still open"),
            ("LANDED", "landed"),
        ] {
            let e = ended_members(&rows(state), "spira", "B1").unwrap_err();
            assert!(e.contains(why), "{state}: {e}");
        }
        let e = ended_members("[]", "spira", "B9").unwrap_err();
        assert!(e.contains("no round B9"), "{e}");
    }
}
