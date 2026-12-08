//! T1–T6 for `watch.runtime` (contract `wiki/projects/spira/designs/tasks/watch-runtime.md`).
//! The behaviour tests are red until the task is ported: the stub's `decide` panics, the rig
//! quarantines the stream, and `assert_healthy` turns that into the failure.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use runtime::taskrig::{effects_runnable, TaskRig};
use spira_runtime::tasks::d::acceptance as acc;
use spira_runtime::tasks::d::watch_runtime::*;

fn config() -> Config {
    Config {
        run: "r".into(),
        persona: PERSONA.into(),
        max_files: MAX_FILES,
    }
}

/// One repo pinning rust `pin`, with upstream stable `stable`; no node or python pin.
fn pinned(pin: &str, stable: &str) -> Snapshot {
    let files: BTreeMap<String, Option<String>> = [
        (
            "rust-toolchain.toml".to_string(),
            Some(format!("[toolchain]\nchannel = \"{pin}\"\n")),
        ),
        ("package.json".to_string(), None),
        (".python-version".to_string(), None),
    ]
    .into();
    Snapshot {
        today: "2026-11-03".into(),
        repos: vec![Repo {
            name: "spira".into(),
            path: "h/spira".into(),
            ref_: "local/main".into(),
            files,
            naming: BTreeMap::new(),
        }],
        rust: Ok(format!(
            "[pkg.rust]\nversion = \"{stable} (abc 2026-10-30)\"\n"
        )),
        node: Ok("[]".into()),
        python: Ok("[]".into()),
        open_bumps: BTreeMap::new(),
    }
}

type World = Arc<Mutex<Snapshot>>;

fn rig(seed: u64, world: World) -> TaskRig {
    let (_, stream, kind) = WatchRuntime::boot();
    let mut r = TaskRig::new(seed, WatchRuntime::new(config()).registration())
        .unwrap()
        .double(OBSERVE, move |_| {
            Ok(serde_json::to_string(&*world.lock().unwrap()).unwrap())
        })
        .double(FILE_BUMP, |_| Ok("sp-bump1".into()))
        .double(METRICS, |_| Ok("{}".into()))
        .double(LOG, |l| Ok(l.into()));
    r.tick(stream, kind).unwrap();
    acc::assert_healthy(&r, STREAM);
    r
}

fn asked(r: &TaskRig, name: &str) -> Vec<String> {
    r.requested()
        .iter()
        .filter(|q| q.name == name)
        .map(|q| q.input.clone())
        .collect()
}

fn carry(r: &TaskRig) -> Carry {
    r.journaled()
        .iter()
        .rev()
        .find(|e| e.kind.tag == STATE)
        .map(|e| serde_json::from_str(&e.kind.body).unwrap())
        .unwrap_or_default()
}

#[test_id(te7nt4a)]
#[test]
fn t1_the_row_is_registered_and_its_boot_arms_the_six_hour_tick() {
    let row = acc::row(NAME);
    assert_eq!(
        (row.stream(), row.effects, row.keys.concat()),
        (STREAM, EFFECTS, KEYS.to_vec())
    );
    let s = acc::pinned_settings(&[]).expect("settings from the complete fixture");
    assert_eq!((row.cadence_ms)(&s), CADENCE_MS);
    assert_eq!(
        Config::pinned().map(|_| ()),
        Ok(()),
        "every key resolves through the config door"
    );
    let mut r = TaskRig::new(1, (row.build)(&s)).unwrap();
    let (_, stream, kind) = (row.boot)();
    r.tick(stream, kind).unwrap();
    assert_eq!(r.engine().next_timer_at(), Some(CADENCE_MS));
    assert_eq!(
        r.requested()
            .iter()
            .map(|q| q.name.as_str())
            .collect::<Vec<_>>(),
        [OBSERVE]
    );
}

/// The contract's silence: the probe and one metrics push; no state Emit, no log line.
#[test_id(tzyylv9)]
#[test]
fn t2_a_supported_pin_pushes_metrics_and_nothing_else() {
    let mut r = rig(1, Arc::new(Mutex::new(pinned("1.91", "1.91.0"))));
    let (journal, asks) = (r.journaled().len(), r.requested().len());
    r.advance(CADENCE_MS).unwrap();
    acc::assert_healthy(&r, STREAM);
    let names: Vec<&str> = r.requested()[asks..]
        .iter()
        .map(|q| q.name.as_str())
        .collect();
    assert_eq!(names, [OBSERVE, METRICS]);
    assert!(r.journaled()[journal..].iter().all(|e| e.kind.tag != STATE));
}

