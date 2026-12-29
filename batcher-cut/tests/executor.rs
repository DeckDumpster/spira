//! `VmRunner` over the built `round-vm`: a repository's `round_executor` takes its corpus and its
//! attribution reruns.

use std::path::{Path, PathBuf};
use std::time::Duration;

use batcher::core::Member;
use batcher::drive::{MainEnd, MainKind, MainPoll, RoundRunner};
use batcher_cut::io::{self, Env, Land, Repo};
use batcher_cut::vm::VmRunner;

#[macro_use]
extern crate spira_test_id;

/// Its "remote host" is the directory `EX`; `down-run` and `down-attr` make that verb answer unreachable.
const ADAPTER: &str = r#"#!/bin/sh
EX=@EX@
verb=$1; shift
while [ $# -gt 0 ]; do
  case $1 in --*) eval "a_$(echo "${1#--}" | tr - _)=\$2"; shift 2 ;; *) shift ;; esac
done
echo "$verb $a_name $a_commit" >> "$EX/calls"
[ -e "$EX/down-$verb" ] && { echo "no route to the executor" >&2; exit 69; }
# A pass that builds a release leaves its tested tree, its binaries and their manifest.
stage_release() {
  tree=$(git -C "$EX/../tree" rev-parse "$1^{tree}")
  echo "tree=$tree" > "$2/batch.meta"
  b="$EX/work/round-bins"; rm -rf "$b"; mkdir -p "$b"
  printf 'built\n' > "$b/alpha"; chmod +x "$b/alpha"
  printf '{"schema":1,"tree":"%s","executables":[{"name":"alpha","sha256":"%s"}]}\n' \
    "$tree" "$(sha256sum < "$b/alpha" | cut -c1-64)" > "$b/round-bins.json"
}
case $verb in
prepare) mkdir -p "$EX/checkouts"; echo "$a_commit" > "$EX/checkouts/$a_name" ;;
driver) cat "$EX/driver" ;;
image) echo present ;;
run)
  cat > "$EX/job.json"
  d="$EX/work/round-work/.runtime/spira/batch-results"
  mkdir -p "$d"; echo ok > "$d/a.result"
  [ -n "$(jq -r '(.ci_entry // "") + (.only // "")' < "$EX/job.json")" ] || stage_release "$(jq -r .commit < "$EX/job.json")" "$d"
  echo "runner said this" > "$EX/work/round-runner.out" ;;
attr)
  cat > "$EX/attr-$a_name.json"
  d="$EX/work/attr-results/${a_name#attr-}"
  mkdir -p "$d"; echo ok > "$d/a.result"
  [ "$(jq -r .build < "$EX/attr-$a_name.json")" != round ] || stage_release "$(cat "$EX/checkouts/$a_name")" "$d" ;;
fetch)
  src="$EX/work/$a_path"
  [ -e "$src" ] || exit 66
  case $a_path in */) cp -r "$src". "$a_into/" ;; *) cp "$src" "$a_into/" ;; esac ;;
esac
exit 0
"#;

struct Fixture {
    dir: testkit::TempDir,
    env: Env,
    repo: Repo,
    wt: PathBuf,
    base: String,
    members: Vec<Member>,
    site: Option<testkit::round_site::Site>,
}

impl Fixture {
    fn new(tag: &str, executor: bool) -> Fixture {
        Fixture::build(tag, executor, None)
    }

    /// An executor whose adapter delegates to the stock worker, and whose second member carries
    /// `marker` (`RED` or `BREAKS`) in its tree.
    fn delegating(tag: &str, marker: &str) -> Fixture {
        Fixture::build(tag, true, Some(marker))
    }

