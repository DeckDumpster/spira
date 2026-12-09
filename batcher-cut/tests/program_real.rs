//! What only a real process can answer about the port; the unit tests answer for programs
//! through `gitport::Fake`.

use std::process::{Command, Stdio};

use batcher_cut::{gitport, io};
use spira_test_id::test_id;

#[test_id(tcsi85j)]
#[test]
fn a_deny_list_asked_of_a_missing_registry_is_an_error() {
    let d = testkit::TempDir::new("program-real-no-registry");
    let env = io::lifecycle_tests_env(d.path());
    let missing = d.path().join("nonexistent/test-registry");
    let err = io::deny_list_from(missing.to_str().unwrap(), &env, 77).unwrap_err();
    assert!(err.contains("nonexistent/test-registry deny-list"), "{err}");
}

#[test_id(t4ybtkq)]
#[test]
fn a_fed_start_writes_the_payload_to_the_childs_stdin_and_closes_it() {
    let mut cmd = Command::new("cat");
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped());
    let (child, fed) = gitport::start_fed(&mut cmd, b"the payload").unwrap();
    fed.unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    assert_eq!(out.stdout, b"the payload");
}

#[test_id(t7jokkp)]
#[test]
fn a_started_child_is_running_until_it_is_told_to_stop() {
    use std::os::unix::process::ExitStatusExt;
    let mut child = gitport::start(Command::new("cat").stdin(Stdio::piped())).unwrap();
    assert!(child.try_wait().unwrap().is_none());
    child.terminate();
    assert_eq!(child.wait().unwrap().signal(), Some(libc::SIGTERM));
}

#[test_id(td69vfz)]
#[test]
fn each_program_the_port_really_starts_is_counted_once_in_the_callers_tally() {
    let ((), got) = spira_config::bounded::counting(|| {
        gitport::output(&mut Command::new("true")).unwrap();
        gitport::status(&mut Command::new("true")).unwrap();
        gitport::start(&mut Command::new("true"))
            .unwrap()
            .wait()
            .unwrap();
        gitport::start_fed(
            Command::new("cat")
                .stdin(Stdio::piped())
                .stdout(Stdio::null()),
            b"x",
        )
        .unwrap()
        .0
        .wait()
        .unwrap();
    });
    assert_eq!(
        got,
        std::collections::BTreeMap::from([("cat".to_string(), 1), ("true".to_string(), 3)])
    );
}

struct Pairs {
    dir: testkit::TempDir,
}

impl Pairs {
    fn new() -> Pairs {
        let dir = testkit::TempDir::new("program-pairs");
        let d = dir.path();
        let repo = d.join("alpha");
        std::fs::create_dir_all(&repo).unwrap();
        testkit::git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(
            repo.join("f"),
            (1..=30).map(|i| format!("line {i}\n")).collect::<String>(),
        )
        .unwrap();
        let commit = |m: &str| {
            testkit::git(&repo, &["add", "-A"]);
            testkit::git(&repo, &["commit", "-q", "-m", m]);
            testkit::git(&repo, &["rev-parse", "HEAD"])
        };
        commit("base");
        testkit::git(&repo, &["branch", "local/main", "main"]);
        let tips: Vec<String> = ["a", "b"]
            .iter()
            .map(|n| {
                testkit::git(
                    &repo,
                    &["checkout", "-q", "-b", &format!("spira/sp-{n}"), "main"],
                );
                std::fs::write(
                    repo.join("f"),
                    (1..=30)
                        .map(|i| {
                            if i == 5 {
                                format!("from {n}\n")
                            } else {
                                format!("line {i}\n")
                            }
                        })
                        .collect::<String>(),
                )
                .unwrap();
                let tip = commit(n);
                testkit::git(&repo, &["checkout", "-q", "main"]);
                tip
            })
            .collect();
        let rows = serde_json::json!([
            {"bead_id": "sp-a", "state": "SUBMITTED", "tip": tips[0], "repo": "alpha"},
            {"bead_id": "sp-b", "state": "CERTIFIED", "tip": tips[1], "repo": "alpha"}
        ]);
        std::fs::write(d.join("rows.json"), rows.to_string()).unwrap();
        testkit::write_exe(
            d.join("spira-lc"),
            &format!("exec /bin/cat '{}'\n", d.join("rows.json").display()),
        );
        std::fs::create_dir_all(d.join("release/bin")).unwrap();
        for tool in [
            "tsd-write",
            "queue",
            "rebase-stale",
            "testenv",
            "gate",
            "round-vm",
        ] {
            testkit::write_exe(d.join("release/bin").join(tool), "exit 0\n");
        }
        std::fs::write(
            d.join("fixture.repos"),
            format!("alpha|{}|queue.local|local/main\n", repo.display()),
        )
        .unwrap();
        Pairs { dir }
    }

