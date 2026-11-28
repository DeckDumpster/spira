//! The submit-time proof that a branch changing the round image recipe still builds the image.
//! The Round AMI workflow is dispatched on a per-candidate branch of the tip and its verdict
//! read back; the workflow skips a recipe that already has an image unless forced. Every I/O is a port.

use std::collections::HashSet;

pub const RECIPE_PATHS: [&str; 13] = [
    "round-vm/ami-setup.sh",
    "round-vm/src/template.rs",
    "round-vm/src/template.sh",
    "round-vm/src/recipe.rs",
    "round-vm/ssm-commands.jq",
    ".github/workflows/round-ami-build.yml",
    "round-vm/wait-image.sh",
    "round-vm/wait-setup.sh",
    "round-vm/setup-attempt.sh",
    "rust-toolchain.toml",
    "flake.nix",
    "flake.lock",
    "spira/testenv/Containerfile",
];

pub const RECIPE_WORKFLOW: &str = ".github/workflows/round-ami-build.yml";

pub const POLL_SECS: u64 = 60;
pub const IDLE_POLLS: u32 = 3;
pub const READ_FAILS: u32 = 3;
const LOG_TAIL: usize = 20;

pub fn touches_recipe(changed: &[String]) -> bool {
    changed.iter().any(|p| RECIPE_PATHS.contains(&p.as_str()))
}