#[test_id(tmf6s3i)]
#[test]
fn t3_a_pin_goes_stale_is_filed_once_and_files_again_after_its_bump_closes() {
    let w = Arc::new(Mutex::new(pinned("1.91", "1.93.0")));
    let mut r = rig(1, w.clone());
    assert_eq!(
        asked(&r, FILE_BUMP).len(),
        1,
        "supported → stale-unfiled → filed"
    );
    assert_eq!(
        carry(&r).ledger.get("spira\trust").map(String::as_str),
        Some("sp-bump1"),
        "filed(id)"
    );
    w.lock().unwrap().open_bumps = [("spira\trust".to_string(), "sp-bump1".to_string())].into();
    r.advance(CADENCE_MS).unwrap();
    assert_eq!(
        asked(&r, FILE_BUMP).len(),
        1,
        "filing while a live bump exists is refused"
    );
    w.lock().unwrap().open_bumps.clear();
    r.advance(CADENCE_MS).unwrap();
    acc::assert_healthy(&r, STREAM);
    assert_eq!(
        asked(&r, FILE_BUMP).len(),
        2,
        "closed → stale-unfiled → filed again"
    );
}

/// A store whose live list is whatever the test last set.
struct LiveList(Mutex<Result<(i32, String, String), String>>);

impl spira_store::lc_call::Transport for LiveList {
    fn exchange(
        &self,
        argv: &[String],
        _: Option<&str>,
        _: std::time::Duration,
    ) -> Result<spira_store::lc_call::Reply, String> {
        assert_eq!(argv, ["list", "--live", "--repo", "spira"]);
        let (code, out, err) = self.0.lock().unwrap().clone()?;
        Ok(spira_store::lc_call::Reply {
            code,
            out,
            err,
            read_ended: false,
        })
    }
}

