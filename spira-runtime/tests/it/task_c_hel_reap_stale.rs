//! T1–T6 for `hel.reap_stale`, from the Acceptance section of
//! `wiki/projects/spira/designs/tasks/hel-reap-stale.md`. Red until the task is ported.

use spira_runtime::tasks::b::kit::{names, testing as t, Input};
use spira_runtime::tasks::c::hel_reap_stale::{
    self as task, Carry, HelReapStale as H, Phase, Repo, Snapshot, Worktree,
};

const SET: &[(&str, &str)] = &[(task::CADENCE_KEY, "3600"), (task::IDLE_HOURS_KEY, "48")];
const HOUR: u64 = 3_600_000;

fn tree(
    id: &str,
    state: Option<&str>,
    merged: bool,
    idle_secs: u64,
    holder: Option<&str>,
) -> Worktree {
    Worktree {
        id: id.into(),
        path: format!("r/worktree/{id}"),
        branch: format!("spira/{id}"),
        holder: holder.map(str::to_string),
        bead_state: state.map(str::to_string),
        merged_into: merged.then(|| "local/main".to_string()),
        idle_secs,
    }
}

fn repo(trees: Vec<Worktree>) -> Snapshot {
    Snapshot {
        halted: false,
        repos: vec![Repo {
            name: "spira".into(),
            root: "r/spira".into(),
            landrefs: vec!["local/main".into()],
            worktrees: trees,
        }],
    }
}

fn json(s: &Snapshot) -> String {
    serde_json::to_string(s).unwrap()
}

#[test_id(ti5dbo8)]
#[test]
fn t1_registered_boots_and_arms_an_hourly_tick() {
    t::t1_registered_and_boots::<H>(SET, HOUR);
}

#[test_id(t2aa1eh)]
#[test]
fn t2_a_2h_old_open_unmerged_worktree_is_the_probe_alone() {
    t::t2_silent::<H>(
        SET,
        &json(&repo(vec![tree(
            "sp-a",
            Some("WORKING"),
            false,
            7_200,
            None,
        )])),
    );
}

#[test_id(tbabkns)]
#[test]
fn t3_a_pass_observes_reaps_and_ends_a_halt_idles_and_a_tick_while_reaping_is_refused() {
    let h = t::handler::<H>(SET);
    let observing = Carry {
        phase: Phase::Observing,
    };
    let (c, acts) = task::decide(
        &h.cfg,
        &observing,
        &Input::Observed(repo(vec![tree("sp-a", Some("LANDED"), false, 60, None)])),
        HOUR,
    )
    .unwrap();
    assert_eq!(
        (c.phase, names(&acts)),
        (Phase::Reaping, vec![task::DESTROY_WORKTREE])
    );
    let refused = task::decide(&h.cfg, &c, &Input::Fire, 2 * HOUR).unwrap_err();
    assert!(refused.contains("reaping"), "{refused}");
    let (_, acts) = task::decide(
        &h.cfg,
        &c,
        &Input::Outcome {
            effect: task::DESTROY_WORKTREE.into(),
            ok: true,
            body: "sp-a".into(),
        },
        HOUR + 1_000,
    )
    .unwrap();
    assert_eq!(
        names(&acts),
        [task::PRUNE],
        "prune only after a removal succeeded"
    );
    let (c, acts) = task::decide(
        &h.cfg,
        &observing,
        &Input::Observed(Snapshot {
            halted: true,
            repos: vec![],
        }),
        HOUR,
    )
    .unwrap();
    assert_eq!((c.phase, acts.len()), (Phase::Halted, 0));
}

#[test_id(tn25uup)]
#[test]
fn t4_its_effects_are_runnable_and_the_module_spawns_neither_bash_nor_spira_lc() {
    let sim = sim::doubles::service().names();
    t::t4_runnable::<H>(
        include_str!("../../src/tasks/c/hel_reap_stale.rs"),
        &sim.iter().map(String::as_str).collect::<Vec<_>>(),
    );
}

#[test_id(tb70ck5)]
#[test]
fn t5_finished_merged_and_idle_trees_go_and_the_two_listed_divergences_hold() {
    let h = t::handler::<H>(SET);
    let observing = Carry {
        phase: Phase::Observing,
    };
    let snap = repo(vec![
        tree("sp-landed", Some("LANDED"), false, 60, None),
        tree("sp-merged", Some("SUBMITTED"), true, 2 * 3_600, None),
        tree("sp-idle", Some("WORKING"), false, 49 * 3_600, None),
        tree(
            "sp-live",
            Some("LANDED"),
            false,
            60,
            Some("a live holder record"),
        ),
        tree("sp-bdclosed", Some("WORKING"), false, 60, None),
    ]);
    let (_, acts) = task::decide(&h.cfg, &observing, &Input::Observed(snap), HOUR).unwrap();
    assert_eq!(
        names(&acts),
        [task::DESTROY_WORKTREE; 3],
        "landed, merged-and-idle-1h, idle-48h go; a holder and a live lifecycle row stay"
    );
    let (_, acts) = task::decide(
        &h.cfg,
        &observing,
        &Input::Observed(repo(vec![tree("sp-a", Some("WORKING"), false, 60, None)])),
        HOUR,
    )
    .unwrap();
    assert!(
        acts.is_empty(),
        "no prune on an idle pass (divergence from today): {acts:?}"
    );
}

