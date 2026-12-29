//! `spira/lake-query.sh` over a stand-in bucket (a directory) laid out as the shipping pass
//! writes it. DuckDB is the real one; `spira-config` is a stub that resolves nothing, so the
//! only configuration is what each run's environment says.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use testkit::ClearedEnv as _;

use saga::{Body, Entry, Kind, Outcome, Sort, Speaker, Told};
use serde_json::Value;
use testkit::TempDir;

const STUB_CONFIG: &str =
    "#!/bin/bash\ncase \"$1\" in resolve|env-bootstrap) ;; require) command -v \"${@: -1}\" >/dev/null ;; *) exit 1 ;; esac\n";

fn caller_tool(name: &str) -> PathBuf {
    std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|d| d.join(name))
        .find(|p| p.is_file())
        .unwrap_or_else(|| panic!("{name} is on the test's PATH"))
}

fn script() -> PathBuf {
    testkit::manifest_dir()
        .join("../spira/lake-query.sh")
        .canonicalize()
        .unwrap()
}

struct Lake {
    dir: TempDir,
    toml: PathBuf,
}

impl Lake {
    fn new() -> Lake {
        let dir = TempDir::new("lake-query");
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        testkit::write_exe(dir.join("bin/spira-config"), STUB_CONFIG);
        std::os::unix::fs::symlink(caller_tool("duckdb"), dir.join("bin/duckdb")).unwrap();
        let toml = spira_config::process::fixture_toml(&dir, &[]);
        Lake { dir, toml }
    }

    fn bucket(&self) -> PathBuf {
        self.dir.join("bucket")
    }

    fn put(&self, key: &str, bytes: &[u8]) {
        let p = self.bucket().join(key);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, bytes).unwrap();
    }

    fn attempt(&self, job: &str, attempt: &str) {
        let at = |ms, body| Entry::new(ms, body).line();
        let said = |sort, text: &str| Body::Message {
            speaker: Speaker::Agent,
            sort,
            text: text.into(),
        };
        let saga = format!(
            "=== spira attempt 1\n{}{}{}{}{}{}",
            saga::make::opened(),
            at(2000, said(Sort::Thinking, "first thought")),
            at(
                3000,
                Body::CallStarted {
                    id: "c1".into(),
                    kind: Kind::Execute,
                    name: "Bash".into(),
                    input: Value::Null,
                    background: Told::Not,
                    speaker: Speaker::Agent,
                }
            ),
            at(4000, said(Sort::Thinking, "last thought")),
            at(4500, said(Sort::Said, "words")),
            saga::make::turn_end(Outcome::Done, saga::Why::Finished, "fin"),
        );
        let raw = concat!(
            "=== spira attempt 1\n",
            r#"{"type":"system","subtype":"hook_response","hook_id":"h1","hook_name":"PreToolUse:Bash","hook_event":"PreToolUse","stdout":"","stderr":"no","exit_code":2,"outcome":"error"}"#,
            "\n",
            r#"{"type":"result","subtype":"success"}"#,
            "\n"
        );
        let base = format!("sessions/repo=a-repo/date=2026-12-17/{job}/{attempt}");
        let z = |t: &str| zstd::encode_all(t.as_bytes(), 3).unwrap();
        self.put(&format!("{base}.saga.zst"), &z(&saga));
        self.put(&format!("{base}.raw.zst"), &z(raw));
    }

    fn job(&self, job: &str, state: &str) {
        let record = format!(
            r#"{{"bead":{{"bead_id":"{job}","state":"{state}","reason":"merged clean","builder_claims":2}},"delivery":{{"batch_id":"round-7","pr":4,"merge_sha":"abc","state":"MERGED"}}}}"#
        );
        self.put(
            &format!("jobs/date=2026-12-17/{job}.json"),
            record.as_bytes(),
        );
    }

    fn run(&self, url: Option<&Path>, args: &[&str]) -> Output {
        let mut c = Command::new("bash");
        c.arg(script())
            .args(args)
            .env_cleared()
            .env(
                "PATH",
                format!(
                    "{}:{}",
                    self.dir.join("bin").display(),
                    testkit::script_path()
                ),
            )
            .env("HOME", &*self.dir)
            .env("SPIRA_TOML", &self.toml);
        if let Some(u) = url {
            c.env("SPIRA_LAKE_READ_URL", format!("file://{}", u.display()));
        }
        c.output().unwrap()
    }

    fn rows(&self, args: &[&str]) -> Vec<Value> {
        let o = self.run(Some(&self.bucket()), args);
        let out = String::from_utf8_lossy(&o.stdout);
        assert!(
            o.status.success(),
            "{args:?}: {}{}",
            out,
            String::from_utf8_lossy(&o.stderr)
        );
        serde_json::from_str(&out).unwrap()
    }
}