    fn build(tag: &str, executor: bool, site: Option<&str>) -> Fixture {
        let dir = testkit::TempDir::new(tag);
        let at = |name: &str| dir.path().join(name);
        let root = testkit::manifest_dir().join("..");
        let tree = at("tree");
        std::fs::create_dir_all(&tree).unwrap();
        testkit::git(&tree, &["init", "-q", "-b", "main"]);
        for rel in [
            "testenv/src/container.rs",
            "spira-config/src/recipe.rs",
            "spira/testenv/Containerfile",
            "spira/deps.toml",
            "rust-toolchain.toml",
        ] {
            let to = tree.join(rel);
            std::fs::create_dir_all(to.parent().unwrap()).unwrap();
            std::fs::copy(root.join(rel), to).unwrap();
        }
        testkit::git(&tree, &["add", "-A"]);
        // `--base` makes round-vm list the tree's fences, and a gate with no step is refused.
        std::fs::write(tree.join("gate.steps"), "step true\n").unwrap();
        if site.is_some() {
            testkit::round_site::Site::seed_tree(&tree, &root);
        }
        testkit::git(&tree, &["add", "-A"]);
        testkit::git(&tree, &["commit", "-qm", "base"]);
        let base = testkit::git(&tree, &["rev-parse", "HEAD"]);

        let members: Vec<Member> = ["m1", "m2"]
            .iter()
            .map(|id| {
                testkit::git(&tree, &["checkout", "-q", "-b", id, &base]);
                let file = match (site, *id) {
                    (Some(marker), "m2") => marker,
                    _ => id,
                };
                std::fs::write(tree.join(file), id).unwrap();
                testkit::git(&tree, &["add", "-A"]);
                testkit::git(&tree, &["commit", "-qm", id]);
                Member {
                    id: id.to_string(),
                    tip: testkit::git(&tree, &["rev-parse", "HEAD"]),
                    title: id.to_string(),
                    priority: None,
                    express: false,
                    base_fix: false,
                    certified_at: 0,
                    stack: Default::default(),
                    blocked_by: vec![],
                    provisional: false,
                    entangled: vec![],
                }
            })
            .collect();
        testkit::git(&tree, &["checkout", "-q", "main"]);
        let wt = at("round");
        testkit::git(
            &tree,
            &[
                "worktree",
                "add",
                "-q",
                "--detach",
                wt.to_str().unwrap(),
                "m1",
            ],
        );
        testkit::git(&wt, &["merge", "-q", "--no-ff", "-m", "round", "m2"]);

        for d in ["executor/work", "bin", "run"] {
            std::fs::create_dir_all(at(d)).unwrap();
        }
        let driver = std::process::Command::new(testkit::bin_exe("round-vm"))
            .arg("driver")
            .output()
            .unwrap();
        assert!(driver.status.success());
        std::fs::write(at("executor/driver"), driver.stdout).unwrap();
        let site = site.map(|_| {
            testkit::round_site::Site::new(
                &at("executor"),
                &testkit::bin_exe("round-vm"),
                &root.join("spira"),
                &[
                    ("SPIRA_CONTAINER_BACKEND", "docker"),
                    ("SPIRA_DOCKER_HOST", "unix:///executor/rootless.sock"),
                    ("SPIRA_ROUND_VM_HOST_ADDR", "192.0.2.77"),
                    ("SPIRA_ROUND_VM_MIRROR_PORT", "9777"),
                    ("SPIRA_ROUND_VM_CTR_FIT_SECS", "33"),
                    ("SPIRA_TESTENV_NETWORK", "default"),
                ],
            )
        });
        let adapter = match &site {
            Some(site) => site.adapter(),
            None => {
                testkit::write_exe(
                    at("adapter"),
                    &ADAPTER.replace("@EX@", &format!("{:?}", at("executor"))),
                );
                at("adapter")
            }
        };
        // The CPU scope is the host's; what it wraps is what is under test.
        testkit::write_exe(
            at("bin/systemd-run"),
            "#!/bin/sh\nwhile [ \"$1\" != timeout ]; do shift; done\nexec \"$@\"\n",
        );
        testkit::write_exe(at("bin/podman"), "#!/bin/sh\nexit 0\n");

        let config = testkit::config_fixture::fixture(
            &root.join("spira"),
            dir.path(),
            &[
                ("SPIRA_RUN", at("run").to_str().unwrap()),
                ("SPIRA_ROUND_VM_STATE_DIR", at("state").to_str().unwrap()),
                ("SPIRA_TESTENV_NETWORK", "offline"),
                ("SPIRA_ROUND_VM_HOST_ADDR", "127.0.0.1"),
                ("SPIRA_ROUND_VM_MIRROR_PORT", "9431"),
                ("SPIRA_ROUND_VM_HOST", "off"),
                ("SPIRA_REPO_MAP", at("repos").to_str().unwrap()),
            ],
        );
        if executor {
            let out = std::process::Command::new(testkit::bin_exe("spira-config"))
                .args(["set", "repo.spira.round_executor"])
                .arg(&adapter)
                .arg(&config)
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
        }

        let env = Env {
            run: at("run"),
            home: root.join("spira"),
            round_vm: testkit::bin_exe("round-vm"),
            maxpar: 1,
            wall_secs: 120,
            stall_secs: 60,
            poll: Duration::from_millis(50),
            ..io::lifecycle_tests_env(dir.path())
        };
        let repo = Repo {
            name: "spira".into(),
            path: tree,
            base: "main".into(),
            forge: PathBuf::from("forge"),
            land: Land::Local,
        };
        Fixture {
            env,
            repo,
            wt,
            base,
            members,
            dir,
            site,
        }
    }

