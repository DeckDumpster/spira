//! A transcript idle for longer than the live window, appended to only while the runtime is stopped,
//! is stored by the first pass after the start: the hook the client runs when the session ends
//! names it, and the pass looks at that name and at nothing else of the history.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime};

use deciders::sweep_archive::{Snapshot, Store};
use runtime::ports::SysProc;
use testkit::TempDir;
use worker_housekeeping::sweep_archive::archive::{self, Paths};
use worker_housekeeping::sweep_archive::live::{Sweeper, LIVE_SECS};
use worker_housekeeping::sweep_archive::paths;

const SPIRA_CONFIG: &str = "#!/bin/bash\ncase \"$1\" in resolve) cat \"$STUB_RESOLVED\" ;; env-bootstrap) ;; *) exit 1 ;; esac\n";
const RUNE: &str = "scribe";

fn repo() -> PathBuf {
    testkit::manifest_dir().join("..").canonicalize().unwrap()
}

fn sys_path() -> String {
    format!("{}:{}", system_paths::USR_BIN, system_paths::BIN)
}

#[derive(Clone, Copy, Debug)]
enum Root {
    Default,
    Persona,
}

struct Rig {
    dir: TempDir,
    toml: PathBuf,
    release: PathBuf,
    paths: Paths,
    root: Root,
}

impl Rig {
    fn new(root: Root) -> Rig {
        let dir = TempDir::new("sweep-archive-stop");
        let release = dir.join("rel");
        std::fs::create_dir_all(release.join("bin")).unwrap();
        std::os::unix::fs::symlink(repo().join("spira"), release.join("spira")).unwrap();
        let (home, run, archive, config) = (
            dir.join("home"),
            dir.join("run"),
            dir.join("kept"),
            dir.join("claude-config-of-the-scribe"),
        );
        let projects = home.join(".claude").join("projects");
        std::fs::create_dir_all(&projects).unwrap();
        std::fs::create_dir_all(config.join("projects")).unwrap();
        let shown = |p: &Path| p.display().to_string();
        let prod = shown(&release.join("spira"));
        let toml = spira_config::process::fixture_toml(
            &dir,
            &[
                ("SPIRA_PROD", &prod),
                ("SPIRA_RUN", &shown(&run)),
                ("SPIRA_ARCHIVE", &shown(&archive)),
                ("SPIRA_TOKEN_PROJECTS", &shown(&projects)),
                ("SPIRA_DB", ""),
            ],
        );
        let mut text = std::fs::read_to_string(&toml).unwrap();
        text.push_str(&format!(
            "\n[persona.{RUNE}]\nsign_ins = \"claude:{}\"\n",
            shown(&config)
        ));
        std::fs::write(&toml, text).unwrap();
        let doc = spira_config::validate(&std::fs::read_to_string(&toml).unwrap()).unwrap();
        let spira = repo().join("spira");
        let env: BTreeMap<String, String> = [("HOME".to_string(), shown(&home))].into();
        let resolved = spira_config::resolve::resolve(spira_config::resolve::ResolveInput {
            env: &env,
            home: &spira,
            repo: &repo(),
            toml: Some(&doc),
            conf_d: &spira.join("conf.d"),
        })
        .unwrap_or_else(|_| panic!("the fixture config resolves"));
        std::fs::write(dir.join("resolved.sh"), resolved.to_sh_all()).unwrap();
        testkit::write_exe(release.join("bin").join("spira-config"), SPIRA_CONFIG);
        let get = |k: &str| match k {
            "SPIRA_ARCHIVE" => Ok(shown(&archive)),
            "SPIRA_TOKEN_PROJECTS" => Ok(shown(&projects)),
            "SPIRA_RUN" => Ok(shown(&run)),
            other => Err(format!("{other} is not pinned")),
        };
        let paths = paths(&get, &home, &shown(&toml)).unwrap();
        assert_eq!(paths.extra.len(), 1, "the persona's root is read");
        Rig {
            dir,
            toml,
            release,
            paths,
            root,
        }
    }

    fn projects(&self) -> &Path {
        match self.root {
            Root::Default => &self.paths.projects,
            Root::Persona => &self.paths.extra[0].1,
        }
    }

    fn rel(&self, name: &str) -> String {
        match self.root {
            Root::Default => name.to_string(),
            Root::Persona => format!("{}/{RUNE}/{name}", archive::EXTRA_PREFIX),
        }
    }

    /// `n` transcripts, each idle for twice the live window, and archived whole.
    fn archived(&self, n: usize) {
        let old = SystemTime::now() - Duration::from_secs(2 * LIVE_SECS);
        for i in 0..n {
            let file = self
                .projects()
                .join(format!("-work-p{}", i % 7))
                .join(format!("s{i}.jsonl"));
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(&file, format!("{{\"n\":{i}}}\n")).unwrap();
            std::fs::File::options()
                .write(true)
                .open(&file)
                .unwrap()
                .set_modified(old)
                .unwrap();
        }
        let mut sweeper = Sweeper::default();
        for dir in std::fs::read_dir(self.projects()).unwrap().flatten() {
            std::fs::File::open(dir.path())
                .unwrap()
                .set_modified(old)
                .unwrap();
        }
        let mut passes = 0;
        while !self.pass(&mut sweeper).sources.is_empty() {
            passes += 1;
            assert!(passes <= n, "the passes never drain");
        }
    }