    fn run(&self, args: &[&str]) -> std::process::Output {
        batcher(self.dir.path(), "pairs", args)
    }
}

/// `batcher <command>` over the fixture repository `alpha` in `d`, in an explicit environment.
fn batcher(d: &std::path::Path, command: &str, args: &[&str]) -> std::process::Output {
    let (run, map) = (
        d.join("run").display().to_string(),
        d.join("fixture.repos").display().to_string(),
    );
    let toml = spira_config::process::fixture_toml(
        d,
        &[
            ("SPIRA_RUN", &run),
            ("SPIRA_REPO_MAP", &map),
            ("SPIRA_HOME_REPO", "alpha"),
        ],
    );
    Command::new(testkit::bin_exe("batcher"))
        .arg(command)
        .args(args)
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("HOME", d)
        .env("SPIRA_TOML", toml)
        .env("SPIRA_HOME", spira_config::process::fixture_home())
        .env("SPIRA_RELEASE", d.join("release"))
        .env("SPIRA_LC_BIN", d.join("spira-lc"))
        .output()
        .unwrap()
}

#[test_id(tko5jd3)]
#[test]
fn pairs_json_prints_one_row_per_overlapping_pair_with_its_verdict() {
    let p = Pairs::new();
    let o = p.run(&["alpha", "--json"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let rows: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    let rows = rows["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    let r = &rows[0];
    assert_eq!(
        (
            r["a"].as_str(),
            r["b"].as_str(),
            r["state_a"].as_str(),
            r["state_b"].as_str(),
            r["verdict"].as_str()
        ),
        (
            Some("sp-a"),
            Some("sp-b"),
            Some("SUBMITTED"),
            Some("CERTIFIED"),
            Some("conflict")
        )
    );
    assert_eq!(r["paths"], serde_json::json!(["f"]));
    for k in ["tip_a", "tip_b", "base", "outer", "inner"] {
        assert!(r.get(k).is_some(), "{k} is a key of every row");
    }
    let text = p.run(&["alpha"]);
    assert!(
        String::from_utf8_lossy(&text.stdout)
            .contains("sp-a (SUBMITTED) sp-b (CERTIFIED): conflict f"),
        "{}",
        String::from_utf8_lossy(&text.stdout)
    );
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&p.run(&["alpha", "--json", "sp-zzz"]).stdout)
            .unwrap()["rows"],
        serde_json::json!([])
    );
}

const SUMMARY: &str = "items (SUBMITTED, CERTIFIED, IN_DELIVERY at their branch tip)";

#[test_id(t5qielj)]
#[test]
fn pairs_summary_counts_items_and_pairs_before_the_bead_filter() {
    let p = Pairs::new();
    let text = String::from_utf8_lossy(&p.run(&["alpha"]).stdout).to_string();
    assert!(
        text.trim_end()
            .ends_with(&format!("examined 2 {SUMMARY}, 1 pairs, 1 shown")),
        "{text}"
    );
    let text = String::from_utf8_lossy(&p.run(&["alpha", "sp-zzz"]).stdout).to_string();
    assert!(
        text.trim_end()
            .ends_with(&format!("examined 2 {SUMMARY}, 1 pairs, 0 shown")),
        "{text}"
    );
    let v: serde_json::Value = serde_json::from_slice(&p.run(&["alpha", "--json"]).stdout).unwrap();
    assert_eq!(
        (
            v["items"].as_u64(),
            v["pairs"].as_u64(),
            v["rows"].as_array().map(Vec::len)
        ),
        (Some(2), Some(1), Some(1))
    );
    let v: serde_json::Value =
        serde_json::from_slice(&p.run(&["alpha", "--json", "sp-zzz"]).stdout).unwrap();
    assert_eq!(
        (v["items"].as_u64(), v["pairs"].as_u64(), v["rows"].clone()),
        (Some(2), Some(1), serde_json::json!([]))
    );
}

#[test_id(twctzan)]
#[test]
fn pairs_summary_does_not_count_a_working_item() {
    let p = Pairs::new();
    let mut rows: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(p.dir.path().join("rows.json")).unwrap())
            .unwrap();
    rows.as_array_mut().unwrap().remove(1);
    let tip = rows[0]["tip"].clone();
    rows.as_array_mut().unwrap().push(
        serde_json::json!({"bead_id": "sp-w", "state": "WORKING", "tip": tip, "repo": "alpha"}),
    );
    std::fs::write(p.dir.path().join("rows.json"), rows.to_string()).unwrap();
    let o = p.run(&["alpha"]);
    assert!(o.status.success());
    assert_eq!(
        String::from_utf8_lossy(&o.stdout).trim_end(),
        format!("examined 1 {SUMMARY}, 0 pairs, 0 shown")
    );
}

