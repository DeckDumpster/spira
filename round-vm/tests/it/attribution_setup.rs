//! A `--no-corpus` run on a round executor whose adapter delegates to the stock worker: it sets
//! the pass home up before it serves a rerun, so every build word is judged from an empty home.

use std::path::PathBuf;
use std::process::Command;
use testkit::ClearedEnv as _;

use testkit::round_site::Site;

const WORDS: [&str; 7] = [
    "artifacts",
    "dev",
    "round",
    "workspace",
    "unit",
    "integration",
    "lint",
];

struct World {
    dir: testkit::TempDir,
    site: Site,
    answered_by: testkit::Deadline,
}

/// All of a test's answers, inside the harness's own deadline so a silent word is reported here.
const ANSWERS_WITHIN: std::time::Duration = std::time::Duration::from_secs(90);

impl Drop for World {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            return;
        }
        let read = |p: PathBuf| std::fs::read_to_string(p).unwrap_or_default();
        eprintln!("--- run.log\n{}", read(self.dir.path().join("run.log")));
        eprintln!("--- attr.err\n{}", self.site.attr_err());
        eprintln!("--- adapter calls\n{}", self.site.calls().join("\n"));
        for home in self.site.homes() {
            eprintln!("--- set-up log\n{}", read(home.join("round-script.log")));
        }
    }
}

impl World {
    fn new(tag: &str) -> World {
        let answered_by = testkit::Deadline::after(ANSWERS_WITHIN);
        let dir = testkit::TempDir::new(tag);
        let root = testkit::manifest_dir().join("..");
        let at = |name: &str| dir.path().join(name);
        let tree = at("tree");
        std::fs::create_dir_all(&tree).unwrap();
        testkit::git(&tree, &["init", "-q", "-b", "main"]);
        for rel in spira_config::recipe::TAG_INPUTS {
            let to = tree.join(rel);
            std::fs::create_dir_all(to.parent().unwrap()).unwrap();
            std::fs::copy(root.join(rel), to).unwrap();
        }
        Site::seed_tree(&tree, &root);
        std::fs::write(tree.join("gate.steps"), "step true\n").unwrap();
        testkit::git(&tree, &["add", "-A"]);
        testkit::git(&tree, &["commit", "-qm", "base"]);
        testkit::git(&tree, &["checkout", "-q", "-b", "round"]);
        std::fs::write(tree.join("member"), "m").unwrap();
        testkit::git(&tree, &["add", "-A"]);
        testkit::git(&tree, &["commit", "-qm", "round"]);

        let site = Site::new(
            &at("executor"),
            &testkit::bin_exe("round-vm"),
            &root.join("spira"),
            &[
                ("SPIRA_CONTAINER_BACKEND", "docker"),
                ("SPIRA_DOCKER_HOST", "unix:///executor/rootless.sock"),
                ("SPIRA_ROUND_VM_HOST_ADDR", "192.0.2.77"),
                ("SPIRA_ROUND_VM_MIRROR_PORT", "9777"),
            ],
        );
        let config = testkit::config_fixture::fixture(
            &root.join("spira"),
            dir.path(),
            &[
                ("SPIRA_RUN", at("run").to_str().unwrap()),
                ("SPIRA_ROUND_VM_STATE_DIR", at("state").to_str().unwrap()),
                ("SPIRA_TESTENV_NETWORK", "offline"),
                ("SPIRA_ROUND_VM_HOST_ADDR", "127.0.0.1"),
                ("SPIRA_ROUND_VM_MIRROR_PORT", "9431"),
                ("SPIRA_REPO_MAP", at("repos").to_str().unwrap()),
            ],
        );
        let set = Command::new(testkit::bin_exe("spira-config"))
            .args(["set", "repo.spira.round_executor"])
            .arg(site.adapter())
            .arg(&config)
            .output()
            .unwrap();
        assert!(set.status.success(), "{set:?}");
        // The lifecycle record of the batch the reruns are for: its two members.
        testkit::write_exe(
            at("lc"),
            "#!/bin/sh\necho '[{\"pass\":\"3\",\"members\":[{\"bead_id\":\"m1\"},{\"bead_id\":\"m2\"}],\"ejected\":[]}]'\n",
        );
        let world = World {
            dir,
            site,
            answered_by,
        };
        let tag = world.image_tag();
        world.site.hold_image(&tag);
        world
    }