use runtime::taskrig::TaskRig;
use spira_runtime::tasks::a::kit;
use spira_runtime::tasks::b::kit::FIRE;

/// A landed checkout whose removal was refused: the pass stays reaping.
fn reaping_a_refused_removal() -> TaskRig {
    let world = json(&repo(vec![tree("sp-a", Some("LANDED"), false, 60, None)]));
    let mut r = TaskRig::new(1, t::handler::<H>(SET).registration())
        .unwrap()
        .double(task::OBSERVE, move |_| Ok(world.clone()));
    let (_, stream, kind) = H::boot();
    r.tick(stream, kind).unwrap();
    r
}

#[test_id(tuxr84h)]
#[test]
fn the_carry_is_kept_as_rows_and_not_as_one_whole_row() {
    let rows = kit::assert_kept_as_rows(&reaping_a_refused_removal(), task::NAME);
    assert!(rows.iter().any(|k| k == "phase"), "{rows:?}");
}

#[test_id(tbn9quu)]
#[test]
fn a_boot_repeats_no_side_effect_and_misses_none() {
    kit::assert_boot_matches_an_unstopped_run(
        reaping_a_refused_removal,
        || t::handler::<H>(SET).registration(),
        task::STREAM,
        runtime::event::EventKind::new(task::TICK, FIRE),
    );
}

#[test_id(tal3ubj)]
#[test]
fn an_idle_pass_reads_no_proc_and_a_lease_keeps_its_tree() {
    let dir = testkit::TempDir::new("reap-stale-holder");
    let run = dir.path().join("run");
    let wts = run.join("worktree");
    let repo = dir.path().join("repo");
    let git = |d: &std::path::Path, a: &[&str]| {
        assert!(
            std::process::Command::new("git")
                .args(a)
                .current_dir(d)
                .output()
                .unwrap()
                .status
                .success(),
            "{a:?}"
        )
    };
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(
        &repo,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "i",
        ],
    );
    for id in ["sp-leased", "sp-slept", "sp-kept", "concierge-held"] {
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                &format!("b-{id}"),
                wts.join(id).to_str().unwrap(),
            ],
        );
    }
    std::fs::write(wts.join("sp-kept/.spira-keep"), "").unwrap();
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(10 * 3_600);
    for id in ["sp-leased", "sp-slept", "sp-kept", "concierge-held"] {
        let admin = repo.join(".git/worktrees").join(id);
        for f in [wts.join(id), admin.join("HEAD"), admin.join("index")] {
            std::fs::File::open(f).unwrap().set_modified(old).unwrap();
        }
    }
    let deadline = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 3_600;
    std::fs::write(run.join("dwarf-a-sp-leased.pid"), "1").unwrap();
    std::fs::write(run.join("dwarf-a-sp-leased.lease"), deadline.to_string()).unwrap();
    let cgroup = dir.path().join("cgroup/app.slice/held.service");
    std::fs::create_dir_all(&cgroup).unwrap();
    std::fs::write(
        run.join("hold-concierge-held.unit"),
        format!("held.service\n{}\n", cgroup.display()),
    )
    .unwrap();
    let mut child = std::process::Command::new("sleep")
        .arg("30")
        .current_dir(wts.join("sp-slept"))
        .spawn()
        .unwrap();
    let real = hel::real::Real::minimal(dir.path().to_path_buf(), run.clone(), None);
    let repos = vec![hel::ports::Repo {
        name: "r".into(),
        root: Some(repo.clone()),
        forge_queued: false,
    }];
    let scanned = hel::stale::scan(&real, &repos, &|_| None);
    child.kill().unwrap();
    let _ = child.wait();
    let holder = |id: &str| {
        scanned[0]
            .trees
            .iter()
            .find(|t| t.id == id)
            .unwrap()
            .holder
            .clone()
    };
    assert_eq!(holder("sp-kept").as_deref(), Some("keep marker"));
    assert!(holder("sp-leased").is_some());
    assert!(holder("concierge-held").is_some());
    assert_eq!(holder("sp-slept"), None);
    let idle = |id: &str| {
        scanned[0]
            .trees
            .iter()
            .find(|t| t.id == id)
            .unwrap()
            .idle_secs
    };
    let window = 4 * 3_600;
    assert!(
        idle("sp-slept") >= window,
        "the sleep-held tree is past the idle window"
    );
    let verdict =
        |id: &str| hel::stale::verdict(None, None, idle(id), holder(id).is_some(), window);
    assert_eq!(verdict("sp-leased"), hel::stale::Verdict::Keep);
    assert!(matches!(verdict("sp-slept"), hel::stale::Verdict::Idle(_)));
}