fn col(rows: &[Value], c: &str) -> Vec<String> {
    rows.iter()
        .map(|r| r[c].as_str().map_or(r[c].to_string(), str::to_string))
        .collect()
}

#[test_id(t8lkq01)]
#[test]
fn each_table_has_a_row_per_what_it_names_and_carries_the_job_and_attempt() {
    let l = Lake::new();
    for a in ["attempt-1", "attempt-2", "review-1"] {
        l.attempt("zz-a", a);
    }
    l.job("zz-a", "LANDED");

    let sessions = l.rows(&["sessions"]);
    let mut got = col(&sessions, "attempt");
    got.sort();
    assert_eq!(got, ["attempt-1", "attempt-2", "review-1"]);
    assert_eq!(col(&sessions, "entries"), ["6", "6", "6"]);

    let entries = l.rows(&["entries"]);
    assert_eq!(entries.len(), 18);

    let thinking = l.rows(&["thinking", "attempt = 'attempt-1' ORDER BY seq"]);
    assert_eq!(col(&thinking, "text"), ["first thought", "last thought"]);
    assert_eq!(col(&thinking, "next_call_id"), ["c1", "null"]);

    let fences = l.rows(&["fences"]);
    assert_eq!(fences.len(), 3);
    assert_eq!(col(&fences, "exit_code"), ["2", "2", "2"]);

    let jobs = l.rows(&["jobs"]);
    assert_eq!(col(&jobs, "job"), ["zz-a"]);
    assert_eq!(col(&jobs, "state"), ["LANDED"]);
    assert_eq!(col(&jobs, "reason"), ["merged clean"]);
    assert_eq!(col(&jobs, "round"), ["round-7"]);

    for (table, rows) in [
        ("sessions", &sessions),
        ("entries", &entries),
        ("thinking", &thinking),
        ("fences", &fences),
        ("jobs", &jobs),
    ] {
        for c in ["job", "attempt"] {
            assert!(rows.iter().all(|r| r.get(c).is_some()), "{table}.{c}");
        }
    }

    let joined = l.rows(&[
        "sql",
        "SELECT s.attempt, j.state, j.round FROM sessions s JOIN jobs j ON s.job = j.job ORDER BY 1",
    ]);
    assert_eq!(
        col(&joined, "attempt"),
        ["attempt-1", "attempt-2", "review-1"]
    );
    assert_eq!(col(&joined, "state"), ["LANDED"; 3]);
    assert_eq!(col(&joined, "round"), ["round-7"; 3]);
}

#[test_id(t8lkq02)]
#[test]
fn a_file_uploaded_after_the_first_query_is_in_the_next_without_anything_rebuilt() {
    let l = Lake::new();
    l.attempt("zz-a", "attempt-1");
    assert_eq!(l.rows(&["sessions"]).len(), 1);
    assert!(l.rows(&["jobs"]).is_empty());

    l.attempt("zz-a", "attempt-2");
    l.job("zz-a", "SENT_BACK");
    assert_eq!(l.rows(&["sessions"]).len(), 2);
    assert_eq!(col(&l.rows(&["jobs"]), "state"), ["SENT_BACK"]);
}

#[test_id(t8lkq03)]
#[test]
fn with_the_reader_settings_unset_it_says_so_and_reads_nothing() {
    let l = Lake::new();
    l.attempt("zz-a", "attempt-1");
    let o = l.run(None, &["sessions"]);
    assert!(!o.status.success());
    assert!(o.stdout.is_empty());
    let said = String::from_utf8_lossy(&o.stderr);
    assert!(said.contains("SPIRA_LAKE_READ_URL is not set"), "{said}");

    let o = Command::new("bash")
        .arg(script())
        .arg("sessions")
        .env_cleared()
        .env(
            "PATH",
            format!("{}:{}", l.dir.join("bin").display(), testkit::script_path()),
        )
        .env("HOME", &*l.dir)
        .env("SPIRA_TOML", &l.toml)
        .env("SPIRA_LAKE_READ_URL", "s3://bucket/x")
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&o.stderr);
    assert!(said.contains("SPIRA_LAKE_READ_REGION is not set"), "{said}");
    assert!(o.stdout.is_empty());
}
