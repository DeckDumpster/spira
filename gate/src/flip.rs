//! The registry write and fix-bead filing for a flipped test, shared by the round and the gate.

use std::cell::{Cell, RefCell};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::time::Duration;

use lifecycle::bead::BeadState;
use spira_config::bounded::Bounded;
use spira_store::lc_call::LcClient;

use crate::ports::flip_test_id;

/// How a built command is run, for a caller that starts its children through a port of its own.
pub type Runner<'a> = &'a dyn Fn(&mut Bounded) -> io::Result<Output>;

const FILE_DEADLINE: &str = "60";

#[derive(Clone, Debug, PartialEq)]
pub struct DisabledRow {
    pub test: String,
    pub state: String,
    pub bead: String,
    pub until: i64,
}

pub fn bead_id(out: &str) -> Result<String, String> {
    let start = out
        .find('{')
        .ok_or_else(|| format!("bead.sh file: no JSON in output: {out}"))?;
    let v: serde_json::Value = serde_json::from_str(&out[start..])
        .map_err(|e| format!("bead.sh file: unparsed output: {e}"))?;
    let v = match v {
        serde_json::Value::Array(a) => a
            .into_iter()
            .next()
            .ok_or("bead.sh file: empty JSON array")?,
        o => o,
    };
    v.get("id")
        .and_then(|i| i.as_str())
        .map(str::to_string)
        .ok_or_else(|| format!("bead.sh file: no id in output: {out}"))
}

/// Files a bead for `batcher`-persona work in `repo` and returns its id, parsed from the JSON
/// (law-never-derive-an-id-from-output).
pub fn file_bead(
    tmp_dir: &Path,
    repo: &str,
    persona: &str,
    tag: &str,
    title: &str,
    body: &str,
) -> Result<String, String> {
    file_bead_via(
        &Bounded::output,
        tmp_dir,
        repo,
        persona,
        tag,
        title,
        body,
        None,
    )
}

/// Files a flipped test's fix item as builder work, its child run by `run`.
pub fn file_fix_via(
    run: Runner,
    tmp_dir: &Path,
    repo: &str,
    title: &str,
    body: &str,
) -> Result<String, String> {
    file_bead_via(run, tmp_dir, repo, "builder", "flip", title, body, None)
}

/// [`file_fix_via`] for a test that flipped in the gate of `bead`, which the item records as the
/// one it came from.
pub fn file_fix_from_via(
    run: Runner,
    tmp_dir: &Path,
    repo: &str,
    title: &str,
    body: &str,
    bead: &str,
) -> Result<String, String> {
    file_bead_via(
        run,
        tmp_dir,
        repo,
        "builder",
        "flip",
        title,
        body,
        Some(bead),
    )
}

/// [`file_bead`], its child run by `run`; `came_from` is the item the new one is filed from.
#[allow(clippy::too_many_arguments)]
pub fn file_bead_via(
    run: Runner,
    tmp_dir: &Path,
    repo: &str,
    persona: &str,
    tag: &str,
    title: &str,
    body: &str,
    came_from: Option<&str>,
) -> Result<String, String> {
    fs::create_dir_all(tmp_dir).map_err(|e| format!("{}: {e}", tmp_dir.display()))?;
    let now = spira_config::vtime::now_epoch();
    let tmp = tmp_dir.join(format!("{tag}-{repo}-{now}.txt"));
    let body = format!("{}\n\nRetires: none\n", body.trim_end());
    fs::write(&tmp, body).map_err(|e| format!("{}: {e}", tmp.display()))?;
    // FORK-EDGE: bead.sh is the operator tool for filing; it stays
    let out = spira_config::release_env::child_path_env_for_process().and_then(|path| {
        run(spira_config::bounded::bounded_for("bead.sh", FILE_DEADLINE)
            .envs(path)
            .args([
                "file",
                title,
                "--for",
                persona,
                "--repo",
                repo,
                "--harness-title",
                "--body-file",
            ])
            .arg(&tmp)
            .args(came_from.into_iter().flat_map(|b| ["--came-from", b]))
            .arg("--json")
            .stdin(Stdio::null()))
        .map_err(|e| format!("bead.sh file: {e}"))
    });
    let _ = fs::remove_file(&tmp);
    let out = out?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "bead.sh file exited {}: {}",
            out.status.code().unwrap_or(-1),
            err.lines().last().unwrap_or("").trim()
        ));
    }
    bead_id(&String::from_utf8_lossy(&out.stdout))
}