struct NoRows;

impl spira_store::lc_call::Transport for NoRows {
    fn exchange(
        &self,
        _argv: &[String],
        _stdin: Option<&str>,
        _d: std::time::Duration,
    ) -> Result<spira_store::lc_call::Reply, String> {
        Ok(spira_store::lc_call::Reply {
            code: 1,
            out: String::new(),
            err: String::new(),
            read_ended: false,
        })
    }
}

struct Fixture {
    _dir: testkit::TempDir,
    real: hel::real::Real,
    root: std::path::PathBuf,
}

impl Fixture {
    fn new() -> Fixture {
        let dir = testkit::TempDir::new("reap-actor");
        let root = dir.join("repo");
        std::fs::create_dir_all(&root).unwrap();
        git(&root, &["init", "-q", "-b", "main"]);
        git(&root, &["commit", "-q", "--allow-empty", "-m", "x"]);
        let lc = spira_store::lc_call::LcClient::over(std::sync::Arc::new(NoRows), true);
        let real = hel::real::Real::minimal(root.clone(), dir.join("run"), None).with_lc(lc);
        Fixture {
            _dir: dir,
            real,
            root,
        }
    }

    fn tree(&self, id: &str) -> std::path::PathBuf {
        use hel::ports::World;
        let tree = self.real.worktrees().join(id);
        std::fs::create_dir_all(tree.parent().unwrap()).unwrap();
        git(
            &self.root,
            &["worktree", "add", "-q", "--detach", tree.to_str().unwrap()],
        );
        std::fs::write(tree.join(hel::terminal::KEEP_MARKER), "").unwrap();
        tree
    }

    fn make_prunable(&self, id: &str) {
        std::fs::remove_dir_all(self.tree(id)).unwrap();
    }

    fn assert_lines_by(&self, verbs: &[&str], effect: &str) {
        let log = std::fs::read_to_string(self.real.reaplog_path()).unwrap_or_default();
        let by = format!("[by spira-runtime {effect}]");
        for verb in verbs {
            let line = log
                .lines()
                .find(|l| l.contains(verb))
                .unwrap_or_else(|| panic!("no {verb} line in {log}"));
            assert!(line.ends_with(&by), "{line}");
        }
    }
}

fn git(cwd: &std::path::Path, args: &[&str]) {
    let o = std::process::Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(args)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@t")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@t")
        .output()
        .unwrap();
    assert!(o.status.success(), "{args:?}");
}

#[test_id(tqwmxou)]
#[test]
fn a_removal_lands_in_the_fixtures_own_log_when_the_process_pins_another_reaplog() {
    let elsewhere = testkit::TempDir::new("reap-elsewhere").join("reap.log");
    spira_runtime::tasks::d::acceptance::pinned_settings(&[(
        "SPIRA_REAPLOG",
        elsewhere.to_str().unwrap(),
    )])
    .expect("pin a config declaring another reaplog");
    let f = Fixture::new();
    let tree = f.tree("sp-gone");
    let input = serde_json::json!({"id": "sp-gone", "path": tree, "root": f.root, "why": "test"})
        .to_string();
    task::destroy(&f.real, &input).unwrap();
    f.assert_lines_by(&["REMOVING", "REMOVED"], task::DESTROY_WORKTREE);
    assert!(!elsewhere.exists(), "the pinned reaplog was written to");
}

#[test_id(t5rdd1d)]
#[test]
fn a_stale_removal_names_the_effect_in_both_reap_log_lines() {
    let f = Fixture::new();
    let tree = f.tree("sp-gone");
    let input = serde_json::json!({"id": "sp-gone", "path": tree, "root": f.root, "why": "test"})
        .to_string();
    task::destroy(&f.real, &input).unwrap();
    f.assert_lines_by(&["REMOVING", "REMOVED"], task::DESTROY_WORKTREE);
}

#[test_id(tv3n60t)]
#[test]
fn a_terminal_removal_and_prune_name_their_own_effects() {
    use spira_runtime::tasks::c::hel_reap_terminal as terminal;
    let f = Fixture::new();
    f.tree("sp-done");
    let input = serde_json::json!({"id": "sp-done", "root": f.root, "why": "test"}).to_string();
    terminal::destroy(&f.real, &input).unwrap();
    f.assert_lines_by(&["REMOVING", "REMOVED"], terminal::DESTROY_WORKTREE);
    f.make_prunable("sp-dangling");
    terminal::prune(&f.real, f.root.to_str().unwrap()).unwrap();
    f.assert_lines_by(&["PRUNED"], terminal::PRUNE);
}
