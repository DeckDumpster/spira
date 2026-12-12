//! The registry write and fix-bead filing for a flipped test, shared by the round and the gate.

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
    let out = Bounded::output(
        spira_config::bounded::bounded_for(bin, FILE_DEADLINE)
            .args(["history", "--test", test])
            .env(crate::real::HOME_ENV, home)
            .stdin(Stdio::null()),
    )
    .map_err(|e| format!("{bin} history: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "{bin} history --test {test} exited {}: {}",
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The metadata key a fix item records the test it fixes under.
pub const FLIP_TEST_KEY: &str = "flip_test";

/// The typed records that say which item is a flipped test's open fix item.
pub trait FixRecords {
    /// `test-registry history` of `test`: one JSON row a line, oldest first.
    fn history(&self, test: &str) -> Result<String, String>;
    /// The unclosed items of `repo` that record `test` as the test they fix.
    fn filed_for(&self, repo: &str, test: &str) -> Result<Vec<String>, String>;
    /// `(id, lifecycle state)` of each of `ids` the machine has a row for.
    fn states(&self, ids: &[String]) -> Result<Vec<(String, String)>, String>;
    /// Records on item `id` that it fixes `test`.
    fn record(&self, id: &str, test: &str) -> Result<(), String>;
}

/// Records holding nothing: every flip files.
pub struct NoRecords;

impl FixRecords for NoRecords {
    fn history(&self, _: &str) -> Result<String, String> {
        Ok(String::new())
    }
    fn filed_for(&self, _: &str, _: &str) -> Result<Vec<String>, String> {
        Ok(vec![])
    }
    fn states(&self, _: &[String]) -> Result<Vec<(String, String)>, String> {
        Ok(vec![])
    }
    fn record(&self, _: &str, _: &str) -> Result<(), String> {
        Ok(())
    }
}

/// The bead named by the latest registry row that names one.
fn latest_row_bead(history: &str) -> Result<Option<String>, String> {
    let mut latest = None;
    for line in history.lines().filter(|l| !l.trim().is_empty()) {
        let row: serde_json::Value = serde_json::from_str(line)
            .map_err(|e| format!("unparsed registry history row {line:?}: {e}"))?;
        if let Some(bead) = row["bead"].as_str().filter(|b| !b.is_empty()) {
            latest = Some(bead.to_string());
        }
    }
    Ok(latest)
}

/// The open item among the latest registry row's bead and those filed for `test`.
fn open_item(records: &dyn FixRecords, repo: &str, test: &str) -> Result<Option<String>, String> {
    let mut ids: Vec<String> = latest_row_bead(&records.history(test)?)?
        .into_iter()
        .collect();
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

/// The fix item of the flipped `test`: its open one, else the one `file` files now, which then
/// records the test. An unreadable record files nothing.
pub fn fix_item(
    records: &dyn FixRecords,
    repo: &str,
    test: &str,
    file: &mut dyn FnMut() -> Result<String, String>,
) -> Result<String, String> {
    let key = flip_test_id(test).unwrap_or_else(|| test.to_string());
    let open = open_item(records, repo, &key)
        .map_err(|e| format!("whether {test} has an open fix item cannot be told: {e}"))?;
    if let Some(id) = open {
        return Ok(id);
    }
    let id = file()?;
    records.record(&id, &key).map_err(|e| {
        format!("fix item {id} was filed, but the test it fixes was not recorded on it: {e}")
    })?;
    Ok(id)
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
    fn history(&self, test: &str) -> Result<String, String> {
        let bin = spira_config::release_env::tool("test-registry")?;
        registry_history(&bin, &self.home, test)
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

    fn record(&self, id: &str, test: &str) -> Result<(), String> {
        let field = format!("{FLIP_TEST_KEY}={test}");
        self.call(&["content", "update", id, "--set-metadata", &field])
            .map(|_| ())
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
pub(crate) mod fake {
    use super::FixRecords;
    use std::cell::{Cell, RefCell};

    /// Records in memory: `rows` is the registry history, `items` is `(id, test, state)`.
    #[derive(Default)]
    pub(crate) struct Records {
        pub rows: RefCell<Vec<(String, String)>>,
        pub items: RefCell<Vec<(String, String, String)>>,
        pub history_down: Cell<bool>,
        pub states_down: Cell<bool>,
    }

    impl Records {
        pub(crate) fn item(&self, id: &str, test: &str, state: &str) {
            let row = (id.into(), test.into(), state.into());
            self.items.borrow_mut().push(row);
        }
    }

    impl FixRecords for &Records {
        fn history(&self, test: &str) -> Result<String, String> {
            if self.history_down.get() {
                return Err("registry busy".into());
            }
            Ok(self
                .rows
                .borrow()
                .iter()
                .filter(|(t, _)| t == test)
                .map(|(t, b)| format!("{{\"test\":\"{t}\",\"bead\":\"{b}\"}}\n"))
                .collect())
        }
        fn filed_for(&self, _: &str, test: &str) -> Result<Vec<String>, String> {
            Ok(self
                .items
                .borrow()
                .iter()
                .filter(|i| i.1 == test)
                .map(|i| i.0.clone())
                .collect())
        }
        fn states(&self, ids: &[String]) -> Result<Vec<(String, String)>, String> {
            if self.states_down.get() {
                return Err("store down".into());
            }
            Ok(self
                .items
                .borrow()
                .iter()
                .filter(|i| ids.contains(&i.0))
                .map(|i| (i.0.clone(), i.2.clone()))
                .collect())
        }
        fn record(&self, id: &str, test: &str) -> Result<(), String> {
            self.item(id, test, "READY");
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::Records;
    use super::*;
    use std::sync::{Arc, Mutex};

    fn flip(r: &Records, test: &str) -> (Result<String, String>, usize) {
        let mut filed = 0;
        let id = fix_item(&r, "spira", test, &mut || {
            filed += 1;
            Ok("sp-new".into())
        });
        (id, filed)
    }

    #[test_id(tk3mxlv)]
    #[test]
    fn the_latest_registry_rows_open_bead_is_the_fix_item_and_nothing_is_filed() {
        let r = Records::default();
        for (bead, state) in [("sp-old", "READY"), ("sp-hand", "WORKING")] {
            r.rows
                .borrow_mut()
                .push(("test:t0aaaaa".into(), bead.into()));
            r.item(bead, "", state);
        }
        assert_eq!(flip(&r, "a::t0aaaaa"), (Ok("sp-hand".into()), 0));
    }

    #[test_id(txzbrx2)]
    #[test]
    fn a_landed_or_unknown_fix_item_is_replaced_and_later_flips_share_the_new_one() {
        let r = Records::default();
        r.rows
            .borrow_mut()
            .push(("test:t0aaaaa".into(), "sp-gone".into()));
        r.item("sp-done", "test:t0aaaaa", "LANDED");
        assert_eq!(flip(&r, "test:t0aaaaa"), (Ok("sp-new".into()), 1));
        assert_eq!(flip(&r, "test:t0aaaaa"), (Ok("sp-new".into()), 0));
    }

    #[test_id(txxz4sr)]
    #[test]
    fn an_unreadable_record_files_nothing_and_names_the_test() {
        let history = Records::default();
        history.history_down.set(true);
        let states = Records::default();
        states.states_down.set(true);
        states.item("sp-a", "t::x", "READY");
        let strange = Records::default();
        strange.item("sp-a", "t::x", "PUZZLED");
        for r in [history, states, strange] {
            let (id, filed) = flip(&r, "t::x");
            assert!(id.unwrap_err().contains("t::x"));
            assert_eq!(filed, 0);
        }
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
    fn the_stores_are_asked_for_items_by_typed_field_and_told_the_test() {
        let seen = Arc::new(Lc(Mutex::new(vec![])));
        let r = StoreRecords::over(PathBuf::new(), LcClient::over(seen.clone(), false));
        assert_eq!(r.filed_for("spira", "test:t0aaaaa").unwrap(), ["sp-a"]);
        r.record("sp-a", "test:t0aaaaa").unwrap();
        assert_eq!(
            *seen.0.lock().unwrap(),
            [
                "content list --label repo:spira --metadata-field flip_test=test:t0aaaaa --limit 0 --brief --json",
                "content update sp-a --set-metadata flip_test=test:t0aaaaa",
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
    }
}