    fn process_env(&self) -> testkit::EnvGuard {
        let at = |name: &str| self.dir.path().join(name).display().to_string();
        let path = format!(
            "{}:{}:{}",
            at("bin"),
            testkit::bin_exe("testenv").parent().unwrap().display(),
            testkit::script_path()
        );
        let (home, config) = (at(""), at("config.toml"));
        testkit::env(&[
            ("HOME", Some(home.as_str())),
            ("PATH", Some(path.as_str())),
            ("SPIRA_TOML", Some(config.as_str())),
        ])
    }

    fn runner(&self) -> VmRunner<'_> {
        let mut r = VmRunner::new(
            &self.env,
            &self.repo,
            &self.wt,
            &self.base,
            "r1",
            Default::default(),
        )
        .unwrap();
        r.set_members(&self.members);
        r
    }

    fn calls(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("executor/calls")).unwrap_or_default()
    }
}

/// Polls the corpus to its end; the count only ends a hang.
fn corpus(r: &mut VmRunner<'_>) -> Result<MainPoll, String> {
    r.start_main(MainKind::Corpus, &["a".to_string()])?;
    for _ in 0..2400 {
        let polled = r.poll_main()?;
        if polled.done.is_some() {
            return Ok(polled);
        }
        r.wait();
    }
    panic!("the corpus never ended");
}

fn place(r: &VmRunner<'_>) -> String {
    std::fs::read_to_string(r.results.join("runner.place")).unwrap_or_default()
}

fn stderr_of(r: &VmRunner<'_>) -> String {
    std::fs::read_to_string(r.results.parent().unwrap().join("round-vm.stderr")).unwrap_or_default()
}

fn head_of(dir: &Path, rev: &str) -> String {
    testkit::git(dir, &["rev-parse", rev])
}

#[test_id(tfw9x4h)]
#[test]
fn the_corpus_and_an_attribution_rerun_run_on_the_repositorys_executor() {
    let f = Fixture::new("cut-exec", true);
    let _env = f.process_env();
    let mut r = f.runner();
    let ended = corpus(&mut r);
    assert!(ended.is_ok(), "{ended:?}\n{}", stderr_of(&r));
    let probe = r.filter_green_in("spira-lint", &[], &f.members[..1]);
    assert_eq!(probe, Some(true), "{}\n{}", f.calls(), stderr_of(&r));
    let placed = place(&r);
    r.close();

    let calls = f.calls();
    let round = head_of(&f.wt, "HEAD");
    let attr = head_of(&f.repo.path, "spira/batcher-attr/spira-r1-b1");
    assert_ne!(round, attr);
    for want in [
        format!("prepare round {round}"),
        "run  ".to_string(),
        format!("prepare attr-b1 {attr}"),
        "attr attr-b1 ".to_string(),
    ] {
        assert!(
            calls.lines().any(|l| l == want),
            "{want:?} not in:\n{calls}"
        );
    }
    assert!(placed.starts_with("place=executor\n"), "{placed}");
}

#[test_id(tnckz4z)]
#[test]
fn an_unreachable_executor_ends_the_corpus_with_no_verdict_and_nothing_placed_here() {
    let f = Fixture::new("cut-exec-down", true);
    let _env = f.process_env();
    std::fs::write(f.dir.path().join("executor/down-run"), "").unwrap();
    let mut r = f.runner();
    let ended = corpus(&mut r);
    assert!(ended.is_err(), "{ended:?}\n{}", f.calls());
    assert!(r.harness_fault());
    // round-vm writes its marker as it exits, which closing waits for.
    r.close();
    assert!(r.results.join("runner.unavailable").is_file(), "{ended:?}");
    let placed = place(&r);
    assert!(placed.starts_with("place=executor\n"), "{placed}");
    let state = f.dir.path().join("state");
    assert!(!state.join("host-round.lock").exists() && !state.join("pool.json").exists());
}