    fn tree(&self) -> PathBuf {
        self.dir.path().join("tree")
    }

    fn round_vm(&self, args: &[&str]) -> Command {
        let mut c = Command::new(testkit::bin_exe("round-vm"));
        c.args(args)
            .env_cleared()
            .env("HOME", self.dir.path())
            .env(
                "PATH",
                format!(
                    "{}:{}",
                    testkit::bin_exe("testenv").parent().unwrap().display(),
                    testkit::script_path()
                ),
            )
            .env("TMPDIR", self.dir.path())
            .env("SPIRA_HOME", testkit::manifest_dir().join("../spira"))
            .env("SPIRA_TOML", self.dir.path().join("config.toml"))
            .env("SPIRA_LC_BIN", self.dir.path().join("lc"))
            .env("SPIRA_ROUND_VM_BOOT_POLL", "0");
        c
    }

    fn break_round_tree(&self) {
        std::fs::write(self.tree().join("BREAKS"), "").unwrap();
        testkit::git(&self.tree(), &["add", "-A"]);
        testkit::git(
            &self.tree(),
            &["commit", "-qm", "round tree that does not build"],
        );
    }

    fn image_tag(&self) -> String {
        let tree = self.tree();
        let out = self
            .round_vm(&[
                "image-check",
                "--repo",
                "spira",
                "--tree",
                tree.to_str().unwrap(),
                "--rev",
                "HEAD",
            ])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout)
            .split_whitespace()
            .nth(1)
            .unwrap_or_else(|| panic!("no tag: {out:?}"))
            .to_string()
    }

    /// Puts each `(job, build)` to a `--no-corpus` run at once and returns what each answered
    /// with the run's stderr.
    fn rerun(&self, jobs: &[(&str, &str)]) -> (Vec<String>, String) {
        let spool = self.dir.path().join("spool");
        let _ = std::fs::remove_file(spool.join("close"));
        for d in ["req", "res"] {
            std::fs::create_dir_all(spool.join(d)).unwrap();
        }
        let rev = testkit::git(&self.tree(), &["rev-parse", "HEAD"]);
        for (job, build) in jobs {
            std::fs::write(
                spool.join(format!("req/{job}.req")),
                format!("branch={rev}\nsuites=a\nbuild={build}\n"),
            )
            .unwrap();
        }
        let (tree, results, log) = (
            self.tree(),
            self.dir.path().join("results"),
            self.dir.path().join("run.log"),
        );
        let mut command = self.round_vm(&[
            "run",
            tree.to_str().unwrap(),
            "--round-repo",
            "spira",
            "--base",
            "main",
            "--lint-batch",
            "b1",
            "--results-dir",
            results.to_str().unwrap(),
            "--attr-spool",
            spool.to_str().unwrap(),
            "--no-corpus",
        ]);
        command.stderr(std::fs::File::create(&log).unwrap());
        let mut child = testkit::ChildGuard::spawn(&mut command);
        let answers = jobs
            .iter()
            .map(|(job, _)| {
                let done = spool.join(format!("res/{job}.done"));
                std::fs::read_to_string(&done)
                    .unwrap_or_else(|_| {
                        let left = self
                            .answered_by
                            .left(format_args!("{} never came", done.display()));
                        testkit::await_file(&done, left, |p| std::fs::read_to_string(p).ok())
                    })
                    .trim()
                    .to_string()
            })
            .collect();
        std::fs::write(spool.join("close"), "").unwrap();
        child.wait();
        (answers, std::fs::read_to_string(log).unwrap_or_default())
    }
}