    /// One pass: what the probe finds, stored and indexed as the task's effects do.
    fn pass(&self, sweeper: &mut Sweeper) -> Snapshot {
        let snapshot = sweeper.observe(&self.paths).unwrap();
        let now = snapshot.now as i64;
        for s in &snapshot.sources {
            let job = Store {
                rel: s.rel.clone(),
                size: s.size,
                mtime: s.mtime,
            };
            archive::store(&self.paths, &SysProc, &job, now).unwrap();
        }
        archive::index(&self.paths).unwrap();
        snapshot
    }

    /// The command the client runs when a session ends, as `release session-hook install` registers it.
    fn session_ended(&self, transcript: &Path) {
        let registered = release::session_hook::resolve(
            &self.release,
            "",
            &sys_path(),
            &self.toml.display().to_string(),
            self.dir.join("settings.json"),
        )
        .unwrap()
        .command_for("SessionEnd");
        let mut child = Command::new("bash")
            .env_clear()
            .env("HOME", &*self.dir)
            .env("PATH", sys_path())
            .env("STUB_RESOLVED", self.dir.join("resolved.sh"))
            .args(["-c", &registered])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let payload = serde_json::json!({
            "hook_event_name": "SessionEnd",
            "transcript_path": transcript,
        });
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.to_string().as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert_eq!(out.status.code(), Some(0), "{out:?}");
    }

    /// The bytes the archive holds of `rel`, from its record.
    fn archived_bytes(&self, rel: &str) -> u64 {
        let record = self.paths.records().join(format!("{rel}.json"));
        let row: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&record).unwrap()).unwrap();
        row["bytes"].as_u64().unwrap()
    }
}

fn stopped_appends_then_start(root: Root, history: usize) -> usize {
    stopped_appends(root, history, true)
}

fn stopped_appends(root: Root, history: usize, hooked: bool) -> usize {
    let rig = Rig::new(root);
    rig.archived(history);
    let file = rig.projects().join("-work-p0").join("s0.jsonl");
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(&file)
        .unwrap();
    f.write_all(b"{\"resumed\":true}\n{\"and\":\"ended\"}\n")
        .unwrap();
    drop(f);
    if hooked {
        rig.session_ended(&file);
    }

    archive::trace();
    let mut fresh = Sweeper::default();
    let snapshot = rig.pass(&mut fresh);
    let ops = archive::traced().len();
    let len = std::fs::metadata(&file).unwrap().len();
    let rel = rig.rel("-work-p0/s0.jsonl");
    if !hooked {
        assert!(
            snapshot.sources.is_empty(),
            "{root:?}: {:?}",
            snapshot.sources
        );
        return ops;
    }
    assert!(
        snapshot
            .sources
            .iter()
            .any(|s| s.rel == rel && s.size == len),
        "{root:?}: the first pass after the start looked at {rel}: {:?}",
        snapshot.sources
    );
    assert_eq!(rig.archived_bytes(&rel), len, "{root:?}");
    ops
}

#[test_id(tqb0h3j)]
#[test]
fn the_pass_after_a_start_stores_a_long_idle_transcript_appended_to_while_stopped_in_every_root() {
    for root in [Root::Default, Root::Persona] {
        stopped_appends_then_start(root, 10);
    }
}

#[test_id(tz8c3g9)]
#[test]
fn a_watch_that_lost_events_says_why_it_walks_every_root_and_a_first_pass_says_nothing() {
    let rig = Rig::new(Root::Default);
    let mut sweeper = Sweeper::default();
    let mut pass = |lose: bool| {
        if lose {
            sweeper.lose_events();
        }
        let mut said = vec![];
        sweeper
            .observe_saying(&rig.paths, &mut |line| said.push(line.to_string()))
            .unwrap();
        said
    };
    assert_eq!(pass(false), Vec::<String>::new());
    let said = pass(true);
    assert!(
        matches!(&said[..], [line] if line.contains("overflowed") && line.ends_with("walking every root")),
        "{said:?}"
    );
    assert_eq!(pass(false), Vec::<String>::new());
}

#[test_id(tpw4vun)]
#[test]
fn the_pass_after_a_start_does_the_same_filesystem_work_over_10_transcripts_and_over_1000() {
    for root in [Root::Default, Root::Persona] {
        let few = stopped_appends_then_start(root, 10);
        let many = stopped_appends_then_start(root, 1000);
        assert_eq!(few, many, "{root:?}");
    }
}

#[test_id(t264xka)]
#[test]
fn without_the_session_end_hook_the_pass_after_a_start_does_not_find_it() {
    for root in [Root::Default, Root::Persona] {
        stopped_appends(root, 10, false);
    }
}