#[test_id(th9ejfo)]
#[test]
fn a_rerun_asked_with_no_corpus_running_is_served_on_the_executor() {
    let f = Fixture::new("cut-exec-serving", true);
    let _env = f.process_env();
    let mut r = f.runner();
    let probe = r.filter_green_in("spira-lint", &[], &f.members[..1]);
    assert_eq!(probe, Some(true), "{}\n{}", f.calls(), stderr_of(&r));
    r.close();
    let attr = head_of(&f.repo.path, "spira/batcher-attr/spira-r1-b1");
    let calls = f.calls();
    for want in [
        format!("prepare attr-b1 {attr}"),
        "attr attr-b1 ".to_string(),
    ] {
        assert!(
            calls.lines().any(|l| l == want),
            "{want:?} not in:\n{calls}"
        );
    }
    // No corpus runs: the one `run` is the set-up of the executor's home for the reruns.
    assert_eq!(
        calls.lines().filter(|l| *l == "run  ").count(),
        1,
        "{calls}"
    );
    let sent = std::fs::read_to_string(f.dir.path().join("executor/job.json")).unwrap();
    let job: serde_json::Value = serde_json::from_str(&sent).unwrap();
    assert_eq!(job["only"], "attribution-setup", "{sent}");
}

#[test_id(tahl0vc)]
#[test]
fn a_rerun_the_executor_cannot_reach_answers_no_verdict() {
    let f = Fixture::new("cut-exec-attr-down", true);
    let _env = f.process_env();
    std::fs::write(f.dir.path().join("executor/down-attr"), "").unwrap();
    let mut r = f.runner();
    let probe = r.filter_green_in("spira-lint", &[], &f.members[..1]);
    assert_eq!(probe, None, "{}\n{}", f.calls(), stderr_of(&r));
    assert_eq!(r.probe_faults().len(), 1);
    r.close();
    assert!(r.harness_fault());
    assert!(r.results.join("runner.unavailable").is_file());
    assert!(!f.dir.path().join("state/pool.json").exists());
}

#[test_id(tt0o26b)]
#[test]
fn a_repository_with_no_executor_never_asks_the_adapter() {
    let f = Fixture::new("cut-exec-none", false);
    let _env = f.process_env();
    let mut r = f.runner();
    let ended = corpus(&mut r);
    let said = stderr_of(&r);
    r.close();
    assert_eq!(f.calls(), "", "{ended:?}\n{said}");
    // This fixture has no VM key: the refusal is the leased-VM path's own.
    assert!(
        said.contains("SPIRA_ROUND_VM_HOST_KEY"),
        "{ended:?}\n{said}"
    );
}

/// The image tag the controller computes for the round tree, held by the executor.
fn hold_the_image(f: &Fixture) {
    let out = std::process::Command::new(testkit::bin_exe("round-vm"))
        .args(["image-check", "--repo", "spira", "--tree"])
        .arg(&f.repo.path)
        .args(["--rev", "HEAD"])
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stdout).into_owned();
    let tag = said
        .split_whitespace()
        .nth(1)
        .unwrap_or_else(|| {
            panic!(
                "no tag in {said:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            )
        })
        .to_string();
    f.site.as_ref().unwrap().hold_image(&tag);
}

#[test_id(tu15ecb)]
#[test]
fn a_fresh_attribution_after_its_pass_was_acknowledged_names_the_member_that_breaks_the_rerun() {
    let f = Fixture::delegating("cut-fresh", "RED");
    let _env = f.process_env();
    hold_the_image(&f);
    let site = f.site.as_ref().unwrap();
    {
        let mut pass = f.runner();
        let ended = corpus(&mut pass);
        assert!(ended.is_ok(), "{ended:?}\n{}", stderr_of(&pass));
        pass.close();
    }
    site.ack_all();
    site.forget_calls();
    assert!(site.homes().is_empty());

    let mut r = f.runner();
    let both = r.filter_green_in("unit-tests", &[], &f.members);
    let clean = r.filter_green_in("unit-tests", &[], &f.members[..1]);
    let breaking = r.filter_green_in("unit-tests", &[], &f.members[1..]);
    let said = stderr_of(&r);
    r.close();
    assert_eq!(
        (both, clean, breaking),
        (Some(false), Some(true), Some(false)),
        "{said}\n{}\n{}",
        f.calls(),
        site.attr_err()
    );
    let prepared: Vec<String> = ["b1", "b2", "b3"]
        .iter()
        .map(|job| head_of(&f.repo.path, &format!("spira/batcher-attr/spira-r1-{job}")))
        .collect();
    let tested: Vec<String> = site
        .tested()
        .iter()
        .filter_map(|l| {
            l.strip_prefix("tests ")
                .map(|r| r.split(' ').next().unwrap().to_string())
        })
        .collect();
    assert_eq!(tested, prepared, "{}", site.tested().join("\n"));
}