/// `test-registry disable` of `test` for the registry's own hold, as `actor`.
pub fn registry_disable(
    bin: &str,
    home: &Path,
    test: &str,
    bead: &str,
    reason: &str,
    actor: &str,
) -> Result<DisabledRow, String> {
    registry_disable_via(&Bounded::output, bin, home, test, bead, reason, actor)
}

/// [`registry_disable`], its child run by `run`.
pub fn registry_disable_via(
    run: Runner,
    bin: &str,
    home: &Path,
    test: &str,
    bead: &str,
    reason: &str,
    actor: &str,
) -> Result<DisabledRow, String> {
    // batch-job: a registry write, bounded by the registry's own busy timeout
    // FORK-EDGE: machine leg test-registry (disable a flipped test)
    let out = run(spira_config::bounded::bounded_for(bin, FILE_DEADLINE)
        .args([
            "disable", "--json", "--test", test, "--bead", bead, "--reason", reason, "--actor",
            actor,
        ])
        .env(crate::real::HOME_ENV, home)
        .stdin(Stdio::null()))
    .map_err(|e| format!("{bin} disable: {e}"))?;
    let said = String::from_utf8_lossy(&out.stdout).into_owned();
    if !out.status.success() {
        return Err(format!(
            "{bin} disable --test {test} exited {}: {}{}",
            out.status.code().unwrap_or(-1),
            said.trim(),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    parse_disabled_row(&said).map_err(|e| format!("{bin} disable: {e}"))
}

/// `test-registry history` of `test`: its past rows and their fix beads.
pub fn registry_history(bin: &str, home: &Path, test: &str) -> Result<String, String> {
    let out = run_history(&Bounded::output, bin, home, test, &[])?;
    Ok(String::from_utf8_lossy(&out).into_owned())
}

fn run_history(
    run: Runner,
    bin: &str,
    home: &Path,
    test: &str,
    flags: &[&str],
) -> Result<Vec<u8>, String> {
    let out = run(spira_config::bounded::bounded_for(bin, FILE_DEADLINE)
        .arg("history")
        .args(flags)
        .args(["--test", test])
        .env(crate::real::HOME_ENV, home)
        .stdin(Stdio::null()))
    .map_err(|e| format!("{bin} history: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "{bin} history --test {test} exited {}: {}",
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(out.stdout)
}

pub use spira_store::FLIP_TEST_KEY;

/// The typed records that say which item is a flipped test's open fix item.
pub trait FixRecords {
    /// The bead each registry row of `test` named, oldest first.
    fn row_beads(&self, test: &str) -> Result<Vec<String>, String>;
    /// The unclosed items of `repo` that record `test` as the test they fix.
    fn filed_for(&self, repo: &str, test: &str) -> Result<Vec<String>, String>;
    /// `(id, lifecycle state)` of each of `ids` the machine has a row for.
    fn states(&self, ids: &[String]) -> Result<Vec<(String, String)>, String>;
}

impl<T: FixRecords + ?Sized> FixRecords for &T {
    fn row_beads(&self, test: &str) -> Result<Vec<String>, String> {
        (**self).row_beads(test)
    }
    fn filed_for(&self, repo: &str, test: &str) -> Result<Vec<String>, String> {
        (**self).filed_for(repo, test)
    }
    fn states(&self, ids: &[String]) -> Result<Vec<(String, String)>, String> {
        (**self).states(ids)
    }
}

/// [`FixRecords`] held in memory, for a simulator and for fakes; empty, every flip files.
#[derive(Default)]
pub struct MemoryRecords {
    /// `(test, bead)` of each registry row.
    pub rows: RefCell<Vec<(String, String)>>,
    /// `(id, test, lifecycle state)` of each item.
    pub items: RefCell<Vec<(String, String, String)>>,
    /// Every read is refused.
    pub unreadable: Cell<bool>,
}

impl MemoryRecords {
    pub fn item(&self, id: &str, test: &str, state: &str) {
        let row = (id.into(), test.into(), state.into());
        self.items.borrow_mut().push(row);
    }

    fn readable(&self) -> Result<(), String> {
        match self.unreadable.get() {
            true => Err("the records cannot be read".into()),
            false => Ok(()),
        }
    }
}

impl FixRecords for MemoryRecords {
    fn row_beads(&self, test: &str) -> Result<Vec<String>, String> {
        self.readable()?;
        let rows = self.rows.borrow();
        let of = rows.iter().filter(|r| r.0 == test);
        Ok(of.map(|r| r.1.clone()).collect())
    }
    fn filed_for(&self, _: &str, test: &str) -> Result<Vec<String>, String> {
        self.readable()?;
        let items = self.items.borrow();
        let of = items.iter().filter(|i| i.1 == test);
        Ok(of.map(|i| i.0.clone()).collect())
    }
    fn states(&self, ids: &[String]) -> Result<Vec<(String, String)>, String> {
        self.readable()?;
        let items = self.items.borrow();
        let of = items.iter().filter(|i| ids.contains(&i.0));
        Ok(of.map(|i| (i.0.clone(), i.2.clone())).collect())
    }
}

/// What a test a PR's red named is known by. Only the home repository's names end in test ids.
pub fn pr_test_key(home_repo: bool, test: &str) -> String {
    home_repo
        .then(|| flip_test_id(test))
        .flatten()
        .unwrap_or_else(|| test.to_string())
}

/// The open item among the latest registry row's bead and those filed for `test`.
fn open_item(records: &dyn FixRecords, repo: &str, test: &str) -> Result<Option<String>, String> {
    let mut ids: Vec<String> = records.row_beads(test)?.pop().into_iter().collect();
    ids.extend(records.filed_for(repo, test)?);
    if ids.is_empty() {
        return Ok(None);
    }
    let states = records.states(&ids)?;
    for id in ids {
        let Some((_, state)) = states.iter().find(|(i, _)| *i == id) else {
            continue;
        };
        let state = BeadState::from_str(state)
            .ok_or_else(|| format!("{id} is in no state the lifecycle knows: {state:?}"))?;
        if !state.is_terminal() {
            return Ok(Some(id));
        }
    }
    Ok(None)
}

/// The fix item of the flipped test known as `test`: its open one, else the one `file` files now
/// (which records `test`: [`file_flip`]). An unreadable record files nothing.
pub fn fix_item(
    records: &dyn FixRecords,
    repo: &str,
    test: &str,
    file: &mut dyn FnMut() -> Result<String, String>,
) -> Result<String, String> {
    match open_item(records, repo, test)
        .map_err(|e| format!("whether {test} has an open fix item cannot be told: {e}"))?
    {
        Some(id) => Ok(id),
        None => file(),
    }
}

/// Files the fix item of a flipped `test`, recording the test on it; `came_from` is the item
/// whose gate it flipped in.
pub fn file_flip(
    run: Runner,
    tmp_dir: &Path,
    repo: &str,
    title: &str,
    body: &str,
    came_from: Option<&str>,
    test: &str,
) -> Result<String, String> {
    let recording = |c: &mut Bounded| {
        c.args(["--flip-test", test]);
        run(c)
    };
    match came_from {
        Some(bead) => file_fix_from_via(&recording, tmp_dir, repo, title, body, bead),
        None => file_fix_via(&recording, tmp_dir, repo, title, body),
    }
}

#[derive(serde::Deserialize)]
struct History {
    history: Vec<HistoryRow>,
}

#[derive(serde::Deserialize)]
struct HistoryRow {
    bead: Option<String>,
}

/// The beads `test-registry history --json` of `test` names, oldest first.
fn history_beads(run: Runner, bin: &str, home: &Path, test: &str) -> Result<Vec<String>, String> {
    let out = run_history(run, bin, home, test, &["--json"])?;
    let said: History =
        serde_json::from_slice(&out).map_err(|e| format!("{bin} history: unparsed answer: {e}"))?;
    Ok(said
        .history
        .into_iter()
        .filter_map(|r| r.bead)
        .filter(|b| !b.is_empty())
        .collect())
}

/// [`FixRecords`] over the test registry and `spira-lc`.
pub struct StoreRecords {
    home: PathBuf,
    client: Option<LcClient>,
}

impl StoreRecords {
    pub fn new(home: PathBuf) -> Self {
        StoreRecords { home, client: None }
    }

    /// [`StoreRecords::new`] asking `client` rather than the configured `spira-lc`.
    pub fn over(home: PathBuf, client: LcClient) -> Self {
        StoreRecords {
            home,
            client: Some(client),
        }
    }

    fn client(&self) -> Result<LcClient, String> {
        let client = match &self.client {
            Some(c) => c.clone(),
            None => LcClient::configured()?,
        };
        // batch-job: a flip's records are read once, after a whole gate or round
        Ok(client.within(Duration::from_secs(60)))
    }

    fn call(&self, args: &[&str]) -> Result<String, String> {
        let reply = self.client()?.call(args)?;
        if reply.code != 0 {
            return Err(format!(
                "spira-lc {} exited {}: {}",
                args.join(" "),
                reply.code,
                reply.why()
            ));
        }
        Ok(reply.out)
    }
}

#[derive(serde::Deserialize)]
struct Listed {
    id: String,
}

impl FixRecords for StoreRecords {
    fn row_beads(&self, test: &str) -> Result<Vec<String>, String> {
        let bin = spira_config::release_env::tool("test-registry")?;
        history_beads(&Bounded::output, &bin, &self.home, test)
    }

    fn filed_for(&self, repo: &str, test: &str) -> Result<Vec<String>, String> {
        let label = format!("repo:{repo}");
        let field = format!("{FLIP_TEST_KEY}={test}");
        let out = self.call(&[
            "content",
            "list",
            "--label",
            &label,
            "--metadata-field",
            &field,
            "--limit",
            "0",
            "--brief",
            "--json",
        ])?;
        let rows: Vec<Listed> = serde_json::from_str(out.trim())
            .map_err(|e| format!("spira-lc content list: unparsed answer: {e}"))?;
        Ok(rows.into_iter().map(|r| r.id).collect())
    }

    fn states(&self, ids: &[String]) -> Result<Vec<(String, String)>, String> {
        let rows = spira_store::lc_state::list_bare_ids_on(&self.client()?, ids)?;
        Ok(rows.into_iter().map(|r| (r.bead_id, r.state)).collect())
    }
}

/// The row in `test-registry disable --json`'s stdout.
pub fn parse_disabled_row(said: &str) -> Result<DisabledRow, String> {
    let v: serde_json::Value =
        serde_json::from_str(said).map_err(|e| format!("unparsed output: {e}"))?;
    let row = &v["row"];
    let text = |k: &str| {
        row[k]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| format!("no {k} in {said}"))
    };
    Ok(DisabledRow {
        test: text("test")?,
        state: text("state")?,
        bead: text("bead")?,
        until: row["until"]
            .as_i64()
            .ok_or_else(|| format!("no until in {said}"))?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    fn flip(r: &MemoryRecords, test: &str) -> (Result<String, String>, usize) {
        let mut filed = 0;
        let id = fix_item(r, "spira", test, &mut || {
            filed += 1;
            Ok("sp-new".into())
        });
        (id, filed)
    }

    #[test_id(tk3mxlv)]
    #[test]
    fn the_latest_registry_rows_open_bead_is_the_fix_item_and_nothing_is_filed() {
        let r = MemoryRecords::default();
        for (bead, state) in [("sp-old", "READY"), ("sp-hand", "WORKING")] {
            r.rows
                .borrow_mut()
                .push(("test:t0aaaaa".into(), bead.into()));
            r.item(bead, "", state);
        }
        assert_eq!(flip(&r, "test:t0aaaaa"), (Ok("sp-hand".into()), 0));
    }

    #[test_id(txzbrx2)]
    #[test]
    fn a_landed_or_unknown_fix_item_is_replaced_and_later_flips_share_the_new_one() {
        let r = MemoryRecords::default();
        r.rows
            .borrow_mut()
            .push(("test:t0aaaaa".into(), "sp-gone".into()));
        r.item("sp-done", "test:t0aaaaa", "LANDED");
        assert_eq!(flip(&r, "test:t0aaaaa"), (Ok("sp-new".into()), 1));
        r.item("sp-new", "test:t0aaaaa", "READY");
        assert_eq!(flip(&r, "test:t0aaaaa"), (Ok("sp-new".into()), 0));
    }

    #[test_id(txxz4sr)]
    #[test]
    fn an_unreadable_record_files_nothing_and_names_the_test() {
        let down = MemoryRecords::default();
        down.unreadable.set(true);
        let strange = MemoryRecords::default();
        strange.item("sp-a", "t::x", "PUZZLED");
        for r in [down, strange] {
            let (id, filed) = flip(&r, "t::x");
            assert!(id.unwrap_err().contains("t::x"));
            assert_eq!(filed, 0);
        }
    }

    #[test_id(tfifil6)]
    #[test]
    fn the_registry_is_asked_for_typed_history_and_each_rows_bead_is_read() {
        let asked = std::cell::RefCell::new(Vec::new());
        let beads = history_beads(
            &|c| {
                *asked.borrow_mut() = c
                    .get_args()
                    .map(|a| a.to_string_lossy().into_owned())
                    .collect::<Vec<String>>();
                Ok(Output {
                    status: std::os::unix::process::ExitStatusExt::from_raw(0),
                    stdout: br#"{"ok":true,"history":[{"seq":1,"bead":"sp-a"},{"seq":2,"bead":null},{"seq":3,"bead":"sp-b"}]}"#.to_vec(),
                    stderr: vec![],
                })
            },
            "test-registry",
            Path::new("h"),
            "test:t0aaaaa",
        );
        assert_eq!(beads.unwrap(), ["sp-a", "sp-b"]);
        assert_eq!(
            asked.into_inner(),
            ["history", "--json", "--test", "test:t0aaaaa"]
        );
    }

    #[test_id(tif8hdh)]
    #[test]
    fn a_filed_flip_records_its_test_through_the_filing_itself() {
        let dir = testkit::TempDir::new("gate-flip-records-test");
        let toml = spira_config::process::fixture_toml(dir.path(), &[]);
        let _env = testkit::env(&[
            ("SPIRA_TOML", Some(&toml.to_string_lossy())),
            ("SPIRA_RELEASE", Some(&dir.path().to_string_lossy())),
            (
                "SPIRA_HOME",
                Some(&testkit::manifest_dir().join("../spira").to_string_lossy()),
            ),
        ]);
        for came_from in [None, Some("sp-g1")] {
            let seen = std::cell::RefCell::new(Vec::new());
            let run = |c: &mut Bounded| {
                *seen.borrow_mut() = c
                    .get_args()
                    .map(|a| a.to_string_lossy().into_owned())
                    .collect::<Vec<String>>();
                Ok(Output {
                    status: std::os::unix::process::ExitStatusExt::from_raw(0),
                    stdout: br#"{"id":"sp-fix"}"#.to_vec(),
                    stderr: vec![],
                })
            };
            spira_config::process::with_fresh(|| {
                file_flip(&run, dir.path(), "r", "t", "b", came_from, "a::x")
            })
            .unwrap()
            .unwrap();
            let args = seen.into_inner();
            let at = args.iter().position(|a| a == "--flip-test").expect("named");
            assert_eq!(args[at + 1], "a::x");
        }
    }

    struct Rows(i32);

    impl spira_store::lc_call::Transport for Rows {
        fn exchange(
            &self,
            _: &[String],
            _: Option<&str>,
            _: Duration,
        ) -> Result<spira_store::lc_call::Reply, String> {
            let out = r#"[{"bead_id":"sp-a","state":"LANDED"},{"bead_id":"sp-b","state":"READY"}]"#;
            Ok(spira_store::lc_call::Reply {
                code: self.0,
                out: out.into(),
                err: "store down".into(),
                read_ended: false,
            })
        }
    }

    #[test_id(t7cv0ha)]
    #[test]
    fn the_stores_lifecycle_states_pick_the_open_item_and_a_failed_read_is_refused() {
        let over =
            |code| StoreRecords::over(PathBuf::new(), LcClient::over(Arc::new(Rows(code)), false));
        let ids = ["sp-a".to_string(), "sp-b".to_string()];
        assert_eq!(
            over(0).states(&ids).unwrap(),
            [
                ("sp-a".into(), "LANDED".into()),
                ("sp-b".into(), "READY".into())
            ]
        );
        assert!(over(3).states(&ids).is_err());
    }

    struct Lc(Mutex<Vec<String>>);

    impl spira_store::lc_call::Transport for Lc {
        fn exchange(
            &self,
            argv: &[String],
            _: Option<&str>,
            _: Duration,
        ) -> Result<spira_store::lc_call::Reply, String> {
            self.0.lock().unwrap().push(argv.join(" "));
            let out = match argv[1].as_str() {
                "list" => r#"[{"id":"sp-a"}]"#,
                _ => "",
            };
            Ok(spira_store::lc_call::Reply {
                code: 0,
                out: out.into(),
                err: String::new(),
                read_ended: false,
            })
        }
    }

    #[test_id(t7imky4)]
    #[test]
    fn the_store_is_asked_for_items_by_a_typed_field() {
        let seen = Arc::new(Lc(Mutex::new(vec![])));
        let r = StoreRecords::over(PathBuf::new(), LcClient::over(seen.clone(), false));
        assert_eq!(r.filed_for("spira", "test:t0aaaaa").unwrap(), ["sp-a"]);
        assert_eq!(
            *seen.0.lock().unwrap(),
            [
                "content list --label repo:spira --metadata-field flip_test=test:t0aaaaa --limit 0 --brief --json",
            ]
        );
    }

    #[test_id(t4311jt)]
    #[test]
    fn the_row_is_written_by_the_named_actor_for_the_named_bead() {
        let dir = testkit::TempDir::new("gate-flip-registry");
        let log = dir.path().join("argv");
        let tool = dir.path().join("test-registry");
        testkit::write_exe(
            &tool,
            &format!("#!/bin/sh\necho \"$@\" > {}\necho '{{\"row\":{{\"test\":\"test:t0aaaaa\",\"state\":\"disabled\",\"bead\":\"sp-fix\",\"until\":1790000000}}}}'\n", log.display()),
        );
        let row = registry_disable(
            tool.to_str().unwrap(),
            dir.path(),
            "test:t0aaaaa",
            "sp-fix",
            "flipped",
            "gate",
        )
        .unwrap();
        assert_eq!((row.bead.as_str(), row.until), ("sp-fix", 1790000000));
        let argv = std::fs::read_to_string(&log).unwrap();
        assert!(
            argv.contains("--test test:t0aaaaa --bead sp-fix --reason flipped --actor gate"),
            "{argv}"
        );
    }

    #[test_id(t9xp7ub)]
    #[test]
    fn a_refusing_registry_is_an_error_naming_its_exit() {
        let dir = testkit::TempDir::new("gate-flip-refused");
        let tool = dir.path().join("test-registry");
        testkit::write_exe(&tool, "#!/bin/sh\necho busy\nexit 3\n");
        let e = registry_disable(
            tool.to_str().unwrap(),
            dir.path(),
            "test:t0aaaaa",
            "sp-fix",
            "r",
            "gate",
        )
        .unwrap_err();
        assert!(e.contains("exited 3") && e.contains("busy"), "{e}");
    }

    #[test_id(te8ihyp)]
    #[test]
    fn the_history_of_a_test_is_what_the_registry_prints_for_it() {
        let dir = testkit::TempDir::new("gate-flip-history");
        let tool = dir.path().join("test-registry");
        testkit::write_exe(&tool, "#!/bin/sh\necho \"$1 $2 $3: disabled by sp-old\"\n");
        let said = registry_history(tool.to_str().unwrap(), dir.path(), "test:t0aaaaa").unwrap();
        assert_eq!(
            said.trim(),
            "history --test test:t0aaaaa: disabled by sp-old"
        );
        testkit::write_exe(&tool, "#!/bin/sh\nexit 3\n");
        assert!(
            registry_history(tool.to_str().unwrap(), dir.path(), "test:t0aaaaa")
                .unwrap_err()
                .contains("exited 3")
        );
    }

    #[test_id(t5c8vkp)]
    #[test]
    fn a_fix_item_filed_from_a_gate_names_the_item_as_its_origin_and_a_round_flip_names_none() {
        let dir = testkit::TempDir::new("gate-flip-fix-origin");
        let toml = spira_config::process::fixture_toml(dir.path(), &[]);
        let _env = testkit::env(&[
            ("SPIRA_TOML", Some(&toml.to_string_lossy())),
            ("SPIRA_RELEASE", Some(&dir.path().to_string_lossy())),
            (
                "SPIRA_HOME",
                Some(&testkit::manifest_dir().join("../spira").to_string_lossy()),
            ),
        ]);
        let args_of = |from: Option<&str>| {
            let seen = std::cell::RefCell::new(Vec::new());
            let run = |c: &mut Bounded| {
                *seen.borrow_mut() = c
                    .get_args()
                    .map(|a| a.to_string_lossy().into_owned())
                    .collect::<Vec<String>>();
                Ok(Output {
                    status: std::os::unix::process::ExitStatusExt::from_raw(0),
                    stdout: br#"{"id":"sp-fix"}"#.to_vec(),
                    stderr: vec![],
                })
            };
            spira_config::process::with_fresh(|| match from {
                Some(b) => file_fix_from_via(&run, dir.path(), "r", "t", "b", b),
                None => file_fix_via(&run, dir.path(), "r", "t", "b"),
            })
            .unwrap()
            .unwrap();
            seen.into_inner()
        };
        let from = args_of(Some("sp-g1"));
        let at = from.iter().position(|a| a == "--came-from").expect("named");
        assert_eq!(from[at + 1], "sp-g1");
        assert!(!args_of(None).contains(&"--came-from".to_string()));
    }

    #[test_id(tm82gob)]
    #[test]
    fn a_flipped_tests_fix_item_is_filed_for_the_builder_with_its_body_file() {
        let dir = testkit::TempDir::new("gate-flip-fix-persona");
        let toml = spira_config::process::fixture_toml(dir.path(), &[]);
        let _env = testkit::env(&[
            ("SPIRA_TOML", Some(&toml.to_string_lossy())),
            ("SPIRA_RELEASE", Some(&dir.path().to_string_lossy())),
            (
                "SPIRA_HOME",
                Some(&testkit::manifest_dir().join("../spira").to_string_lossy()),
            ),
        ]);
        let seen = std::cell::RefCell::new(None);
        let id = spira_config::process::with_fresh(|| {
            file_fix_via(
                &|c| {
                    let args: Vec<String> = c
                        .get_args()
                        .map(|a| a.to_string_lossy().into_owned())
                        .collect();
                    let at = args.iter().position(|a| a == "--body-file").unwrap();
                    *seen.borrow_mut() =
                        Some((args.clone(), fs::read_to_string(&args[at + 1]).unwrap()));
                    Ok(Output {
                        status: std::os::unix::process::ExitStatusExt::from_raw(0),
                        stdout: br#"{"id":"sp-fix"}"#.to_vec(),
                        stderr: vec![],
                    })
                },
                dir.path(),
                "r",
                "r: test:t0aaaaa flipped",
                "x\n\n## Build\n\nFind it.\n",
            )
        })
        .unwrap()
        .unwrap();
        assert_eq!(id, "sp-fix");
        let (args, body) = seen.into_inner().unwrap();
        let at = args.iter().position(|a| a == "--for").unwrap();
        assert_eq!(args[at + 1], "builder", "{args:?}");
        assert!(body.contains("## Build\n\nFind"), "{body}");
        assert!(body.ends_with("\n\nRetires: none\n"), "{body}");
    }
}
