//! `dwarf lake-classes` over a stand-in bucket (a directory) laid out as the shipping pass writes
//! it, with the real DuckDB and `lake-query.sh`, and a stand-in for the model (a script).

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use saga::{Body, Entry, Outcome, Told, Why};
use testkit::TempDir;

const STUB_CONFIG: &str =
    "#!/bin/bash\ncase \"$1\" in resolve|env-bootstrap) ;; require) command -v \"${@: -1}\" >/dev/null ;; *) exit 1 ;; esac\n";

fn caller_tool(name: &str) -> PathBuf {
    std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|d| d.join(name))
        .find(|p| p.is_file())
        .unwrap_or_else(|| panic!("{name} is on the test's PATH"))
}

fn spira_file(name: &str) -> PathBuf {
    testkit::manifest_dir()
        .join("../spira")
        .join(name)
        .canonicalize()
        .unwrap()
}

struct Lake {
    dir: TempDir,
}

struct Shape<'a> {
    tool: &'a str,
    thought: &'a str,
    reads: usize,
    ending: Outcome,
}

impl Lake {
    fn new() -> Lake {
        let dir = TempDir::new("lake-classes");
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        testkit::write_exe(dir.join("bin/spira-config"), STUB_CONFIG);
        std::os::unix::fs::symlink(caller_tool("duckdb"), dir.join("bin/duckdb")).unwrap();
        Lake { dir }
    }

    fn bucket(&self) -> PathBuf {
        self.dir.join("bucket")
    }