fn runs_of(f: &Fixture) -> usize {
    f.calls().lines().filter(|l| l.starts_with("run ")).count()
}

#[test_id(tbbyu4n)]
#[test]
fn a_rerun_in_a_home_its_own_pass_set_up_is_judged_with_no_second_set_up() {
    let f = Fixture::delegating("cut-warm", "BREAKS-RERUN");
    let _env = f.process_env();
    hold_the_image(&f);
    let mut r = f.runner();
    // The pass's own set-up leaves the launcher; its lint, with no batch to name members, ends it.
    let _ = corpus(&mut r);
    let red = r.filter_green_in("workspace-build", &[], &f.members[1..]);
    let green = r.filter_green_in("workspace-build", &[], &f.members[..1]);
    let said = stderr_of(&r);
    r.close();
    assert_eq!((red, green), (Some(false), Some(true)), "{said}");
    assert_eq!(runs_of(&f), 1, "{}", f.calls());
}

#[test_id(t8820kb)]
#[test]
fn one_set_up_serves_every_rerun_of_a_fresh_attribution() {
    let f = Fixture::delegating("cut-once", "RED");
    let _env = f.process_env();
    hold_the_image(&f);
    let mut r = f.runner();
    for subset in [&f.members[..], &f.members[..1], &f.members[1..]] {
        r.filter_green_in("unit-tests", &[], subset);
    }
    r.close();
    assert_eq!(runs_of(&f), 1, "{}", f.calls());
    let setups = std::fs::read_to_string(
        f.dir
            .path()
            .join("executor/homes")
            .join(
                f.calls()
                    .lines()
                    .find(|l| l.starts_with("run "))
                    .unwrap()
                    .rsplit(' ')
                    .next()
                    .unwrap(),
            )
            .join("round-script.log"),
    )
    .unwrap();
    assert_eq!(setups.matches("SETUP: this home is ready").count(), 1);
}

#[test_id(tidlokl)]
#[test]
fn a_fresh_attribution_uses_the_executors_own_backend_and_mirror_and_the_controllers_profile() {
    let f = Fixture::delegating("cut-backend", "RED");
    let _env = f.process_env();
    hold_the_image(&f);
    let site = f.site.as_ref().unwrap();
    let mut r = f.runner();
    let verdict = r.filter_green_in("unit-tests", &[], &f.members[1..]);
    let said = stderr_of(&r);
    r.close();
    assert_eq!(verdict, Some(false), "{said}");
    let engine = site.engine_calls();
    assert!(!engine.is_empty());
    for call in &engine {
        assert!(
            call.starts_with("docker -H unix:///executor/rootless.sock "),
            "{call}\n{}",
            engine.join("\n")
        );
    }
    let home = &site.homes()[0];
    let config = std::fs::read_to_string(home.join("round-config.toml")).unwrap();
    for want in [
        "container_backend = \"docker\"",
        "docker_host = \"unix:///executor/rootless.sock\"",
        "testenv_network = \"offline\"",
    ] {
        assert!(config.contains(want), "{want}: {config}");
    }
    let git_config = std::fs::read_to_string(home.join(".gitconfig")).unwrap();
    assert!(
        git_config.contains("git://192.0.2.77:9777/"),
        "{git_config}"
    );
    assert!(!git_config.contains("9431"), "{git_config}");
}