#[test_id(tk9b2gs)]
#[test]
fn every_build_word_gets_past_set_up_in_an_empty_home_and_judges_the_commit_asked_for() {
    let w = World::new("attr-setup-words");
    let jobs: Vec<(String, &str)> = WORDS
        .iter()
        .map(|word| (format!("j-{word}"), *word))
        .collect();
    let asked: Vec<(&str, &str)> = jobs.iter().map(|(j, b)| (j.as_str(), *b)).collect();
    let (answers, log) = w.rerun(&asked);
    let launcher = std::fs::read_to_string(w.site.homes()[0].join("round-launcher.env")).unwrap();
    assert_eq!(
        answers,
        vec!["rc=0"; WORDS.len()],
        "{log}\n{}\n{launcher}",
        w.site.attr_err()
    );
    assert!(!log.contains("no staged release"), "{log}");
    let commit = testkit::git(&w.tree(), &["rev-parse", "HEAD"]);
    let tested = w.site.tested();
    assert!(!tested.is_empty());
    for line in &tested {
        let words: Vec<&str> = line.split(' ').collect();
        assert_eq!(words[1], commit, "{line}");
    }
    let runs = w
        .site
        .calls()
        .iter()
        .filter(|c| c.starts_with("run "))
        .count();
    assert_eq!(runs, 1, "{}", w.site.calls().join("\n"));
}

#[test_id(th5fiyu)]
#[test]
fn two_reruns_asked_together_in_a_fresh_home_both_answer_after_one_set_up() {
    let w = World::new("attr-setup-twice");
    let (answers, log) = w.rerun(&[("j1", "workspace"), ("j2", "workspace")]);
    assert_eq!(answers, ["rc=0", "rc=0"], "{log}");
    let setup_log = std::fs::read_to_string(w.site.homes()[0].join("round-script.log")).unwrap();
    assert_eq!(setup_log.matches("SETUP: this home is ready").count(), 1);
    assert_eq!(w.site.homes().len(), 1);
}

#[test_id(t0v2xc2)]
#[test]
fn a_set_up_asked_of_a_home_already_set_up_is_used_as_it_stands_and_changes_nothing() {
    let w = World::new("attr-setup-warm");
    let (first, log) = w.rerun(&[("j1", "workspace")]);
    assert_eq!(first, ["rc=0"], "{log}");
    let home = w.site.homes().remove(0);
    let launcher = std::fs::read(home.join("round-launcher.env")).unwrap();
    let job = w.dir.path().join("replayed-job.json");
    std::fs::copy(w.dir.path().join("executor/last-job.json"), &job).unwrap();
    let checkout = w.dir.path().join("executor/trees/round");
    std::fs::create_dir_all(checkout.parent().unwrap()).unwrap();
    testkit::git(
        w.dir.path(),
        &[
            "clone",
            "-q",
            w.tree().to_str().unwrap(),
            checkout.to_str().unwrap(),
        ],
    );
    let base = w.dir.path().join("executor/trees/base");
    testkit::git(
        w.dir.path(),
        &[
            "clone",
            "-q",
            "-b",
            "main",
            w.tree().to_str().unwrap(),
            base.to_str().unwrap(),
        ],
    );
    let again = Command::new(w.dir.path().join("executor/adapter"))
        .args(["run", "--round"])
        .arg(home.file_name().unwrap())
        .stdin(std::fs::File::open(job).unwrap())
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&again.stderr);
    assert!(again.status.success(), "{again:?}");
    assert!(said.contains("used as it stands"), "{said}");
    assert_eq!(
        launcher,
        std::fs::read(home.join("round-launcher.env")).unwrap()
    );
    let setup_log = std::fs::read_to_string(home.join("round-script.log")).unwrap();
    assert_eq!(setup_log.matches("SETUP: this home is ready").count(), 1);
}

#[test_id(t7dvybz)]
#[test]
fn a_round_tree_that_does_not_build_refuses_the_words_that_need_its_build_with_rc_2_and_says_why() {
    let w = World::new("attr-setup-unbuilt");
    w.break_round_tree();
    let (answers, log) = w.rerun(&[
        ("ja", "artifacts"),
        ("jd", "dev"),
        ("ju", "unit"),
        ("ji", "integration"),
    ]);
    assert_eq!(answers, vec!["rc=2"; 4], "{log}\n{}", w.site.attr_err());
    assert!(
        w.site.attr_err().contains("did not build here"),
        "{}",
        w.site.attr_err()
    );
    assert!(w.site.tested().is_empty(), "{:?}", w.site.tested());
}
