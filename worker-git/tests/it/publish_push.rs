// The publish task's direct update through the running program: the real `publish.push_forge`
// request, a temporary bare remote, and a second clone that moves the remote independently.

use std::path::{Path, PathBuf};

use runtime::EffectSpec;
use serde::Deserialize;
use spira_config::local_pass::{self, Kind};

use super::{hosted, World};

const REPO: &str = "fixture-home";

/// What the program answers, as far as these tests read it.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Pushed {
    outcome: String,
    command: String,
}

struct Fixture {
    /// Holds the temporary directory the other fields live in.
    _world: World,
    program: runtime_host::programs::Hosted,
    remote: PathBuf,
    checkout: PathBuf,
    second: PathBuf,
    run: PathBuf,
    queue: PathBuf,
    /// The remote's first revision, then the two commits landed on top of it.
    a: String,
    b: String,
    c: String,
}

fn commit(dir: &Path, file: &str, subject: &str) -> String {
    std::fs::write(dir.join(file), file).unwrap();
    testkit::git(dir, &["add", file]);
    testkit::git(dir, &["commit", "-q", "-m", subject]);
    testkit::git(dir, &["rev-parse", "HEAD"])
}

fn fixture() -> Fixture {
    let root = testkit::TempDir::new("git-publish-push");
    let (run, queue) = (root.path().join("run"), root.path().join("queue"));
    let repos = root.path().join("repos");
    let remote = root.path().join("remote.git");
    let (checkout, second) = (repos.join(REPO), root.path().join("second"));
    for d in [&run, &queue, &repos] {
        std::fs::create_dir_all(d).unwrap();
    }
    testkit::git(
        root.path(),
        &["init", "-q", "--bare", "-b", "main", "remote.git"],
    );
    testkit::git(&repos, &["clone", "-q", &remote.to_string_lossy(), REPO]);
    testkit::git(&checkout, &["checkout", "-q", "-b", "local/main"]);
    let a = commit(&checkout, "a", "spira: land sp-a");
    testkit::git(&checkout, &["push", "-q", "origin", "local/main:main"]);
    let b = commit(&checkout, "b", "spira: land sp-b");
    let c = commit(&checkout, "c", "spira: land sp-c");
    testkit::git(
        root.path(),
        &["clone", "-q", &remote.to_string_lossy(), "second"],
    );
    let map = root.path().join("publish.repos");
    std::fs::write(
        &map,
        format!("{REPO}|{}|queue.local|local/main||\n", checkout.display()),
    )
    .unwrap();
    let toml = spira_config::process::fixture_toml(
        root.path(),
        &[
            ("SPIRA_RUN", &run.to_string_lossy()),
            ("SPIRA_QUEUE_DIR", &queue.to_string_lossy()),
            (
                "SPIRA_LC_SOCKET",
                &root.path().join("no-store.sock").to_string_lossy(),
            ),
            ("SPIRA_REPO_MAP", &map.to_string_lossy()),
            ("SPIRA_HOME_REPO", REPO),
            ("SPIRA_CERTIFY_PAR", "1"),
            (runtime::units::UNITS_KEY, "scripted"),
            ("SPIRA_METRICS_ENDPOINT", ""),
        ],
    );
    let mut text = std::fs::read_to_string(&toml).unwrap();
    text.push_str(&format!(
        "\n[publish.{REPO}]\nmode = \"push\"\nremote = \"origin\"\nbranch = \"main\"\n"
    ));
    std::fs::write(&toml, text).unwrap();
    let world = World { root, toml };
    local_pass::record(&run, Kind::FullSuite, &c, "test", "now").unwrap();
    Fixture {
        program: hosted(&world, true),
        _world: world,
        remote,
        checkout,
        second,
        run,
        queue,
        a,
        b,
        c,
    }
}

impl Fixture {
    fn plan(&self, base: &str, head: &str) -> String {
        serde_json::json!({
            "repo": REPO, "remote": "origin", "branch": "main",
            "base": base, "head": head, "key": "k",
        })
        .to_string()
    }

    fn push_forge(&self, input: &str) -> Result<Pushed, String> {
        runtime_host::programs::ask(
            Some(&self.program),
            &EffectSpec::keyed("publish.push_forge", "k", input, 60_000),
        )
        .map(|body| serde_json::from_str(&body).expect("a typed answer"))
    }

    fn remote_tip(&self) -> String {
        testkit::git(&self.remote, &["rev-parse", "refs/heads/main"])
    }

    fn settled_records(&self) -> usize {
        std::fs::read_dir(self.queue.join(REPO).join("published"))
            .map(|d| d.flatten().count())
            .unwrap_or(0)
    }

    fn settled_record(&self) -> String {
        let dir = self.queue.join(REPO).join("published");
        let file = std::fs::read_dir(dir).unwrap().flatten().next().unwrap();
        std::fs::read_to_string(file.path()).unwrap()
    }