#[test_id(tiro8es)]
#[test]
fn a_round_tree_that_does_not_build_still_leaves_the_other_trees_their_verdicts() {
    let f = Fixture::delegating("cut-broken", "BREAKS");
    let _env = f.process_env();
    hold_the_image(&f);
    let mut r = f.runner();
    let base = r.filter_green_in("workspace-build", &[], &[]);
    let clean = r.filter_green_in("workspace-build", &[], &f.members[..1]);
    let breaking = r.filter_green_in("workspace-build", &[], &f.members[1..]);
    let said = stderr_of(&r);
    r.close();
    assert_eq!(
        (base, clean, breaking),
        (Some(true), Some(true), Some(false)),
        "{said}\n{}",
        f.site.as_ref().unwrap().attr_err()
    );
    assert!(said.contains("did not build here"), "{said}");
}

#[test_id(tinkjiq)]
#[test]
fn a_set_up_that_fails_answers_no_verdict_charges_no_member_and_names_its_cause() {
    let f = Fixture::delegating("cut-setup-fault", "RED");
    let _env = f.process_env();
    hold_the_image(&f);
    f.site.as_ref().unwrap().break_nix();
    let mut r = f.runner();
    let verdicts: Vec<_> = [&f.members[..], &f.members[1..]]
        .iter()
        .map(|subset| r.filter_green_in("unit-tests", &[], subset))
        .collect();
    let faults = r.probe_faults();
    let said = stderr_of(&r);
    r.close();
    assert_eq!(verdicts, [None, None], "{said}");
    assert_eq!(faults.len(), 2, "{faults:?}");
    assert!(
        said.contains("the build of the spira-env fails here"),
        "{said}"
    );
    assert!(said.contains("attribution set-up"), "{said}");
}

#[test_id(taqdrvl)]
#[test]
fn a_set_up_that_fails_after_the_launcher_was_built_leaves_no_launcher_and_answers_no_verdict() {
    let f = Fixture::delegating("cut-setup-sandbox", "RED");
    let _env = f.process_env();
    hold_the_image(&f);
    let site = f.site.as_ref().unwrap();
    site.break_sandbox();
    let mut r = f.runner();
    let verdict = r.filter_green_in("unit-tests", &[], &f.members[1..]);
    let said = stderr_of(&r);
    r.close();
    assert_eq!(verdict, None, "{said}");
    assert!(said.contains("bwrap cannot sandbox"), "{said}");
    let homes = site.homes();
    assert!(!homes.is_empty());
    assert!(
        homes.iter().all(|h| !h.join("round-launcher.env").exists()),
        "{homes:?}"
    );
    assert!(site.tested().is_empty());
}

#[test_id(teqeqx3)]
#[test]
fn an_executor_unreachable_for_the_set_up_gives_no_verdict_and_places_nothing_here() {
    let f = Fixture::delegating("cut-setup-down", "RED");
    let _env = f.process_env();
    hold_the_image(&f);
    f.site.as_ref().unwrap().take_down("run");
    let mut r = f.runner();
    let verdict = r.filter_green_in("unit-tests", &[], &f.members[1..]);
    r.close();
    assert_eq!(verdict, None, "{}", f.calls());
    assert!(r.results.join("runner.unavailable").is_file());
    let state = f.dir.path().join("state");
    assert!(!state.join("host-round.lock").exists() && !state.join("pool.json").exists());
}

#[test_id(tsazydg)]
#[test]
fn a_later_exact_red_rerun_after_round_vm_was_stopped_runs_at_the_round_commit_with_verified_binaries(
) {
    let f = Fixture::delegating("cut-exact", "RED");
    let _env = f.process_env();
    hold_the_image(&f);
    let site = f.site.as_ref().unwrap();
    let mut r = f.runner();
    assert_eq!(
        r.filter_green_in("unit-tests", &[], &f.members[1..]),
        Some(false)
    );
    r.stop_main().unwrap();
    site.forget_calls();

    r.start_main(MainKind::Verify, &["a".to_string()]).unwrap();
    let mut polled = None;
    for _ in 0..2400 {
        let p = r.poll_main().unwrap();
        if p.done.is_some() {
            polled = Some(p);
            break;
        }
        r.wait();
    }
    let said = stderr_of(&r);
    r.close();
    let polled = polled.unwrap_or_else(|| panic!("the rerun never ended\n{said}"));
    assert!(
        matches!(polled.done, Some(MainEnd::Ran)),
        "{:?}\n{said}",
        polled.done
    );
    let round = head_of(&f.wt, "HEAD");
    assert!(
        site.tested().contains(&format!("a {round} release")),
        "{}",
        site.tested().join("\n")
    );
    assert!(f.wt.join("target/release/testenv").is_file());
}