/// `nonce` only keeps a deliberate rebuild off the failed run's branch: a retry finds the
/// tip's earlier runs by commit (`ami-at`), whatever branch they are on.
pub fn candidate_branch(bead: &str, tip: &str, nonce: u64) -> String {
    format!("spira-round-candidate/{bead}-{}-{nonce}", &tip[..tip.len().min(12)])
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Build {
    NotStarted,
    Running(String),
    Success(String),
    /// The run id and each `<job> / <step>` that failed.
    Failure(String, Vec<String>),
}

impl Build {
    /// `forge ami-result`'s answer; `None` for `?` or anything unrecognised.
    pub fn parse(text: &str) -> Option<Build> {
        let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
        let head = lines.next()?;
        let (word, id) = head.split_once(' ').unwrap_or((head, ""));
        match word {
            "none" => Some(Build::NotStarted),
            "running" => Some(Build::Running(id.into())),
            "success" => Some(Build::Success(id.into())),
            "failure" => Some(Build::Failure(id.into(), lines.filter_map(|l| l.strip_prefix("failed-step: ").map(String::from)).collect())),
            _ => None,
        }
    }
}

/// `Build::parse` of the forge's answer; a queue receipt that reached here says so, naming its request.
pub fn read_result(out: &str) -> Result<Build, String> {
    Build::parse(out).ok_or_else(|| match spira_store::lc_call::queued_id(out) {
        Some(id) => format!("`work forge ami-result` answered the queue receipt for request {id}, not its result; `spira-lc work-request show {id}` has its answer"),
        None => format!("`work forge ami-result` answered {:?}, which is not a build state", out.trim()),
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunState {
    Queued,
    Running,
    Success,
    Failure,
    /// A branch of this bead whose finished run was for another tip; it has no id.
    Stale,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Run {
    pub state: RunState,
    pub id: String,
    pub branch: String,
}

impl Run {
    /// `forge ami-at`'s answer, newest first; `None` for `?` or anything unrecognised.
    pub fn parse_all(text: &str) -> Option<Vec<Run>> {
        let mut runs = Vec::new();
        let lines: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
        if lines.is_empty() {
            return None;
        }
        for line in lines {
            let words: Vec<&str> = line.split_whitespace().collect();
            let (state, id, branch) = match words.as_slice() {
                ["none"] => continue,
                ["stale", branch] => (RunState::Stale, "", *branch),
                [word, id, branch] => {
                    let state = match *word {
                        "queued" => RunState::Queued,
                        "running" => RunState::Running,
                        "success" => RunState::Success,
                        "failure" => RunState::Failure,
                        _ => return None,
                    };
                    (state, *id, *branch)
                }
                _ => return None,
            };
            runs.push(Run { state, id: id.into(), branch: branch.into() });
        }
        Some(runs)
    }
}

/// [`Run::parse_all`] of the forge's answer; a queue receipt says so, naming its request.
pub fn read_runs(out: &str) -> Result<Vec<Run>, String> {
    Run::parse_all(out).ok_or_else(|| match spira_store::lc_call::queued_id(out) {
        Some(id) => format!("`work forge ami-at` answered the queue receipt for request {id}, not its result; `spira-lc work-request show {id}` has its answer"),
        None => format!("`work forge ami-at` answered {:?}, which is not a list of runs", out.trim()),
    })
}

pub trait Ports {
    /// True when the tip tree carries [`RECIPE_WORKFLOW`]: only then is there an image to build.
    fn has_recipe(&self) -> bool;
    /// The repository's registered landing ref (`spira_landref`).
    fn landing_ref(&self) -> Option<String>;
    fn changed_paths(&self, base: &str) -> Option<Vec<String>>;
    /// `path` at the merge base of `base` and the tip, and at the tip; `None` for a side that cannot be read.
    fn texts(&self, base: &str, path: &str) -> (Option<String>, Option<String>);
    fn say(&self, line: &str);
    fn push(&self, branch: &str) -> Result<(), String>;
    fn delete(&self, branch: &str);
    /// `force` builds even when an image already carries the tip's recipe hash.
    fn dispatch(&self, branch: &str, force: bool) -> Result<(), String>;
    /// The bead's image runs at the tip, newest first, and its [`RunState::Stale`] branches.
    fn runs_at(&self) -> Result<Vec<Run>, String>;
    /// What the builder says changed, when asking to rebuild a tip whose run failed.
    fn rebuild(&self) -> Option<String>;
    /// `Err` names what could not be read: the route and the forge's own answer.
    fn result(&self, branch: &str) -> Result<Build, String>;
    fn log_tail(&self, run: &str, lines: usize) -> Vec<String>;
    fn now(&self) -> u64;
    fn sleep(&self, secs: u64);
}

#[derive(Debug, PartialEq, Eq)]
pub enum Verdict {
    Skipped,
    Built(String),
}

/// The run the gate waits on.
struct Followed {
    branch: String,
    /// `None` until the forge lists the run this gate dispatched.
    id: Option<String>,
    dispatched_here: bool,
    state: RunState,
    running_since: Option<u64>,
    /// The dispatch's error: it may have started a run all the same, so the forge is asked.
    dispatch_error: Option<String>,
}

impl Followed {
    fn phase(&self) -> &'static str {
        if self.running_since.is_some() { "running" } else { "queued" }
    }

    fn left_in_place(&self) -> String {
        let run = match &self.id {
            Some(id) => format!("run {id}"),
            None => "the run dispatched".to_string(),
        };
        let state = if self.state == RunState::Running { "running" } else { "queued" };
        format!("{run} is still {state} on {}; `work submit` again at this tip waits on it", self.branch)
    }
}

/// [`Ports::runs_at`] with each stale branch deleted, once per gate.
fn runs_sweeping(p: &dyn Ports, swept: &mut HashSet<String>) -> Result<Vec<Run>, String> {
    let (stale, runs): (Vec<Run>, Vec<Run>) = p.runs_at()?.into_iter().partition(|r| r.state == RunState::Stale);
    for s in stale {
        if swept.insert(s.branch.clone()) {
            p.delete(&s.branch);
        }
    }
    Ok(runs)
}

fn failed(p: &dyn Ports, run: &Run) -> String {
    let steps = match p.result(&run.branch) {
        Ok(Build::Failure(id, steps)) if id == run.id => steps,
        _ => vec![],
    };
    let step = steps.first().map(String::as_str).unwrap_or("<unknown step>");
    let mut msg = format!("the round image build {} failed at step {step}", run.id);
    for l in p.log_tail(&run.id, LOG_TAIL) {
        msg.push_str("\n  ");
        msg.push_str(&l);
    }
    msg.push_str("\nfix the image recipe, commit, and run `work submit` again; to build this same tip again, say what changed: `work submit --image-rebuild \"<what changed>\"`");
    msg
}

/// `Ok` when the repository has no image recipe, the diff against its landing ref leaves the
/// recipe alone, or an image run at the tip succeeded; `Err` is the refusal text. A tip's newest
/// run is reused or waited on; only a tip with none, or a failed one with [`Ports::rebuild`],
/// dispatches. An unresolvable landing ref, an unreadable diff, [`READ_FAILS`] forge reads
/// failing in a row, and `wait_secs` spent queued or running all refuse. A candidate branch is
/// deleted only once its run has finished or never started.
pub fn gate(p: &dyn Ports, bead: &str, tip: &str, nonce: u64, wait_secs: u64) -> Result<Verdict, String> {
    if !p.has_recipe() {
        return Ok(Verdict::Skipped);
    }
    let base = p.landing_ref().ok_or("cannot resolve the repository's landing ref (spira_landref); give its registry row a base column")?;
    let changed = p.changed_paths(&base).ok_or("cannot read the branch's diff against the landing ref; check the ref exists and run `work submit` again from your worktree")?;
    let changed = spira_config::recipe::drop_same_image(changed, |path| p.texts(&base, path));
    if !touches_recipe(&changed) {
        return Ok(Verdict::Skipped);
    }
    // With no hash input changed, an image already carries this hash and an unforced run skips.
    let force = !spira_config::recipe::touches(&changed);
    let began = p.now();
    let mut followed: Option<Followed> = None;
    let mut announced: Option<RunState> = None;
    let (mut unread, mut idle) = (0u32, 0u32);
    let mut swept = HashSet::new();
    loop {
        match runs_sweeping(p, &mut swept) {
            Err(e) => {
                unread += 1;
                if unread >= READ_FAILS {
                    let left = followed.as_ref().map(|f| format!("; {}", f.left_in_place())).unwrap_or_else(|| "; run `work submit` again once the forge answers".into());
                    return Err(format!("the forge cannot be read for the round image build: {e} ({unread} reads in a row failed){left}"));
                }
                p.say(&format!("work submit: a forge read for the round image build failed ({e}); reading again"));
            }
            Ok(runs) => {
                unread = 0;
                let mut just_started = false;
                if followed.is_none() {
                    let newest = runs.first();
                    let rebuild = p.rebuild();
                    match (newest, &rebuild) {
                        (Some(r), _) if r.state == RunState::Success => {
                            p.say(&format!("work submit: run {} already built the round image at this tip", r.id));
                            return Ok(Verdict::Built(r.id.clone()));
                        }
                        (Some(r), _) if matches!(r.state, RunState::Queued | RunState::Running) => {
                            followed = Some(Followed { branch: r.branch.clone(), id: Some(r.id.clone()), dispatched_here: false, state: r.state, running_since: None, dispatch_error: None });
                        }
                        (Some(r), None) => return Err(failed(p, r)),
                        (newest, rebuild) => {
                            let branch = candidate_branch(bead, tip, nonce);
                            p.push(&branch).map_err(|e| format!("cannot start the round image build on {branch}: {e}; run `work submit` again"))?;
                            let dispatch_error = p.dispatch(&branch, force).err();
                            let why = match (newest, rebuild) {
                                (Some(r), Some(why)) => format!(" (rebuilding after failed run {}: {why})", r.id),
                                _ => String::new(),
                            };
                            p.say(&match &dispatch_error {
                                None => format!("work submit: {branch}: an image build of up to {} min has started{why}", wait_secs / 60),
                                Some(e) => format!("work submit: {branch}: the dispatch{why} answered an error ({e}); asking the forge whether its run started"),
                            });
                            followed = Some(Followed { branch, id: None, dispatched_here: true, state: RunState::Queued, running_since: None, dispatch_error });
                            just_started = true;
                        }
                    }
                }
                if let Some(f) = followed.as_mut().filter(|_| !just_started) {
                    match runs.iter().find(|r| r.branch == f.branch) {
                        Some(r) if r.state == RunState::Success => {
                            p.delete(&f.branch);
                            return Ok(Verdict::Built(r.id.clone()));
                        }
                        Some(r) if r.state == RunState::Failure => {
                            let msg = failed(p, r);
                            p.delete(&f.branch);
                            return Err(msg);
                        }
                        Some(r) => {
                            idle = 0;
                            f.id = Some(r.id.clone());
                            f.state = r.state;
                            if r.state == RunState::Running {
                                f.running_since.get_or_insert(p.now());
                            }
                            if announced != Some(r.state) {
                                announced = Some(r.state);
                                let state = if r.state == RunState::Running { "running" } else { "queued" };
                                p.say(&format!("work submit: the round image build is {state} as run {}", r.id));
                            }
                        }
                        None => {
                            idle += 1;
                            if idle >= IDLE_POLLS {
                                if f.dispatched_here && f.id.is_none() {
                                    p.delete(&f.branch);
                                    return Err(match &f.dispatch_error {
                                        Some(e) => format!("cannot start the round image build on {}: {e}; run `work submit` again to dispatch afresh", f.branch),
                                        None => format!("the round image build dispatched on {} never started; run `work submit` again to dispatch afresh", f.branch),
                                    });
                                }
                                return Err(format!("the forge no longer lists the round image build on {}; `work submit` again reads the tip's runs afresh", f.branch));
                            }
                        }
                    }
                }
            }
        }
        let now = p.now();
        let (phase, since) = match followed.as_ref() {
            Some(f) => (f.phase(), f.running_since.unwrap_or(began)),
            None => ("queued", began),
        };
        let waited = now.saturating_sub(since);
        if waited >= wait_secs {
            return Err(match &followed {
                Some(f) => format!("the round image build did not finish within {wait_secs}s {phase}: {}", f.left_in_place()),
                None => format!("the round image build did not finish within {wait_secs}s: its runs were never read; run `work submit` again once the forge answers"),
            });
        }
        // The polls themselves go over a socket by `send`, which `wchar` does not count: this
        // line is what shows the still-builder watch that the wait is moving.
        p.say(&format!("work submit: waiting on the round image build, {phase} ({waited}s of {wait_secs}s)"));
        p.sleep(POLL_SECS);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tojo1g1)]
    #[test]
    fn a_queue_receipt_is_named_as_one_with_its_request_and_command() {
        let e = read_result("queued wr-14").unwrap_err();
        assert!(e.contains("queue receipt for request wr-14") && e.contains("spira-lc work-request show wr-14"), "{e}");
        assert!(read_result("garbage").unwrap_err().contains("not a build state"));
    }

    #[test_id(t1473lk)]
    #[test]
    fn read_result_agrees_with_parse_on_every_build_state() {
        for t in ["none", "running 9", "success 9", "failure 9\nfailed-step: build / ami"] {
            assert_eq!(read_result(t).ok(), Build::parse(t), "{t}");
        }
    }
    use std::cell::{Cell, RefCell};

    struct Fake {
        changed: Option<Vec<String>>,
        recipe: bool,
        landref: Option<String>,
        by_base: Vec<(String, Vec<String>)>,
        asked: RefCell<Vec<String>>,
        results: RefCell<Vec<Option<Build>>>,
        reads: Cell<u32>,
        clock: Cell<u64>,
        calls: RefCell<Vec<String>>,
        events: RefCell<Vec<String>>,
        texts: Option<(Option<String>, Option<String>)>,
        last: RefCell<Option<Build>>,
        forge: Option<Forge>,
        why: RefCell<Option<String>>,
    }

    fn fake(changed: &[&str], results: Vec<Option<Build>>) -> Fake {
        Fake {
            changed: Some(changed.iter().map(|s| s.to_string()).collect()),
            recipe: true,
            landref: Some("local/main".into()),
            by_base: vec![],
            asked: RefCell::new(vec![]),
            results: RefCell::new(results),
            reads: Cell::new(0),
            clock: Cell::new(0),
            calls: RefCell::new(vec![]),
            events: RefCell::new(vec![]),
            texts: None,
            last: RefCell::new(None),
            forge: None,
            why: RefCell::new(None),
        }
    }

    impl Fake {
        /// The branch this gate pushed, or one an earlier submit left.
        fn run_branch(&self) -> String {
            self.calls.borrow().iter().find_map(|c| c.strip_prefix("push ").map(String::from)).unwrap_or_else(|| "spira-round-candidate/sp-x-earlier-0".into())
        }
    }

    impl Ports for Fake {
        fn has_recipe(&self) -> bool {
            self.recipe
        }
        fn landing_ref(&self) -> Option<String> {
            self.landref.clone()
        }
        fn changed_paths(&self, base: &str) -> Option<Vec<String>> {
            self.asked.borrow_mut().push(base.to_string());
            self.by_base.iter().find(|(b, _)| b == base).map(|(_, c)| c.clone()).or_else(|| self.changed.clone())
        }
        fn texts(&self, _: &str, _: &str) -> (Option<String>, Option<String>) {
            self.texts.clone().unwrap_or((None, None))
        }
        fn say(&self, line: &str) {
            self.events.borrow_mut().push(format!("say {line}"));
        }
        fn push(&self, b: &str) -> Result<(), String> {
            self.calls.borrow_mut().push(format!("push {b}"));
            if let Some(w) = &self.forge {
                w.pushed.borrow_mut().push((b.into(), w.tip.borrow().clone()));
            }
            Ok(())
        }
        fn delete(&self, b: &str) {
            self.calls.borrow_mut().push(format!("delete {b}"));
        }
        fn dispatch(&self, b: &str, force: bool) -> Result<(), String> {
            self.calls.borrow_mut().push(format!("dispatch {b}{}", if force { " force" } else { "" }));
            self.forge.as_ref().map_or(Ok(()), |w| w.dispatch(b, self.clock.get()))
        }
        fn runs_at(&self) -> Result<Vec<Run>, String> {
            self.reads.set(self.reads.get() + 1);
            if let Some(w) = &self.forge {
                return w.runs_at(self.clock.get());
            }
            let next = {
                let mut r = self.results.borrow_mut();
                if r.len() > 1 { r.remove(0) } else { r[0].clone() }
            };
            let next = next.ok_or_else(|| "route stub: the forge answered `?`".to_string())?;
            self.last.replace(Some(next.clone()));
            let (state, id) = match next {
                Build::NotStarted => return Ok(vec![]),
                Build::Running(id) => (RunState::Running, id),
                Build::Success(id) => (RunState::Success, id),
                Build::Failure(id, _) => (RunState::Failure, id),
            };
            Ok(vec![Run { state, id, branch: self.run_branch() }])
        }
        fn rebuild(&self) -> Option<String> {
            self.why.borrow().clone()
        }
        fn result(&self, branch: &str) -> Result<Build, String> {
            if let Some(w) = &self.forge {
                return w.result(branch, self.clock.get());
            }
            self.last.borrow().clone().ok_or_else(|| "no run".to_string())
        }
        fn log_tail(&self, _: &str, _: usize) -> Vec<String> {
            vec!["ami-setup: ROUND_USER must name the unprivileged user rounds run as".into()]
        }
        fn now(&self) -> u64 {
            self.clock.get()
        }
        fn sleep(&self, s: u64) {
            self.events.borrow_mut().push("sleep".into());
            self.clock.set(self.clock.get() + s);
        }
    }

    #[test_id(tcbn87a)]
    #[test]
    fn a_branch_changing_ami_setup_dispatches_the_image_build_and_a_failure_refuses_naming_the_step() {
        let f = fake(
            &["round-vm/ami-setup.sh", "README.md"],
            vec![Some(Build::NotStarted), Some(Build::Running("7".into())), Some(Build::Failure("7".into(), vec!["build / Build, image and tag".into()]))],
        );
        let e = gate(&f, "sp-x", "0123456789abcdef", 7, 5400).unwrap_err();
        assert!(e.contains("build / Build, image and tag"), "{e}");
        assert!(e.contains("ROUND_USER must name the unprivileged user"), "{e}");
        let calls = f.calls.borrow().join(";");
        assert_eq!(
            calls,
            "push spira-round-candidate/sp-x-0123456789ab-7;dispatch spira-round-candidate/sp-x-0123456789ab-7;delete spira-round-candidate/sp-x-0123456789ab-7"
        );
    }

    fn base_of(row: &str, name: &str) -> Option<String> {
        spira_config::repos::Registry::new(Some(row), &std::collections::BTreeMap::new(), std::path::Path::new("x")).base(name)
    }

    fn paths(p: &[&str]) -> Vec<String> {
        p.iter().map(|s| s.to_string()).collect()
    }

    #[test_id(tg9lmgv)]
    #[test]
    fn a_branch_is_judged_against_its_registered_landing_ref_not_a_stale_local_main() {
        let mut f = fake(&[], vec![None]);
        f.landref = base_of("dumpstar | /x/dumpstar | queue.forge | origin/main | | | plan\n", "dumpstar");
        f.by_base = vec![
            ("origin/main".into(), paths(&["crates/a/src/decks.rs", "crates/a/src/mcp.rs", "crates/a/src/lib.rs"])),
            ("local/main".into(), paths(&["rust-toolchain.toml", "crates/a/src/decks.rs"])),
        ];
        assert_eq!(gate(&f, "sp-x", "abc", 1, 5400), Ok(Verdict::Skipped));
        assert!(f.calls.borrow().is_empty());
        assert_eq!(*f.asked.borrow(), vec!["origin/main".to_string()]);
    }

    #[test_id(tv8pdcc)]
    #[test]
    fn a_repository_without_the_image_workflow_is_never_diffed_or_dispatched() {
        let mut f = fake(&["rust-toolchain.toml"], vec![Some(Build::NotStarted)]);
        f.recipe = false;
        assert_eq!(gate(&f, "sp-x", "abc", 1, 5400), Ok(Verdict::Skipped));
        assert!(f.calls.borrow().is_empty());
        assert!(f.asked.borrow().is_empty());
    }

    #[test_id(t6zhxc4)]
    #[test]
    fn spira_editing_a_recipe_input_against_local_main_still_dispatches() {
        let mut f = fake(&[], vec![Some(Build::NotStarted), Some(Build::Running("7".into())), Some(Build::Failure("7".into(), vec!["build / Build, image and tag".into()]))]);
        f.landref = base_of("spira | /x/harness | queue.local | local/main | | | plan\n", "spira");
        f.by_base = vec![("local/main".into(), paths(&["round-vm/ami-setup.sh"]))];
        assert!(gate(&f, "sp-x", "0123456789abcdef", 7, 5400).is_err());
        assert_eq!(
            f.calls.borrow().join(";"),
            "push spira-round-candidate/sp-x-0123456789ab-7;dispatch spira-round-candidate/sp-x-0123456789ab-7;delete spira-round-candidate/sp-x-0123456789ab-7"
        );
    }

    const CF: &str = "spira/testenv/Containerfile";

    #[test_id(tkgn9ez)]
    #[test]
    fn a_comment_only_containerfile_edit_is_skipped_with_no_forge_call() {
        let mut f = fake(&[CF], vec![None]);
        f.texts = Some((Some("# a\nFROM x\n".into()), Some("# b\nFROM x\n".into())));
        assert_eq!(gate(&f, "sp-x", "abc", 1, 5400), Ok(Verdict::Skipped));
        assert!(f.calls.borrow().is_empty() && f.events.borrow().is_empty());
    }

    #[test_id(tk5u3yi)]
    #[test]
    fn a_run_line_edit_dispatches_and_unreadable_text_counts_as_changed() {
        for texts in [(Some("FROM x\nRUN a\n".to_string()), Some("FROM x\nRUN b\n".to_string())), (Some("FROM x\n".to_string()), None), (None, None)] {
            let mut f = fake(&[CF], vec![Some(Build::NotStarted), Some(Build::Success("3".into()))]);
            f.texts = Some(texts);
            assert_eq!(gate(&f, "sp-x", "abc", 1, 5400), Ok(Verdict::Built("3".into())));
            assert!(f.calls.borrow().iter().any(|c| c.starts_with("dispatch ")));
        }
    }

    #[test_id(tfbfxn3)]
    #[test]
    fn the_start_and_the_run_are_said_once_each_before_the_next_sleep() {
        let f = fake(&[CF], vec![Some(Build::NotStarted), Some(Build::Running("7".into())), Some(Build::Running("7".into())), Some(Build::Success("7".into()))]);
        gate(&f, "sp-x", "abc", 1, 5400).unwrap();
        let ev: Vec<String> = f.events.borrow().iter().filter(|e| !e.starts_with("say work submit: waiting on")).cloned().collect();
        assert_eq!(
            ev,
            vec![
                "say work submit: spira-round-candidate/sp-x-abc-1: an image build of up to 90 min has started".to_string(),
                "sleep".into(),
                "say work submit: the round image build is running as run 7".into(),
                "sleep".into(),
                "sleep".into(),
            ]
        );
    }

    // The forge is asked over a socket with `send`, which `/proc/<pid>/io`'s `wchar` does not
    // count: this line is what tells the still-builder watch the wait is moving.
    #[test_id(tp63zkj)]
    #[test]
    fn every_poll_of_a_running_build_writes_a_line_before_sleeping() {
        let running = Some(Build::Running("7".into()));
        let f = fake(&[CF], vec![running.clone(), running.clone(), running, Some(Build::Success("7".into()))]);
        gate(&f, "sp-x", "abc", 1, 5400).unwrap();
        let ev = f.events.borrow().clone();
        let sleeps: Vec<usize> = (0..ev.len()).filter(|&i| ev[i] == "sleep").collect();
        assert_eq!(sleeps.len(), 3, "{ev:?}");
        assert!(sleeps.iter().all(|&i| ev[i - 1].starts_with("say work submit: waiting on the round image build")), "{ev:?}");
    }

    #[test_id(tmlcj70)]
    #[test]
    fn an_unresolvable_landing_ref_refuses_naming_it_and_asks_the_forge_nothing() {
        let mut f = fake(&["round-vm/ami-setup.sh"], vec![Some(Build::NotStarted)]);
        f.landref = None;
        let e = gate(&f, "sp-x", "abc", 1, 5400).unwrap_err();
        assert!(e.contains("landing ref"), "{e}");
        assert!(f.calls.borrow().is_empty());
    }

    #[test_id(tnuu3cu)]
    #[test]
    fn a_successful_image_build_lets_the_submit_proceed() {
        let f = fake(&["round-vm/ssm-commands.jq"], vec![Some(Build::NotStarted), Some(Build::Success("8".into()))]);
        assert_eq!(gate(&f, "sp-x", "abc", 1, 5400), Ok(Verdict::Built("8".into())));
    }

    #[test_id(tyil6xq)]
    #[test]
    fn a_branch_changing_only_the_setup_waiter_pushes_and_forces_the_image_build() {
        assert_forced("round-vm/wait-setup.sh");
    }

    #[test_id(ty6aww0)]
    #[test]
    fn a_branch_changing_only_the_image_waiter_forces_the_image_build() {
        assert_forced("round-vm/wait-image.sh");
    }

    /// A path outside the recipe hash leaves an image already built, so an unforced run skips.
    fn assert_forced(path: &str) {
        let f = fake(&[path], vec![Some(Build::NotStarted), Some(Build::Success("8".into()))]);
        assert_eq!(gate(&f, "sp-x", "0123456789abcdef", 7, 5400), Ok(Verdict::Built("8".into())));
        let b = "spira-round-candidate/sp-x-0123456789ab-7";
        assert_eq!(f.calls.borrow().join(";"), format!("push {b};dispatch {b} force;delete {b}"));
    }

    #[test_id(tz6bi4n)]
    #[test]
    fn an_unrelated_branch_neither_pushes_nor_dispatches() {
        let f = fake(&["work/src/main.rs", "round-vm/src/cli.rs"], vec![None]);
        assert_eq!(gate(&f, "sp-x", "abc", 1, 5400), Ok(Verdict::Skipped));
        assert!(f.calls.borrow().is_empty());
    }

    #[test_id(taw1f0i)]
    #[test]
    fn an_unreadable_forge_refuses_rather_than_passes() {
        let f = fake(&["round-vm/ami-setup.sh"], vec![None]);
        assert!(gate(&f, "sp-x", "abc", 1, 5400).unwrap_err().contains("forge cannot be read for the round image build: route stub: the forge answered `?`"));
    }

    #[test_id(t21yev7)]
    #[test]
    fn one_failed_forge_read_is_read_again_and_the_submit_ends_in_the_builds_verdict() {
        let running = Some(Build::Running("7".into()));
        let f = fake(
            &["round-vm/ami-setup.sh"],
            vec![Some(Build::NotStarted), running.clone(), None, running, Some(Build::Success("7".into()))],
        );
        assert_eq!(gate(&f, "sp-x", "abc", 1, 5400), Ok(Verdict::Built("7".into())));
        assert_eq!(f.reads.get(), 5);
        let b = "spira-round-candidate/sp-x-abc-1";
        assert_eq!(f.calls.borrow().join(";"), format!("push {b};dispatch {b};delete {b}"));
    }

    #[test_id(tc4rd2v)]
    #[test]
    fn runs_of_failed_reads_short_of_the_limit_do_not_add_up_across_an_answer() {
        let running = Some(Build::Running("7".into()));
        let short_run = vec![None; READ_FAILS as usize - 1];
        let mut results = vec![Some(Build::NotStarted), running.clone()];
        for _ in 0..2 {
            results.extend(short_run.clone());
            results.push(running.clone());
        }
        results.push(Some(Build::Success("7".into())));
        let f = fake(&["round-vm/ami-setup.sh"], results);
        assert_eq!(gate(&f, "sp-x", "abc", 1, 5400), Ok(Verdict::Built("7".into())));
    }

    #[test_id(tpxoftb)]
    #[test]
    fn reads_that_keep_failing_refuse_naming_the_last_error_and_the_count() {
        let f = fake(&["round-vm/ami-setup.sh"], vec![None]);
        let e = gate(&f, "sp-x", "abc", 1, 5400).unwrap_err();
        assert!(e.contains("route stub: the forge answered `?`"), "{e}");
        assert!(e.contains("3 reads in a row failed"), "{e}");
        assert_eq!(f.reads.get(), READ_FAILS);
    }

    #[test_id(t7ie2jp)]
    #[test]
    fn reads_failing_after_the_push_refuse_and_leave_the_branch_of_the_unfinished_run() {
        let f = fake(&["round-vm/ami-setup.sh"], vec![Some(Build::NotStarted), Some(Build::Running("7".into())), None]);
        let e = gate(&f, "sp-x", "abc", 1, 5400).unwrap_err();
        let b = "spira-round-candidate/sp-x-abc-1";
        assert!(e.contains("reads in a row failed"), "{e}");
        assert!(e.contains(&format!("run 7 is still running on {b}; `work submit` again at this tip waits on it")), "{e}");
        assert_eq!(f.calls.borrow().join(";"), format!("push {b};dispatch {b}"));
    }

    #[test_id(ttael6v)]
    #[test]
    fn a_tolerated_failed_read_waits_a_poll_and_stays_inside_the_wait_bound() {
        let f = fake(&["round-vm/ami-setup.sh"], vec![Some(Build::NotStarted), None]);
        let e = gate(&f, "sp-x", "abc", 1, POLL_SECS).unwrap_err();
        assert!(e.contains("did not finish within"), "{e}");
        assert_eq!((f.reads.get(), f.clock.get()), (2, POLL_SECS));
    }

    #[test_id(t2tvgth)]
    #[test]
    fn a_build_that_never_finishes_refuses_at_the_wait_bound() {
        let f = fake(&[".github/workflows/round-ami-build.yml"], vec![Some(Build::Running("9".into()))]);
        assert!(gate(&f, "sp-x", "abc", 1, 180).unwrap_err().contains("did not finish within 180s"));
    }

    #[test_id(tzor43z)]
    #[test]
    fn an_unreadable_diff_refuses() {
        let mut f = fake(&[], vec![None]);
        f.changed = None;
        assert!(gate(&f, "sp-x", "abc", 1, 1).is_err());
    }

    #[test_id(tbhf11p)]
    #[test]
    fn every_path_the_workflow_builds_on_is_a_recipe_path() {
        let workflow = include_str!("../../.github/workflows/round-ami-build.yml");
        let listed: Vec<&str> = workflow.lines().skip_while(|l| l.trim() != "paths:").skip(1).map_while(|l| l.trim().strip_prefix("- ")).collect();
        assert!(!listed.is_empty(), "the matcher found no paths in the workflow");
        for p in listed {
            assert!(touches_recipe(&[p.to_string()]), "{p} triggers the image build but not this gate");
        }
        for p in ["round-vm/src/template.rs", "round-vm/ssm-commands.jq"] {
            assert!(touches_recipe(&[p.to_string()]), "{p}");
        }
    }

    #[test_id(t206lg1)]
    #[test]
    fn a_dispatch_that_never_starts_refuses_and_removes_its_branch() {
        let f = fake(&["flake.lock"], vec![Some(Build::NotStarted)]);
        let e = gate(&f, "sp-x", "abc", 1, 5400).unwrap_err();
        assert!(e.contains("never started; run `work submit` again"), "{e}");
        assert_eq!(f.calls.borrow().last().map(String::as_str), Some("delete spira-round-candidate/sp-x-abc-1"));
    }

    #[test_id(tbrjpvj)]
    #[test]
    fn a_timeout_leaves_the_branch_of_the_unfinished_run_and_names_the_way_back() {
        let f = fake(&["flake.lock"], vec![Some(Build::NotStarted), Some(Build::Running("9".into()))]);
        let e = gate(&f, "sp-x", "abc", 1, 120).unwrap_err();
        assert!(e.contains("run 9 is still running on spira-round-candidate/sp-x-abc-1; `work submit` again at this tip waits on it"), "{e}");
        assert!(!f.calls.borrow().iter().any(|c| c.starts_with("delete ")), "{:?}", f.calls.borrow());
    }

    #[test_id(tj1f3t3)]
    #[test]
    fn forge_answers_parse_and_an_unreadable_one_does_not() {
        assert_eq!(Build::parse("failure 9\nfailed-step: build / x\n"), Some(Build::Failure("9".into(), vec!["build / x".into()])));
        assert_eq!(Build::parse("?\n"), None);
    }

    /// A forge shared by successive submits: runs are kept by (branch, tip) and move from queued
    /// to running to finished as the clock does.
    #[derive(Default)]
    struct Forge {
        runs: RefCell<Vec<ForgeRun>>,
        /// Queued seconds, running seconds and whether the run succeeds, for the next dispatch.
        plan: Cell<(u64, u64, bool)>,
        /// Seconds after its dispatch before a run is listed.
        listed_after: Cell<u64>,
        /// From this clock, this many reads fail.
        outage: Cell<(u64, u32)>,
        pushed: RefCell<Vec<(String, String)>>,
        tip: RefCell<String>,
        stale: Vec<String>,
        /// The dispatch answers an error; `starts` says whether its run starts all the same.
        dispatch_errs: bool,
        starts: bool,
    }

    struct ForgeRun {
        id: u64,
        branch: String,
        tip: String,
        at: u64,
        listed_at: u64,
        queued: u64,
        running: u64,
        succeeds: bool,
    }

    impl Forge {
        fn dispatch(&self, branch: &str, at: u64) -> Result<(), String> {
            let tip = self.pushed.borrow().iter().rev().find(|(p, _)| p == branch).map(|(_, t)| t.clone()).ok_or("not pushed")?;
            let (queued, running, succeeds) = self.plan.get();
            if self.starts {
                let id = 1001 + self.runs.borrow().len() as u64;
                self.runs.borrow_mut().push(ForgeRun { id, branch: branch.into(), tip, at, listed_at: at + self.listed_after.get(), queued, running, succeeds });
            }
            if self.dispatch_errs { Err("request wr-1 had not finished".into()) } else { Ok(()) }
        }
        fn listed(&self, now: u64) -> Vec<Run> {
            let tip = self.tip.borrow();
            let state = |r: &ForgeRun| match now - r.at {
                age if age < r.queued => RunState::Queued,
                age if age < r.queued + r.running => RunState::Running,
                _ if r.succeeds => RunState::Success,
                _ => RunState::Failure,
            };
            self.runs.borrow().iter().rev().filter(|r| r.tip == *tip && r.listed_at <= now).map(|r| Run { state: state(r), id: r.id.to_string(), branch: r.branch.clone() }).collect()
        }
        fn down(&self, now: u64) -> bool {
            let (from, left) = self.outage.get();
            let down = left > 0 && now >= from;
            if down {
                self.outage.set((from, left - 1));
            }
            down
        }
        fn runs_at(&self, now: u64) -> Result<Vec<Run>, String> {
            if self.down(now) {
                return Err("route stub: the forge answered `?`".into());
            }
            let mut runs = self.listed(now);
            runs.extend(self.stale.iter().map(|b| Run { state: RunState::Stale, id: String::new(), branch: b.clone() }));
            Ok(runs)
        }
        fn result(&self, branch: &str, now: u64) -> Result<Build, String> {
            Ok(match self.listed(now).into_iter().find(|r| r.branch == branch) {
                None => Build::NotStarted,
                Some(Run { state: RunState::Success, id, .. }) => Build::Success(id),
                Some(Run { state: RunState::Failure, id, .. }) => Build::Failure(id, vec!["build / Build, image and tag".into()]),
                Some(r) => Build::Running(r.id),
            })
        }
    }

    const TIP: &str = "0123456789abcdef";

    /// A [`Fake`] over a shared forge whose dispatched runs queue, run and finish as planned.
    fn world(queued: u64, running: u64, succeeds: bool) -> Fake {
        let mut f = fake(&["flake.lock"], vec![None]);
        let forge = Forge { tip: RefCell::new(TIP.into()), starts: true, ..Forge::default() };
        forge.plan.set((queued, running, succeeds));
        f.forge = Some(forge);
        f
    }

    impl Fake {
        fn forge(&mut self) -> &mut Forge {
            self.forge.as_mut().expect("a world fake")
        }
        fn submit(&self, nonce: u64, wait: u64) -> Result<Verdict, String> {
            gate(self, "sp-x", TIP, nonce, wait)
        }
        fn took(&self) -> String {
            self.calls.replace(vec![]).join(";")
        }
        fn said(&self) -> String {
            self.events.borrow().join("\n")
        }
    }

    const FIRST: &str = "spira-round-candidate/sp-x-0123456789ab-1";

    #[test_id(t5pdxkc)]
    #[test]
    fn a_second_submit_takes_the_green_run_at_the_same_tip_and_starts_nothing() {
        let w = world(0, 120, true);
        assert_eq!(w.submit(1, 5400), Ok(Verdict::Built("1001".into())));
        w.took();
        assert_eq!(w.submit(2, 5400), Ok(Verdict::Built("1001".into())));
        assert_eq!(w.took(), "");
    }

    #[test_id(ttm29ue)]
    #[test]
    fn a_submit_refused_on_reads_leaves_its_run_and_the_next_one_waits_on_it() {
        let w = world(0, 600, true);
        w.forge.as_ref().unwrap().outage.set((120, READ_FAILS));
        assert!(w.submit(1, 5400).unwrap_err().contains("reads in a row failed"));
        assert_eq!(w.took(), format!("push {FIRST};dispatch {FIRST}"));
        assert_eq!(w.submit(2, 5400), Ok(Verdict::Built("1001".into())));
        assert_eq!(w.took(), format!("delete {FIRST}"));
    }

    #[test_id(t73xfkm)]
    #[test]
    fn time_spent_queued_does_not_use_up_the_running_bound() {
        let w = world(540, 540, true);
        assert_eq!(w.submit(1, 600), Ok(Verdict::Built("1001".into())));
        let said = w.said();
        assert!(said.contains("queued (480s of 600s)") && said.contains("running (480s of 600s)"), "{said}");
    }

    #[test_id(tyd38zs)]
    #[test]
    fn a_run_queued_past_the_bound_is_left_for_the_next_submit() {
        let w = world(10_000, 60, true);
        let e = w.submit(1, 600).unwrap_err();
        assert!(e.contains(&format!("run 1001 is still queued on {FIRST}; `work submit` again at this tip waits on it")), "{e}");
        assert_eq!(w.took(), format!("push {FIRST};dispatch {FIRST}"));
    }

    #[test_id(tpvazkg)]
    #[test]
    fn a_failed_run_at_the_tip_is_refused_until_the_builder_says_what_changed() {
        let w = world(0, 60, false);
        assert!(w.submit(1, 5400).is_err());
        w.took();
        let e = w.submit(2, 5400).unwrap_err();
        assert!(e.contains("1001") && e.contains("--image-rebuild") && e.contains("build / Build, image and tag"), "{e}");
        assert_eq!(w.took(), "");

        w.why.replace(Some("the runner was replaced".into()));
        w.forge.as_ref().unwrap().plan.set((0, 60, true));
        w.forge.as_ref().unwrap().listed_after.set(120);
        assert_eq!(w.submit(3, 5400), Ok(Verdict::Built("1002".into())));
        let b = "spira-round-candidate/sp-x-0123456789ab-3";
        assert_eq!(w.took(), format!("push {b};dispatch {b};delete {b}"));
        let said = w.said();
        assert!(said.contains("has started (rebuilding after failed run 1001: the runner was replaced)"), "{said}");
    }

    #[test_id(t41dw2q)]
    #[test]
    fn a_branch_left_by_a_finished_run_of_another_tip_is_deleted_once() {
        let mut w = world(0, 180, true);
        w.forge().stale = vec!["spira-round-candidate/sp-x-ffffffffffff-0".into()];
        assert!(w.submit(1, 5400).is_ok());
        let took = w.took();
        assert_eq!(took.matches("delete spira-round-candidate/sp-x-ffffffffffff-0").count(), 1, "{took}");
    }

    #[test_id(tg962ql)]
    #[test]
    fn a_dispatch_whose_answer_was_lost_waits_on_the_run_it_started_however_late_it_is_listed() {
        let mut w = world(0, 600, true);
        w.forge().dispatch_errs = true;
        w.forge().listed_after.set(POLL_SECS * u64::from(IDLE_POLLS - 1));
        assert_eq!(w.submit(1, 5400), Ok(Verdict::Built("1001".into())));
        assert_eq!(w.took(), format!("push {FIRST};dispatch {FIRST};delete {FIRST}"));
    }

    #[test_id(txo4rww)]
    #[test]
    fn a_dispatch_that_errs_and_starts_nothing_refuses_naming_it_and_removes_the_branch() {
        let mut w = world(0, 600, true);
        w.forge().dispatch_errs = true;
        w.forge().starts = false;
        let e = w.submit(1, 5400).unwrap_err();
        assert!(e.contains("request wr-1 had not finished") && e.contains("run `work submit` again"), "{e}");
        assert_eq!(w.took(), format!("push {FIRST};dispatch {FIRST};delete {FIRST}"));
        assert_eq!(w.now(), POLL_SECS * u64::from(IDLE_POLLS));
    }

    #[test_id(tre7zft)]
    #[test]
    fn a_dispatch_that_errs_while_the_forge_cannot_be_read_keeps_the_branch() {
        let mut w = world(0, 600, true);
        w.forge().dispatch_errs = true;
        w.forge().outage.set((POLL_SECS, READ_FAILS));
        let e = w.submit(1, 5400).unwrap_err();
        assert!(e.contains("waits on it"), "{e}");
        assert_eq!(w.took(), format!("push {FIRST};dispatch {FIRST}"));
    }

    #[test_id(t75uc3f)]
    #[test]
    fn ami_at_answers_parse_and_an_unreadable_one_does_not() {
        let run = |state, id: &str, b: &str| Run { state, id: id.into(), branch: b.into() };
        assert_eq!(Run::parse_all("queued 3 c\nfailure 2 b\nstale a\n"), Some(vec![run(RunState::Queued, "3", "c"), run(RunState::Failure, "2", "b"), run(RunState::Stale, "", "a")]));
        assert_eq!(Run::parse_all("none\n"), Some(vec![]));
        for bad in ["?", "", "what 3 c"] {
            assert_eq!(Run::parse_all(bad), None, "{bad:?}");
        }
        assert!(read_runs("queued wr-14").unwrap_err().contains("queue receipt for request wr-14"));
    }
}