#[test_id(tiitjsh)]
#[test]
fn a_bead_argument_limits_pairs_to_those_naming_it() {
    let p = Pairs::new();
    let repo = p.dir.path().join("alpha");
    testkit::git(&repo, &["checkout", "-q", "-b", "spira/sp-c", "main"]);
    std::fs::write(
        repo.join("f"),
        (1..=30)
            .map(|i| {
                if i == 5 {
                    "from c\n".to_string()
                } else {
                    format!("line {i}\n")
                }
            })
            .collect::<String>(),
    )
    .unwrap();
    testkit::git(&repo, &["add", "-A"]);
    testkit::git(&repo, &["commit", "-q", "-m", "c"]);
    let c = testkit::git(&repo, &["rev-parse", "HEAD"]);
    testkit::git(&repo, &["checkout", "-q", "main"]);
    let rows = |bead: &str| -> Vec<(String, String)> {
        let o = p.run(&["alpha", "--json", bead]);
        let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
        v["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                (
                    r["a"].as_str().unwrap().to_string(),
                    r["b"].as_str().unwrap().to_string(),
                )
            })
            .collect()
    };
    let mut lines = serde_json::from_str::<serde_json::Value>(
        &std::fs::read_to_string(p.dir.path().join("rows.json")).unwrap(),
    )
    .unwrap();
    lines.as_array_mut().unwrap().push(
        serde_json::json!({"bead_id": "sp-c", "state": "SUBMITTED", "tip": c, "repo": "alpha"}),
    );
    std::fs::write(p.dir.path().join("rows.json"), lines.to_string()).unwrap();

    assert_eq!(rows("sp-c").len(), 2);
    assert_eq!(
        rows("sp-a"),
        vec![
            ("sp-a".to_string(), "sp-b".to_string()),
            ("sp-a".to_string(), "sp-c".to_string())
        ]
    );
}

#[test_id(tqkaxax)]
#[test]
fn a_git_failure_reading_pairs_exits_one_with_the_error_and_not_an_empty_list() {
    let p = Pairs::new();
    let repo = p.dir.path().join("alpha");
    let tip = testkit::git(&repo, &["rev-parse", "spira/sp-a"]);
    std::fs::remove_file(repo.join(".git/objects").join(&tip[..2]).join(&tip[2..])).unwrap();
    let o = p.run(&["alpha", "--json"]);
    assert_eq!(o.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&o.stderr);
    assert!(stderr.contains("batcher: sp-a and sp-b"), "{stderr}");
    let rows: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    let rows = &rows["rows"];
    assert_eq!(rows[0]["verdict"], "unknown");
    assert!(rows[0]["error"].as_str().is_some_and(|e| !e.is_empty()));
    assert_eq!(
        p.run(&["alpha", "--json", "sp-zzz"]).status.code(),
        Some(1),
        "a failed read outside the filter is still a failed read"
    );
}

const UNION: &str = "spira-config/src/retired_keys.rs";
const BUILD_ERROR: &str = "error[E0062]: field `key` specified more than once";

/// A landing ref that moved `UNION`'s entry line after the members forked, under `merge=union`.
/// sp-a rewrote the same line, sp-b changed another file, sp-c changed a distant line of `UNION`.
struct Attributed {
    dir: testkit::TempDir,
    repo: std::path::PathBuf,
    base: String,
    tips: std::collections::BTreeMap<&'static str, String>,
}