    fn push_lines(&self) -> usize {
        std::fs::read_to_string(self.run.join("landing.log"))
            .unwrap_or_default()
            .lines()
            .filter(|l| l.contains("QUEUE PUBLISH_PUSH"))
            .count()
    }

    fn moved_by_the_second_clone(&self, to: &str) {
        testkit::git(
            &self.second,
            &[
                "fetch",
                "-q",
                &self.checkout.to_string_lossy(),
                "local/main",
            ],
        );
        testkit::git(
            &self.second,
            &["push", "-q", "origin", &format!("{to}:main")],
        );
    }
}

#[test_id(tvmewjo)]
#[test]
fn a_plan_whose_remote_moved_to_another_ancestor_of_the_head_writes_nothing() {
    let f = fixture();
    assert_eq!(f.remote_tip(), f.a);
    f.moved_by_the_second_clone(&f.b);
    let said = f.push_forge(&f.plan(&f.a, &f.c)).unwrap();
    assert_eq!(
        f.remote_tip(),
        f.b,
        "C is a fast-forward of B, and was not pushed"
    );
    assert_eq!(said.outcome.as_str(), "dropped", "{said:?}");
    assert_eq!((f.settled_records(), f.push_lines()), (0, 0));
}

#[test_id(t2zknns)]
#[test]
fn a_plan_the_landing_ref_the_lane_or_the_evidence_has_left_writes_nothing() {
    let f = fixture();
    let d = commit(&f.checkout, "d", "spira: land sp-d");
    let said = f.push_forge(&f.plan(&f.a, &f.c)).unwrap();
    assert_eq!(
        f.remote_tip(),
        f.a,
        "the landing ref is at {d}, not the plan's head"
    );
    assert_eq!(said.outcome.as_str(), "dropped", "{said:?}");

    let f = fixture();
    spira_config::scoped_stop::pause_repo(
        &f.run,
        REPO,
        &["publish".to_string()],
        "test",
        "held for the test",
        "world stop",
        1,
    )
    .unwrap();
    let said = f.push_forge(&f.plan(&f.a, &f.c)).unwrap();
    assert_eq!(f.remote_tip(), f.a);
    assert_eq!(said.outcome.as_str(), "held", "{said:?}");

    let f = fixture();
    std::fs::remove_file(f.run.join("local-pass/full-suite").join(&f.c)).unwrap();
    let said = f.push_forge(&f.plan(&f.a, &f.c)).unwrap();
    assert_eq!(f.remote_tip(), f.a);
    assert_eq!(said.outcome.as_str(), "missing", "{said:?}");
    assert!(said.command.contains("evidence-full-suite"), "{said:?}");
    assert_eq!(f.settled_records(), 0);
}

impl Fixture {
    /// A remote that counts each update it takes, and that loses the reply of one while `lose` exists.
    fn counting_remote(&self) -> (PathBuf, PathBuf) {
        let (count, lose) = (self.remote.join("count"), self.remote.join("lose"));
        let hook = self.remote.join("hooks/post-receive");
        testkit::write_exe(
            &hook,
            &format!(
                "#!/bin/sh\necho update >> '{}'\n[ -e '{}' ] && kill -KILL $PPID\nexit 0\n",
                count.display(),
                lose.display()
            ),
        );
        (count, lose)
    }

    fn updates(count: &Path) -> usize {
        std::fs::read_to_string(count)
            .map(|t| t.lines().count())
            .unwrap_or(0)
    }

    /// A commit landed by lint on top of the head: its tree is certified by lint, not by a round.
    fn landed_by_lint(&self, file: &str) -> String {
        let sha = commit(&self.checkout, file, &format!("spira: land sp-{file}"));
        let tree = testkit::git(&self.checkout, &["rev-parse", &format!("{sha}^{{tree}}")]);
        let cert = gate::cert::Cert::lint_only(REPO, tree, &sha, file, "test".into(), 1);
        gate::cert::write(&self.run.join("verdicts"), &cert).unwrap();
        sha
    }
}

#[test_id(tyae992)]
#[test]
fn a_current_plan_moves_the_remote_to_the_head_and_is_settled_once_and_a_head_with_no_evidence_is_refused(
) {
    let f = fixture();
    let said = f.push_forge(&f.plan(&f.a, &f.c)).unwrap();
    assert_eq!(said.outcome.as_str(), "settled", "{said:?}");
    assert_eq!(f.remote_tip(), f.c);
    assert_eq!((f.settled_records(), f.push_lines()), (1, 1));
    let record = f.settled_record();
    for (key, want) in [
        ("repo", REPO),
        ("remote", "origin"),
        ("branch", "main"),
        ("from", f.a.as_str()),
        ("to", f.c.as_str()),
    ] {
        assert!(
            record.contains(&format!("{key}={want}\n")),
            "{key} in {record}"
        );
    }

    let f = fixture();
    let lint = f.landed_by_lint("d");
    let said = f.push_forge(&f.plan(&f.a, &lint)).unwrap();
    assert_eq!(
        said.outcome, "settled",
        "a head landed by lint over a pass: {said:?}"
    );
    assert_eq!(f.remote_tip(), lint);

    let f = fixture();
    let ungated = commit(&f.checkout, "e", "spira: land sp-e");
    let said = f.push_forge(&f.plan(&f.a, &ungated)).unwrap();
    assert_eq!(said.outcome.as_str(), "missing", "{said:?}");
    assert_eq!(f.remote_tip(), f.a);
    assert_eq!(f.settled_records(), 0);
}