    fn put(&self, key: &str, text: &str) {
        let p = self.bucket().join(key);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, zstd::encode_all(text.as_bytes(), 3).unwrap()).unwrap();
    }

    fn put_plain(&self, key: &str, text: &str) {
        let p = self.bucket().join(key);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    fn session(&self, job: &str, attempt: &str, s: &Shape) {
        let at = |ms, body| Entry::new(ms, body).line();
        let opened = at(
            1,
            Body::SessionOpened {
                version: saga::VERSION,
                tool: s.tool.into(),
                model: Told::Not,
                session: Told::Not,
                declares: Default::default(),
            },
        );
        let mut text = format!("=== spira attempt 1\n{opened}");
        text += &saga::make::said(s.thought).replace(
            "\"speaker\":\"agent\"",
            "\"speaker\":\"agent\",\"sort\":\"thinking\"",
        );
        for i in 0..s.reads {
            text += &saga::make::call(
                &format!("r{i}"),
                "Read",
                serde_json::json!({"path": format!("f{i}")}),
            );
        }
        text += &saga::make::call("w", "Bash", serde_json::json!({"command": "work submit"}));
        text += &saga::make::turn_end(s.ending, Why::Finished, "words");
        self.put(
            &format!("sessions/repo=a-repo/date=2026-12-17/{job}/{attempt}.saga.zst"),
            &text,
        );
    }

    fn trimmed_only(&self, job: &str, attempt: &str) {
        self.put(
            &format!("sessions/repo=a-repo/date=2026-12-17/{job}/{attempt}.raw.zst"),
            "{\"type\":\"result\"}\n",
        );
    }

    fn job(&self, job: &str, state: &str) {
        let record = format!(r#"{{"bead":{{"bead_id":"{job}","state":"{state}","reason":"r"}}}}"#);
        self.put_plain(&format!("jobs/date=2026-12-17/{job}.json"), &record);
    }

    fn run(&self, extra: &[&str]) -> Output {
        let url = format!("file://{}", self.bucket().display());
        let mut args = vec![
            "lake-classes".to_string(),
            "--query".into(),
            spira_file("lake-query.sh").display().to_string(),
            "--lake".into(),
            url.clone(),
            "--splits".into(),
            self.dir.join("splits.json").display().to_string(),
        ];
        args.extend(extra.iter().map(|s| s.to_string()));
        Command::new(testkit::bin_exe("dwarf"))
            .args(args)
            .env_clear()
            .env(
                "PATH",
                format!(
                    "{}:{}:{}",
                    self.dir.join("bin").display(),
                    system_paths::USR_BIN,
                    system_paths::BIN
                ),
            )
            .env("HOME", &*self.dir)
            .env("SPIRA_RELEASE", &*self.dir)
            .env(
                "SPIRA_HOME",
                spira_config::resolve::locate_home_for_process().unwrap(),
            )
            .env(
                "SPIRA_TOML",
                spira_config::process::fixture_toml(&self.dir, &[]),
            )
            .env("SPIRA_LAKE_READ_URL", url)
            .output()
            .unwrap()
    }

    fn print(&self, extra: &[&str]) -> String {
        let o = self.run(extra);
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        String::from_utf8(o.stdout).unwrap()
    }
}

const PLAIN: Shape = Shape {
    tool: "tool-a",
    thought: "thinking one",
    reads: 1,
    ending: Outcome::Done,
};

/// The sessions of each class, in the printout's order.
fn classes(printed: &str) -> Vec<Vec<String>> {
    printed
        .lines()
        .filter_map(|l| l.trim().strip_prefix("sessions: "))
        .map(|s| s.split(", ").map(str::to_string).collect())
        .collect()
}

fn count(printed: &str, what: &str) -> usize {
    printed
        .lines()
        .find_map(|l| l.strip_prefix(&format!("{what} = ")))
        .unwrap_or_else(|| panic!("{what} in {printed}"))
        .parse()
        .unwrap()
}

#[test_id(t8lkc01)]
#[test]
fn sessions_alike_in_everything_but_text_share_a_class_and_any_one_change_parts_them() {
    let l = Lake::new();
    for j in ["zz-a", "zz-b", "zz-c", "zz-d", "zz-e", "zz-f"] {
        l.job(j, "LANDED");
    }
    l.job("zz-g", "SENT_BACK");
    l.session("zz-a", "attempt-1", &PLAIN);
    l.session(
        "zz-b",
        "attempt-1",
        &Shape {
            thought: "other words",
            reads: 3,
            ..PLAIN
        },
    );
    l.session(
        "zz-c",
        "attempt-1",
        &Shape {
            tool: "tool-b",
            ..PLAIN
        },
    );
    l.session(
        "zz-d",
        "attempt-1",
        &Shape {
            ending: Outcome::Failed,
            ..PLAIN
        },
    );
    l.session("zz-e", "attempt-1", &Shape { reads: 0, ..PLAIN });
    l.session("zz-f", "review-1", &PLAIN);
    l.session("zz-g", "attempt-1", &PLAIN);
    l.session("zz-h", "attempt-1", &PLAIN);

    let printed = l.print(&[]);
    let mut got = classes(&printed);
    got.sort();
    assert_eq!(
        got,
        [
            vec!["zz-a/attempt-1", "zz-b/attempt-1"],
            vec!["zz-c/attempt-1"],
            vec!["zz-d/attempt-1"],
            vec!["zz-e/attempt-1"],
            vec!["zz-f/review-1"],
            vec!["zz-g/attempt-1"],
            vec!["zz-h/attempt-1"],
        ]
    );
    assert_eq!(classes(&printed)[0], ["zz-a/attempt-1", "zz-b/attempt-1"]);
    assert!(printed.contains("job=not settled"), "{printed}");
}

#[test_id(t8lkc02)]
#[test]
fn with_no_fakes_nothing_has_a_test_and_a_trimmed_log_only_is_in_no_class() {
    let l = Lake::new();
    l.session("zz-a", "attempt-1", &PLAIN);
    l.session("zz-b", "attempt-1", &Shape { reads: 0, ..PLAIN });
    l.trimmed_only("zz-c", "attempt-1");

    let first = l.print(&[]);
    assert_eq!(count(&first, "classes seen"), 2);
    assert_eq!(count(&first, "classes with a test"), 0);
    assert_eq!(count(&first, "sessions in no class with a test"), 3);
    assert!(!first.contains("zz-c"), "{first}");
    assert_eq!(l.print(&[]), first);
}

#[test_id(t8lkc03)]
#[test]
fn a_class_a_file_names_has_a_test_and_a_name_that_only_starts_like_it_does_not() {
    let l = Lake::new();
    l.session("zz-a", "attempt-1", &PLAIN);
    let name = l
        .print(&[])
        .lines()
        .find_map(|x| x.strip_suffix("  sessions=1  test=no").map(str::to_string))
        .unwrap();

    let fakes = l.dir.join("fakes");
    std::fs::create_dir_all(&fakes).unwrap();
    let fakes = fakes.display().to_string();
    std::fs::write(Path::new(&fakes).join("other.rs"), format!("// {name}~1\n")).unwrap();
    assert_eq!(
        count(&l.print(&["--fakes", &fakes]), "classes with a test"),
        0
    );

    std::fs::write(
        Path::new(&fakes).join("fake.rs"),
        format!("class = \"{name}\"\n"),
    )
    .unwrap();
    let printed = l.print(&["--fakes", &fakes]);
    assert_eq!(count(&printed, "classes with a test"), 1);
    assert_eq!(count(&printed, "sessions in no class with a test"), 0);
}

fn model(l: &Lake, reply: &str) -> String {
    let script = l.dir.join("model.sh");
    std::fs::write(l.dir.join("reply.json"), reply).unwrap();
    testkit::write_exe(
        &script,
        "#!/bin/bash\ncat >/dev/null\ncat \"$(dirname \"$0\")/reply.json\"\n",
    );
    script.display().to_string()
}

#[test_id(t8lkc04)]
#[test]
fn a_split_with_quoted_thinking_splits_the_class_and_is_recorded_and_one_without_does_not() {
    let l = Lake::new();
    l.session(
        "zz-a",
        "attempt-1",
        &Shape {
            thought: "I read it because the test failed",
            ..PLAIN
        },
    );
    l.session(
        "zz-b",
        "attempt-1",
        &Shape {
            thought: "I read it to learn the layout",
            ..PLAIN
        },
    );

    let unquoted = model(
        &l,
        r#"{"groups":[{"sessions":["zz-a/attempt-1"],"quotes":[]},{"sessions":["zz-b/attempt-1"],"quotes":[]}]}"#,
    );
    let printed = l.print(&["--split-cmd", &unquoted]);
    assert_eq!(count(&printed, "classes seen"), 1);
    assert!(
        printed.contains("not split: a group has no quoted thinking"),
        "{printed}"
    );
    assert!(!l.dir.join("splits.json").exists());

    let invented = model(
        &l,
        r#"{"groups":[{"sessions":["zz-a/attempt-1"],"quotes":[{"session":"zz-a/attempt-1","quote":"never said"}]},{"sessions":["zz-b/attempt-1"],"quotes":[{"session":"zz-b/attempt-1","quote":"to learn the layout"}]}]}"#,
    );
    assert_eq!(
        count(&l.print(&["--split-cmd", &invented]), "classes seen"),
        1
    );

    let good = model(
        &l,
        r#"{"reason":"different motives","groups":[{"sessions":["zz-a/attempt-1"],"quotes":[{"session":"zz-a/attempt-1","quote":"because the test failed"}]},{"sessions":["zz-b/attempt-1"],"quotes":[{"session":"zz-b/attempt-1","quote":"to learn the layout"}]}]}"#,
    );
    let first = l.print(&["--split-cmd", &good]);
    assert_eq!(count(&first, "classes seen"), 2);
    assert!(first.contains("\"because the test failed\""), "{first}");
    assert!(first.contains("different motives"), "{first}");

    let again = l.print(&[]);
    assert_eq!(classes(&again), classes(&first));
    let names = |p: &str| -> Vec<String> {
        p.lines()
            .filter(|x| x.contains("  sessions="))
            .map(|x| x.split("  ").next().unwrap().to_string())
            .collect()
    };
    assert_eq!(names(&again), names(&first));
    assert!(names(&again).iter().all(|n| n.contains('~')));
}

#[test_id(t8lkc05)]
#[test]
fn with_the_reader_settings_unset_the_wrapper_says_so_and_reads_nothing() {
    let l = Lake::new();
    l.session("zz-a", "attempt-1", &PLAIN);
    let o = Command::new("bash")
        .arg(spira_file("lake-classes.sh"))
        .env_clear()
        .env(
            "PATH",
            format!(
                "{}:{}:{}",
                l.dir.join("bin").display(),
                system_paths::USR_BIN,
                system_paths::BIN
            ),
        )
        .env("HOME", &*l.dir)
        .env(
            "SPIRA_TOML",
            spira_config::process::fixture_toml(&l.dir, &[]),
        )
        .output()
        .unwrap();
    assert!(!o.status.success());
    assert!(o.stdout.is_empty());
    let said = String::from_utf8_lossy(&o.stderr);
    assert!(said.contains("SPIRA_LAKE_READ_URL is not set"), "{said}");
}