impl Attributed {
    fn new() -> Attributed {
        let dir = testkit::TempDir::new("program-path-attribute");
        let repo = dir.path().join("alpha");
        std::fs::create_dir_all(repo.join("spira-config/src")).unwrap();
        testkit::git(&repo, &["init", "-q", "-b", "main"]);
        let entries = |at: usize, with: &str| {
            (1..=30)
                .map(|i| match i == at {
                    true => format!("{with}\n"),
                    false => format!("entry {i}\n"),
                })
                .collect::<String>()
        };
        let commit = |path: &str, text: String| {
            std::fs::write(repo.join(path), text).unwrap();
            testkit::git(&repo, &["add", "-A"]);
            testkit::git(&repo, &["commit", "-q", "-m", path]);
            testkit::git(&repo, &["rev-parse", "HEAD"])
        };
        std::fs::write(
            repo.join(".gitattributes"),
            format!("{UNION} merge=union\n"),
        )
        .unwrap();
        let fork = commit(UNION, entries(0, ""));
        let tips = [
            ("sp-a", UNION, entries(5, "from a")),
            ("sp-b", "other.rs", "from b\n".to_string()),
            ("sp-c", UNION, entries(25, "from c")),
        ]
        .into_iter()
        .map(|(id, path, text)| {
            testkit::git(
                &repo,
                &["checkout", "-q", "-b", &format!("spira/{id}"), &fork],
            );
            let tip = commit(path, text);
            testkit::git(&repo, &["checkout", "-q", "main"]);
            (id, tip)
        })
        .collect();
        let base = commit(UNION, entries(5, "from the base"));
        testkit::git(&repo, &["branch", "local/main", "main"]);
        std::fs::write(
            dir.path().join("fixture.repos"),
            format!("alpha|{}|queue.local|local/main\n", repo.display()),
        )
        .unwrap();
        std::fs::create_dir_all(dir.path().join("release/bin")).unwrap();
        for tool in [
            "tsd-write",
            "queue",
            "rebase-stale",
            "testenv",
            "gate",
            "round-vm",
        ] {
            testkit::write_exe(dir.path().join("release/bin").join(tool), "exit 0\n");
        }
        Attributed {
            dir,
            repo,
            base,
            tips,
        }
    }

    fn reading(&self, suite: &str, members: &[(&str, &str)]) -> String {
        let reds = self.dir.path().join("reds");
        std::fs::write(
            &reds,
            format!("@@ {suite}\n{BUILD_ERROR}\n  --> {UNION}:1104:9\n"),
        )
        .unwrap();
        let members: Vec<String> = members.iter().map(|(i, t)| format!("{i}:{t}")).collect();
        let o = batcher(
            self.dir.path(),
            "path-attribute",
            &[
                "alpha",
                "--members",
                &members.join(","),
                "--reds",
                reds.to_str().unwrap(),
                "--base",
                &self.base,
            ],
        );
        let said = String::from_utf8_lossy(&o.stdout).into_owned();
        assert!(
            said.starts_with("verdict="),
            "{said}{}",
            String::from_utf8_lossy(&o.stderr)
        );
        said
    }

    fn member<'a>(&'a self, id: &'a str) -> (&'a str, &'a str) {
        (id, &self.tips[id])
    }
}

#[test_id(tmrmic3)]
#[test]
fn a_build_error_in_a_file_one_member_changed_ejects_it_quoting_the_compiler() {
    let f = Attributed::new();
    let said = f.reading("workspace-build", &[f.member("sp-a"), f.member("sp-b")]);
    assert!(said.contains("verdict=auto-eject\n"), "{said}");
    let eject: Vec<&str> = said.lines().filter(|l| l.starts_with("eject=")).collect();
    assert_eq!(eject.len(), 1, "{said}");
    assert!(
        eject[0].starts_with("eject=sp-a\t")
            && eject[0].contains(&format!("{BUILD_ERROR} --> {UNION}:1104")),
        "{said}"
    );
}

#[test_id(tqh4gd4)]
#[test]
fn a_build_reading_names_the_member_whose_conflict_a_merge_attribute_settled() {
    let f = Attributed::new();
    let said = f.reading(
        "workspace-build",
        &[f.member("sp-a"), f.member("sp-b"), f.member("sp-c")],
    );
    let settled: Vec<&str> = said
        .lines()
        .filter(|l| l.starts_with("conflict="))
        .collect();
    assert_eq!(
        settled,
        vec![format!("conflict=sp-a\t{UNION}: sp-a's tip conflicts with the round's base here once merge attributes are ignored; a merge attribute or resolution settled it").as_str()],
        "{said}"
    );
    let other = f.reading("unit-tests", &[f.member("sp-a"), f.member("sp-b")]);
    assert!(
        !other.contains("conflict=") && !other.contains("error["),
        "another suite's red reads as before: {other}"
    );
}

#[test_id(tsi5ny0)]
#[test]
fn a_member_that_entered_at_a_resolution_is_judged_for_the_conflict_at_its_own_tip() {
    let f = Attributed::new();
    testkit::git(&f.repo, &["checkout", "-q", "spira/sp-a"]);
    testkit::git(
        &f.repo,
        &[
            "merge",
            "-q",
            "--no-ff",
            "-m",
            "spira: sp-a: resolve conflict with local/main for round r-1",
            &f.base,
        ],
    );
    let resolved = testkit::git(&f.repo, &["rev-parse", "HEAD"]);
    testkit::git(&f.repo, &["checkout", "-q", "main"]);
    let said = f.reading("workspace-build", &[("sp-a", &resolved)]);
    assert!(
        said.contains(&format!("conflict=sp-a\t{UNION}: ")),
        "{said}"
    );
}