const DIGEST_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const DIGEST_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

impl Fixture {
    fn policy(digest: &str) -> spira_config::check_policy::CheckPolicy {
        spira_config::check_policy::CheckPolicy::parse(
            REPO,
            &format!(
                "[[check]]\nname = \"fast\"\nargv = [\"true\"]\nimage = \"img\"\n\
                 [[round_check]]\nname = \"slow\"\nargv = [\"true\"]\nimage = \"img\"\nfixtures = [\"data\"]\n\
                 [[fixture]]\nname = \"data\"\npath = \"/data\"\nsha256 = \"{digest}\"\n"
            ),
        )
        .unwrap()
    }

    fn register_policy(&self, digest: &str) {
        let toml = &self._world.toml;
        let text = std::fs::read_to_string(toml).unwrap();
        let text = text.split("\n# policy\n").next().unwrap();
        let at = format!("repo.{REPO}");
        let field = spira_config::check_policy::FIELD;
        let body = Self::policy(digest)
            .to_toml()
            .unwrap()
            .replace("[[", &format!("[[{at}.{field}."))
            .replace("\n[fixture", &format!("\n[{at}.{field}.fixture"));
        std::fs::write(
            toml,
            format!(
                "{text}\n# policy\n[{at}]\npath = \"{}\"\nmode = \"queue.local\"\n[{at}.{field}]\n{body}",
                self.checkout.display()
            ),
        )
        .unwrap();
    }

    fn round_green(&self, sha: &str, digest: &str) {
        let tree = testkit::git(&self.checkout, &["rev-parse", &format!("{sha}^{{tree}}")]);
        let policy = Self::policy(digest);
        let mut cert = gate::cert::Cert::lint_only(REPO, tree, sha, "x", "test".into(), 1);
        cert.source = gate::cert::Source::Round;
        cert.suites = policy.round_check_record().join(",");
        cert.policy = policy.round_identity();
        cert.fixtures = vec![("data".into(), digest.into())];
        gate::cert::write(&self.run.join("verdicts"), &cert).unwrap();
    }
}

#[test_id(tk7r2xw)]
#[test]
fn a_round_governed_head_is_pushed_only_under_the_round_checks_in_force_and_settled_once() {
    let f = fixture();
    f.register_policy(DIGEST_A);
    f.round_green(&f.c, DIGEST_A);
    f.register_policy(DIGEST_B);
    let said = f.push_forge(&f.plan(&f.a, &f.c)).unwrap();
    assert_eq!(said.outcome.as_str(), "missing", "{said:?}");
    assert!(said.command.contains("queue round certify"), "{said:?}");
    assert_eq!(f.remote_tip(), f.a);
    assert_eq!((f.settled_records(), f.push_lines()), (0, 0));

    f.round_green(&f.c, DIGEST_B);
    let said = f.push_forge(&f.plan(&f.a, &f.c)).unwrap();
    assert_eq!(said.outcome.as_str(), "settled", "{said:?}");
    assert_eq!(f.remote_tip(), f.c);
    assert_eq!((f.settled_records(), f.push_lines()), (1, 1));
}

#[test_id(tglc3hv)]
#[test]
fn an_update_whose_reply_was_lost_is_settled_once_by_reading_the_remote_and_never_updated_twice() {
    let f = fixture();
    let (count, lose) = f.counting_remote();
    std::fs::write(&lose, "").unwrap();
    let plan = f.plan(&f.a, &f.c);
    let first = f.push_forge(&plan);
    assert!(
        first.is_ok_and(|p| p.outcome == "settled"),
        "the remote took it"
    );
    for _ in 0..2 {
        let again = f.push_forge(&plan).unwrap();
        assert_eq!(again.outcome.as_str(), "settled", "{again:?}");
    }
    assert_eq!(f.remote_tip(), f.c);
    assert_eq!(Fixture::updates(&count), 1, "no second update");
    assert_eq!((f.settled_records(), f.push_lines()), (1, 1));

    let f = fixture();
    let (count, _) = f.counting_remote();
    testkit::git(
        &f.checkout,
        &["push", "-q", "origin", &format!("{}:refs/heads/main", f.c)],
    );
    assert_eq!((Fixture::updates(&count), f.settled_records()), (1, 0));
    for _ in 0..2 {
        let said = f.push_forge(&f.plan(&f.a, &f.c)).unwrap();
        assert_eq!(said.outcome.as_str(), "settled", "{said:?}");
    }
    assert_eq!(Fixture::updates(&count), 1, "no second update");
    assert_eq!((f.settled_records(), f.push_lines()), (1, 1));
}