fn git(repo: &std::path::Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

/// A checkout whose `local/main` pins rust 1.91 and carries one file that does not name it.
fn pinned_checkout(tag: &str) -> testkit::TempDir {
    let dir = testkit::TempDir::new(tag);
    git(dir.path(), &["init", "-q", "-b", "local/main"]);
    std::fs::write(
        dir.join("rust-toolchain.toml"),
        "[toolchain]\nchannel = \"1.91\"\n",
    )
    .unwrap();
    std::fs::write(dir.join("notes"), "unrelated\n").unwrap();
    // The escape makes this pin's needle, `>=18`, text that no file holds.
    std::fs::write(
        dir.join("package.json"),
        "{\"engines\":{\"node\":\"\\u003e=18\"}}\n",
    )
    .unwrap();
    git(dir.path(), &["add", "."]);
    git(dir.path(), &["commit", "-q", "-m", "pin"]);
    dir
}

/// The real probe over `repo` and `store`, with upstream stable at 1.93.
fn probe(repo: &std::path::Path, store: &Arc<LiveList>, ledger: &str) -> Result<String, String> {
    let row = format!("spira|{}|queue|local/main||true\n", repo.display());
    let env = [("SPIRA_HOME_REPO".to_string(), "spira".to_string())].into();
    let registry = spira_config::repos::Registry::new(Some(&row), &env, repo);
    let lc = spira_store::lc_call::LcClient::over(store.clone(), true);
    observe_over(ledger, &registry, &lc, &|url| {
        Ok(if url.contains("rust") {
            "[pkg.rust]\nversion = \"1.93.0 (abc 2026-10-30)\"\n".into()
        } else {
            "[]".into()
        })
    })
}

#[test_id(tpgfkgw)]
#[test]
fn a_live_list_that_cannot_be_read_fails_the_probe_and_files_no_second_bump() {
    let repo = pinned_checkout("watch-runtime-live-list");
    let open = r#"[{"bead_id":"sp-open","state":"READY","title":"bump rust 1.91 to 1.93"}]"#;
    let store = Arc::new(LiveList(Mutex::new(Ok((0, open.into(), String::new())))));
    let (_, stream, kind) = WatchRuntime::boot();
    let (path, held) = (repo.path().to_path_buf(), store.clone());
    let answers = Arc::new(Mutex::new(Vec::new()));
    let seen = answers.clone();
    let mut r = TaskRig::new(1, WatchRuntime::new(config()).registration())
        .unwrap()
        .double(OBSERVE, move |ledger| {
            let answer = probe(&path, &held, ledger);
            seen.lock().unwrap().push(answer.clone());
            answer
        })
        .double(FILE_BUMP, |_| Ok("sp-bump2".into()))
        .double(METRICS, |_| Ok("{}".into()))
        .double(LOG, |l| Ok(l.into()));
    r.tick(stream, kind).unwrap();
    assert!(asked(&r, FILE_BUMP).is_empty(), "the listed bump is open");
    for (unread, cause) in [
        (Err("socket closed".to_string()), "socket closed"),
        (
            Ok((
                2,
                String::new(),
                "the control store is unreadable".to_string(),
            )),
            "the control store is unreadable",
        ),
        (Ok((0, "not json".to_string(), String::new())), "expected"),
    ] {
        *store.0.lock().unwrap() = unread;
        r.advance(CADENCE_MS).unwrap();
        assert!(
            asked(&r, FILE_BUMP).is_empty(),
            "{cause}: an unread list is not \"no open bump\""
        );
        let why = answers
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .clone()
            .expect_err(cause);
        assert!(
            why.contains("spira: spira-lc list --live --repo spira") && why.contains(cause),
            "{why}"
        );
    }
}

#[test_id(terakp4)]
#[test]
fn a_pin_grep_that_fails_fails_the_probe_and_one_that_matches_nothing_does_not() {
    let repo = pinned_checkout("watch-runtime-pin-grep");
    let store = Arc::new(LiveList(Mutex::new(Ok((0, "[]".into(), String::new())))));
    let snap: Snapshot = serde_json::from_str(&probe(repo.path(), &store, "{}").unwrap()).unwrap();
    assert_eq!(
        snap.repos[0].naming["1.91"],
        ["rust-toolchain.toml"],
        "positive control: a pin's files are named"
    );
    assert_eq!(
        snap.repos[0].naming[">=18"], [""; 0],
        "a grep that matches nothing is an answer"
    );
    let blob = git(repo.path(), &["rev-parse", "local/main:notes"]);
    std::fs::remove_file(repo.join(".git/objects").join(&blob[..2]).join(&blob[2..])).unwrap();
    let why = probe(repo.path(), &store, "{}").unwrap_err();
    assert!(
        why.contains("spira: git grep") && why.contains(&blob),
        "{why}"
    );
}

#[test_id(tvnc81q)]
#[test]
fn t4_every_effect_has_a_runner_and_a_double_and_the_module_spawns_nothing() {
    assert_eq!(
        acc::launcher(&acc::module_source("d/watch_runtime.rs")),
        None
    );
    let real: Vec<&str> = spira_runtime::tasks::routes().keys().copied().collect();
    let names = sim::doubles::service().names();
    let sim: Vec<&str> = names.iter().map(String::as_str).collect();
    assert!(!real.contains(&"watch.runtime.bogus") && !sim.contains(&"watch.runtime.bogus"));
    assert_eq!(effects_runnable(EFFECTS, &real, &sim), Ok(()));
}

/// `pass`'s title (`runtime-watch/src/lib.rs:348`) and the `cannot check` line kept in the log.
#[test_id(tmvka3q)]
#[test]
fn t5_the_bump_title_and_the_cannot_check_line_are_runtime_watchs() {
    let r = rig(1, Arc::new(Mutex::new(pinned("1.91", "1.93.0"))));
    let f = asked(&r, FILE_BUMP);
    assert!(
        f.len() == 1 && f[0].contains("bump rust 1.91 to 1.93"),
        "{f:?}"
    );
    let mut blind = pinned("1.91", "1.93.0");
    blind.rust = Err("curl: (6) Could not resolve host: static.rust-lang.org".into());
    let r = rig(1, Arc::new(Mutex::new(blind)));
    assert!(
        asked(&r, FILE_BUMP).is_empty(),
        "unreachable upstream is cannot-check, not a bump"
    );
    let logged = asked(&r, LOG);
    assert!(
        logged.len() == 1 && logged[0].contains("cannot check"),
        "{logged:?}"
    );
}

fn filed_bump() -> TaskRig {
    rig(1, Arc::new(Mutex::new(pinned("1.91", "1.93.0"))))
}

#[test_id(tdrl849)]
#[test]
fn the_carry_is_kept_as_rows_and_not_as_one_whole_row() {
    let rows = spira_runtime::tasks::a::kit::assert_kept_as_rows(&filed_bump(), NAME);
    assert!(rows.iter().any(|k| k.starts_with("ledger/")), "{rows:?}");
}

#[test_id(t2y2tid)]
#[test]
fn a_boot_repeats_no_side_effect_and_misses_none() {
    spira_runtime::tasks::a::kit::assert_boot_matches_an_unstopped_run(
        filed_bump,
        || WatchRuntime::new(config()).registration(),
        STREAM,
        WatchRuntime::boot().2,
    );
}
