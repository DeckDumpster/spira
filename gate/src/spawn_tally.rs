//! `gate spawn-tally --tree <dir> --base <rev>`: library code spira-runtime links starts no
//! program past the starts tally. The ban is clippy's type-resolved `disallowed_methods`, under
//! a config of its own (`gate/spawn-tally/clippy.toml`) so binaries, tests and unlinked crates
//! are not judged.

use crate::compose::{self, Member};
use serde_json::Value;
use spira_config::bounded::Counted as _;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead as _, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub const FENCE: &str = "spawn-tally";

/// The crate whose normal-dependency closure is judged.
const ROOT: &str = "spira-runtime";
pub(crate) const CONF_DIR: &str = "gate/spawn-tally";
/// Its own build directory under the caller's: sharing one, this run and an all-lints clippy
/// rewrite each other's units, each having the other's `CLIPPY_ARGS`.
pub(crate) const TARGET: &str = "spawn-tally";
const LINT: &str = "clippy::disallowed_methods";
/// What a builder is told of the rule, and where it is judged.
pub const RULE: &str =
    "library code that spira-runtime links starts no program past the starts tally";
pub const JUDGED_BY: &str = "judged by the gate and the round, not by `work checks`";
pub const EXITS: &str = "a program started here is not counted — start it with .counted() (ports::Counted), ports::SysProc or spira_config::bounded, or mark a deliberate exception #[allow(clippy::disallowed_methods)] with its reason";

#[derive(Debug, Default)]
pub struct Workspace {
    members: Vec<Member>,
    closure: BTreeSet<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Plan {
    /// Nothing the diff touches is judged: the fence line to print.
    Skip(String),
    Check(Vec<String>),
}

/// The exit status and what to print.
#[derive(Debug, PartialEq, Eq)]
pub struct Verdict {
    pub rc: i32,
    pub lines: Vec<String>,
}

/// Reads `cargo metadata --format-version 1`.
pub fn workspace(metadata: &str) -> Result<Workspace, String> {
    let members = compose::parse_metadata(metadata)?;
    let doc: Value =
        serde_json::from_str(metadata).map_err(|e| format!("cargo metadata is not JSON: {e}"))?;
    let list = |v: &Value| v.as_array().cloned().unwrap_or_default();
    let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
    let ids: BTreeSet<String> = list(&doc["workspace_members"]).iter().map(text).collect();
    let names: BTreeMap<String, String> = list(&doc["packages"])
        .iter()
        .map(|p| (text(&p["id"]), text(&p["name"])))
        .filter(|(id, _)| ids.contains(id))
        .collect();
    let start = names
        .iter()
        .find(|(_, n)| *n == ROOT)
        .map(|(id, _)| id.clone());
    let start = start.ok_or_else(|| {
        format!("cargo metadata names no workspace member {ROOT}, so there is no closure to judge")
    })?;
    let links: BTreeMap<String, Vec<String>> = list(&doc["resolve"]["nodes"])
        .iter()
        .map(|n| {
            let normal = list(&n["deps"])
                .iter()
                .filter(|d| list(&d["dep_kinds"]).iter().any(|k| k["kind"].is_null()))
                .map(|d| text(&d["pkg"]))
                .collect();
            (text(&n["id"]), normal)
        })
        .collect();
    let (mut seen, mut next) = (BTreeSet::new(), vec![start]);
    while let Some(id) = next.pop() {
        let deps = links
            .get(&id)
            .ok_or_else(|| format!("cargo metadata resolves no dependencies for {id}"))?;
        if seen.insert(id) {
            next.extend(deps.iter().cloned());
        }
    }
    let closure = seen
        .iter()
        .filter_map(|id| names.get(id).cloned())
        .collect();
    Ok(Workspace { members, closure })
}

pub fn plan(ws: &Workspace, changed: &[String]) -> Plan {
    // A newly linked crate is new library code, and only a manifest or the lockfile links one.
    let relinked = changed
        .iter()
        .any(|p| matches!(p.rsplit('/').next(), Some("Cargo.toml" | "Cargo.lock")));
    let scope: BTreeSet<&str> = match relinked {
        true => ws.closure.iter().map(String::as_str).collect(),
        false => changed
            .iter()
            .filter_map(|p| compose::owner(p, &ws.members))
            .map(|m| m.name.as_str())
            .filter(|n| ws.closure.contains(*n))
            .collect(),
    };
    match (scope.is_empty(), changed.len()) {
        (false, _) => Plan::Check(scope.into_iter().map(String::from).collect()),
        // An empty diff git answered for: the tree is the base's, and the gate refuses `checked 0`.
        (true, 0) => Plan::Skip(format!("fence: {FENCE} checked 1 tree")),
        (true, n) => Plan::Skip(format!("fence: {FENCE} checked {n} changed-files")),
    }
}

/// Reads a `--message-format=json` clippy run over `crates` crates.
pub fn judge(rc: Option<i32>, stdout: &str, stderr: &str, crates: usize) -> Verdict {
    let mut findings = BTreeSet::new();
    let mut errors = Vec::new();
    let mut artifacts = 0;
    for m in stdout
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
    {
        match m["reason"].as_str() {
            Some("compiler-artifact") => artifacts += 1,
            Some("compiler-message") => {
                let m = &m["message"];
                if m["code"]["code"].as_str() == Some(LINT) {
                    let span = m["spans"]
                        .as_array()
                        .and_then(|s| s.iter().find(|s| s["is_primary"] == true));
                    match span {
                        Some(s) => findings.insert((
                            s["file_name"].as_str().unwrap_or("?").to_string(),
                            s["line_start"].as_u64().unwrap_or(0),
                        )),
                        None => findings.insert(("?".to_string(), 0)),
                    };
                } else if m["level"].as_str().is_some_and(|l| l.starts_with("error")) {
                    errors.push(
                        m["rendered"]
                            .as_str()
                            .or(m["message"].as_str())
                            .unwrap_or_default()
                            .trim_end()
                            .to_string(),
                    );
                }
            }
            _ => {}
        }
    }
    if !findings.is_empty() {
        return Verdict {
            rc: 1,
            lines: findings
                .iter()
                .map(|(file, line)| format!("{file}:{line}: {EXITS}"))
                .collect(),
        };
    }
    if rc == Some(0) {
        return Verdict {
            rc: 0,
            lines: vec![format!("fence: {FENCE} checked {crates} crates")],
        };
    }
    // The same split as spira/build-fence.sh: a failure after crates compiled, with no compiler
    // error at all, did not judge the tree.
    let unjudged = errors.is_empty() && artifacts > 0;
    let mut lines = vec![format!(
        "gate {FENCE}: cargo clippy failed ({})",
        rc.map_or("killed".to_string(), |c| format!("rc={c}"))
    )];
    lines.append(&mut errors);
    lines.extend(crate::rebuilt::quiet(stderr).lines().map(String::from));
    Verdict {
        rc: if unjudged {
            crate::engine::NOVERDICT
        } else {
            1
        },
        lines,
    }
}

/// The paths `<base>...HEAD` changes; a move names both its ends.
fn changed(tree: &Path, base: &str) -> Result<Vec<String>, String> {
    let range = format!("{base}...HEAD");
    // batch-job: one tree diff, under full gate load
    let out = spira_config::bounded::bounded_for("git", "60")
        .arg("-C")
        .arg(tree)
        .args([
            "diff",
            "--name-only",
            "--no-renames",
            "--relative",
            "-z",
            range.as_str(),
            "--",
        ])
        .output()
        .map_err(|e| format!("git diff {range}: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git diff {range}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .split('\0')
        .filter(|p| !p.is_empty())
        .map(String::from)
        .collect())
}

/// With no file here clippy walks up to the workspace's own, which bans no start: a pass that
/// checked nothing.
fn conf_dir(tree: &Path) -> Result<PathBuf, String> {
    let conf = tree
        .join(CONF_DIR)
        .canonicalize()
        .map_err(|e| format!("{CONF_DIR}: {e}"))?;
    if !conf.join("clippy.toml").is_file() {
        return Err(format!(
            "{CONF_DIR}/clippy.toml is missing, so no start would be refused"
        ));
    }
    Ok(conf)
}

/// The fence's config at a path no tree or build directory is part of. Clippy's dep-info names
/// the file it read and `CLIPPY_CONF_DIR`, so a path inside either would recheck every linted
/// unit once the build directory is used from another tree or moved. Named by its content and
/// never rewritten.
fn stable_conf(conf: &Path, cargo_home: &Path) -> std::io::Result<PathBuf> {
    let wanted = std::fs::read(conf.join("clippy.toml"))?;
    let kept = cargo_home
        .join(spira_config::build_dir::KEPT_CLIPPY_CONF)
        .join(&crate::key::sha256_hex(&wanted)[..16]);
    let file = kept.join("clippy.toml");
    if !file.is_file() {
        std::fs::create_dir_all(&kept)?;
        let next = kept.join(format!("clippy.toml.{}", std::process::id()));
        std::fs::write(&next, &wanted)?;
        // Older than any unit: its content is in its name, so a new copy is no change.
        std::fs::File::options()
            .write(true)
            .open(&next)?
            .set_modified(std::time::UNIX_EPOCH)?;
        std::fs::rename(next, file)?;
    }
    kept.canonicalize()
}

/// Cargo's own home: `CARGO_HOME`, else `.cargo` in the user's home.
fn cargo_home() -> Option<PathBuf> {
    let set = |name| std::env::var_os(name).filter(|v| !v.is_empty());
    set("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| set("HOME").map(|h| Path::new(&h).join(".cargo")))
}

fn build_dir(tree: &Path, caller: Option<std::ffi::OsString>) -> PathBuf {
    tree.join(caller.map_or_else(|| PathBuf::from("target"), PathBuf::from))
}

fn clippy(tree: &Path, conf: &Path, target: &Path, scope: &[String]) -> Command {
    let mut cmd = Command::new("cargo");
    cmd.args(["clippy", "--locked", "--no-deps", "--lib"])
        .args(scope.iter().flat_map(|c| ["-p", c.as_str()]))
        .args([
            "--message-format=json",
            // Only a verbose cargo says why it rebuilt ([`crate::rebuilt`]).
            "--verbose",
            "--",
            "-A",
            "clippy::all",
            "-W",
            LINT,
        ])
        .env("CLIPPY_CONF_DIR", conf)
        .env("CARGO_TARGET_DIR", target)
        .current_dir(tree);
    cmd
}

/// `cmd`'s output, its compile status lines also printed as they arrive: the gate reads them to
/// keep the compile off the step's clock.
fn relayed(mut cmd: Command) -> std::io::Result<std::process::Output> {
    let mut child = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .counted()
        .spawn()?;
    let pipe = child.stderr.take().expect("stderr is piped");
    let said = std::thread::spawn(move || {
        let mut all = Vec::new();
        for line in BufReader::new(pipe).split(b'\n').map_while(Result::ok) {
            let text = String::from_utf8_lossy(&line);
            let verb = text.split_whitespace().next();
            if matches!(verb, Some("Compiling" | "Checking" | "Finished" | "error:")) {
                eprintln!("{text}");
            }
            all.extend(line);
            all.push(b'\n');
        }
        all
    });
    let mut out = child.wait_with_output()?;
    out.stderr = said.join().unwrap_or_default();
    Ok(out)
}

/// Judges the crates `<base>...HEAD` touches; with no base, every crate in the closure.
fn check(tree: &Path, base: Option<&str>) -> Result<Verdict, String> {
    // batch-job: cargo resolving the workspace under full gate load
    let meta = Command::new("cargo")
        .args(["metadata", "--format-version", "1", "--locked"])
        .current_dir(tree)
        .counted()
        .output()
        .map_err(|e| format!("cargo metadata: {e}"))?;
    if !meta.status.success() {
        return Err(format!(
            "cargo metadata --locked: {}",
            String::from_utf8_lossy(&meta.stderr).trim()
        ));
    }
    let ws = workspace(&String::from_utf8_lossy(&meta.stdout))?;
    let planned = match base {
        Some(base) => plan(&ws, &changed(tree, base)?),
        None => Plan::Check(ws.closure.iter().cloned().collect()),
    };
    let scope = match planned {
        Plan::Skip(line) => {
            return Ok(Verdict {
                rc: 0,
                lines: vec![line],
            })
        }
        Plan::Check(scope) => scope,
    };
    let conf = conf_dir(tree)?;
    // batch-job: cargo answering for its own subcommand
    let present = Command::new("cargo")
        .args(["clippy", "--version"])
        .current_dir(tree)
        .counted()
        .output()
        .map_err(|e| format!("cargo clippy --version: {e}"))?;
    if !present.status.success() {
        return Ok(no_clippy(&String::from_utf8_lossy(&present.stderr)));
    }
    eprintln!(
        "gate {FENCE}: cargo clippy --lib over {} crates",
        scope.len()
    );
    let callers = build_dir(tree, std::env::var_os("CARGO_TARGET_DIR"));
    let home = cargo_home().ok_or("neither CARGO_HOME nor HOME is set")?;
    let conf = stable_conf(&conf, &home)
        .map_err(|e| format!("{CONF_DIR} copied under {}: {e}", home.display()))?;
    let target = callers.join(TARGET);
    crate::units::forget_unlinted(&target, "spira-linted", &scope)
        .map_err(|e| format!("{}: {e}", target.display()))?;
    let began = std::time::Instant::now();
    // batch-job: a compile of the scoped crates
    let mut selected = scope.clone();
    compose::with_unifier(&mut selected, &ws.members);
    let run = relayed(clippy(tree, &conf, &target, &selected))
        .map_err(|e| format!("cargo clippy: {e}"))?;
    crate::units::record(&callers, &String::from_utf8_lossy(&run.stdout));
    let stderr = String::from_utf8_lossy(&run.stderr);
    let compiled = compile_line(began.elapsed().as_secs(), &stderr);
    let mut verdict = judge(
        run.status.code(),
        &String::from_utf8_lossy(&run.stdout),
        &stderr,
        scope.len(),
    );
    verdict.lines.insert(0, compiled);
    Ok(verdict)
}

/// What the gate reads to explain this step's compile in a kept build directory.
fn compile_line(secs: u64, stderr: &str) -> String {
    format!(
        "{} {FENCE} secs={secs} units={}",
        crate::rebuilt::MARK,
        crate::rebuilt::groups(stderr)
    )
}

/// A toolchain with no clippy judged nothing, and the branch is not what is at fault.
fn no_clippy(stderr: &str) -> Verdict {
    let said = format!("gate {FENCE}: cargo clippy does not run here — `rustup component add clippy` for this toolchain: {}", stderr.trim());
    Verdict {
        rc: crate::engine::NOVERDICT,
        lines: vec![said],
    }
}

pub fn main(args: &[String]) -> i32 {
    let (tree, base) = match args {
        [f1, tree, f2, base] if f1 == "--tree" && f2 == "--base" => (tree, Some(base.as_str())),
        [f1, tree, all] if f1 == "--tree" && all == "--all" => (tree, None),
        _ => {
            eprintln!("usage: gate {FENCE} --tree <dir> (--base <rev> | --all)");
            return 2;
        }
    };
    let verdict = check(Path::new(tree), base).unwrap_or_else(|e| Verdict {
        rc: 1,
        lines: vec![format!("gate {FENCE}: {e}")],
    });
    for line in &verdict.lines {
        match verdict.rc {
            0 => println!("{line}"),
            _ => eprintln!("{line}"),
        }
    }
    verdict.rc
}

#[cfg(test)]
mod tests {
    use super::*;

    fn metadata() -> String {
        let workspace_root = "/ws"; // not a path: cargo metadata's JSON, never opened
        let package = |name: &str| serde_json::json!({"id": format!("id-{name}"), "name": name, "manifest_path": format!("{workspace_root}/{name}/Cargo.toml")});
        let dep = |name: &str, kind: Option<&str>| serde_json::json!({"pkg": format!("id-{name}"), "dep_kinds": [{"kind": kind}]});
        let node = |name: &str, deps: Vec<serde_json::Value>| serde_json::json!({"id": format!("id-{name}"), "deps": deps});
        serde_json::json!({
            "workspace_root": workspace_root,
            "packages": (["spira-runtime", "a", "b", "c", "d"].map(package)),
            "workspace_members": ["id-spira-runtime", "id-a", "id-b", "id-c", "id-d"],
            "resolve": {"nodes": [
                node("spira-runtime", vec![dep("a", None), dep("c", Some("dev"))]),
                node("a", vec![dep("b", None)]),
                node("b", vec![]),
                node("c", vec![]),
                node("d", vec![]),
            ]},
        })
        .to_string()
    }

    fn changed(paths: &[&str]) -> Plan {
        plan(
            &workspace(&metadata()).unwrap(),
            &paths.iter().map(|p| p.to_string()).collect::<Vec<_>>(),
        )
    }

    fn check(names: &[&str]) -> Plan {
        Plan::Check(names.iter().map(|n| n.to_string()).collect())
    }

    #[test_id(t0oz4op)]
    #[test]
    fn the_closure_is_the_runtime_and_what_it_links_without_dev_dependencies() {
        let ws = workspace(&metadata()).unwrap();
        assert_eq!(
            ws.closure.iter().map(String::as_str).collect::<Vec<_>>(),
            ["a", "b", "spira-runtime"]
        );
    }

    #[test_id(t7pvsfc)]
    #[test]
    fn a_change_in_a_linked_crate_checks_that_crate_alone() {
        assert_eq!(changed(&["b/src/x.rs"]), check(&["b"]));
    }

    #[test_id(t1aa4xh)]
    #[test]
    fn a_change_in_an_unlinked_crate_checks_nothing_and_still_proves_it_looked() {
        assert_eq!(
            changed(&["d/src/x.rs", "c/src/y.rs", "README.md"]),
            Plan::Skip("fence: spawn-tally checked 3 changed-files".into())
        );
        assert_eq!(
            changed(&[]),
            Plan::Skip("fence: spawn-tally checked 1 tree".into())
        );
    }

    #[test_id(tt62sa2)]
    #[test]
    fn a_changed_manifest_or_lockfile_checks_the_whole_closure() {
        for path in ["a/Cargo.toml", "d/Cargo.toml", "Cargo.lock", "Cargo.toml"] {
            assert_eq!(
                changed(&[path]),
                check(&["a", "b", "spira-runtime"]),
                "{path}"
            );
        }
    }

    #[test_id(tp4fxmd)]
    #[test]
    fn metadata_naming_no_runtime_is_refused() {
        let e = workspace(&metadata().replace("spira-runtime\"", "renamed\"")).unwrap_err();
        assert!(e.contains("spira-runtime"), "{e}");
    }

    fn message(level: &str, code: Option<&str>, file: &str, line: u64, text: &str) -> String {
        serde_json::json!({"reason": "compiler-message", "message": {
            "level": level,
            "code": code.map(|c| serde_json::json!({"code": c})),
            "message": text,
            "rendered": format!("{level}: {text}\n  --> {file}:{line}:5\n"),
            "spans": [{"file_name": "other.rs", "line_start": 1, "is_primary": false}, {"file_name": file, "line_start": line, "is_primary": true}],
        }})
        .to_string()
    }

    #[test_id(t8jur1s)]
    #[test]
    fn a_toolchain_without_clippy_is_no_verdict_naming_the_install() {
        let v = no_clippy("error: no such command: `clippy`\n");
        assert_eq!(v.rc, crate::engine::NOVERDICT);
        let said = v.lines.join("\n");
        assert!(
            said.contains("no such command") && said.contains("rustup component add clippy"),
            "{said}"
        );
    }

    #[test_id(tfymmva)]
    #[test]
    fn the_shipped_clippy_config_bans_all_three_std_starts() {
        let root = testkit::manifest_dir().join("..");
        let text = std::fs::read_to_string(conf_dir(&root).unwrap().join("clippy.toml")).unwrap();
        let conf: toml::Table = text.parse().unwrap();
        let banned: BTreeSet<&str> = conf["disallowed-methods"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|m| m["path"].as_str())
            .collect();
        assert_eq!(
            banned,
            BTreeSet::from([
                "std::process::Command::output",
                "std::process::Command::spawn",
                "std::process::Command::status"
            ])
        );
    }

    #[test_id(trprb0e)]
    #[test]
    fn a_tree_without_the_fences_clippy_config_is_refused_not_passed() {
        let t = testkit::TempDir::new("spawn-tally-conf");
        assert!(conf_dir(t.path()).unwrap_err().contains(CONF_DIR));
        std::fs::create_dir_all(t.path().join(CONF_DIR)).unwrap();
        assert!(conf_dir(t.path())
            .unwrap_err()
            .contains("no start would be refused"));
    }

    #[test_id(tucx5p4)]
    #[test]
    fn clippy_judges_only_the_scoped_libraries_under_the_fences_own_config() {
        let cmd = clippy(
            Path::new("tree"),
            Path::new("conf"),
            Path::new("build"),
            &["a".into(), "b".into()],
        );
        let args: Vec<&str> = cmd.get_args().filter_map(|a| a.to_str()).collect();
        assert_eq!(args.join(" "), "clippy --locked --no-deps --lib -p a -p b --message-format=json --verbose -- -A clippy::all -W clippy::disallowed_methods");
        let env: Vec<_> = cmd.get_envs().collect();
        assert_eq!(
            env,
            [
                ("CARGO_TARGET_DIR".as_ref(), Some("build".as_ref())),
                ("CLIPPY_CONF_DIR".as_ref(), Some("conf".as_ref()))
            ]
        );
        assert_eq!(cmd.get_current_dir(), Some(Path::new("tree")));
    }

    const ARTIFACT: &str = r#"{"reason":"compiler-artifact"}"#;

    #[test_id(tgqqqnb)]
    #[test]
    fn an_uncounted_start_is_refused_naming_its_line_and_the_ways_out() {
        let stream = format!(
            "{ARTIFACT}\n{}\n",
            message(
                "warning",
                Some(LINT),
                "watchtower/src/lib.rs",
                41,
                "use of a disallowed method"
            )
        );
        let v = judge(Some(0), &stream, "", 1);
        assert_eq!(
            v,
            Verdict {
                rc: 1,
                lines: vec![format!("watchtower/src/lib.rs:41: {EXITS}")]
            }
        );
        for exit in [
            ".counted()",
            "ports::SysProc",
            "spira_config::bounded",
            "#[allow(clippy::disallowed_methods)]",
        ] {
            assert!(v.lines[0].contains(exit), "{exit}");
        }
    }

    #[test_id(t2cvwhr)]
    #[test]
    fn a_message_with_any_other_code_is_ignored_and_the_pass_counts_the_crates() {
        let stream = format!(
            "{}\n{}\n",
            message(
                "warning",
                Some("unused_variables"),
                "a/src/lib.rs",
                3,
                "unused"
            ),
            message("warning", None, "a/src/lib.rs", 4, "note")
        );
        assert_eq!(
            judge(Some(0), &stream, "", 4),
            Verdict {
                rc: 0,
                lines: vec!["fence: spawn-tally checked 4 crates".into()]
            }
        );
    }

    #[test_id(tz4kpis)]
    #[test]
    fn a_compile_error_with_no_finding_is_red_with_the_compilers_message() {
        let stream = format!(
            "{ARTIFACT}\n{}\n",
            message(
                "error",
                Some("E0425"),
                "a/src/lib.rs",
                9,
                "cannot find value `x`"
            )
        );
        let v = judge(Some(101), &stream, "error: could not compile `a`", 1);
        assert_eq!(v.rc, 1);
        let said = v.lines.join("\n");
        assert!(
            said.contains("cannot find value `x`")
                && said.contains("could not compile")
                && !said.contains("is not counted"),
            "{said}"
        );
    }

    #[test_id(tnfw8x6)]
    #[test]
    fn a_clippy_that_never_judged_the_tree_is_not_a_pass() {
        let refused = judge(Some(101), "", "error: there are multiple `x` packages", 1);
        assert_eq!(refused.rc, 1, "{refused:?}");
        assert!(refused.lines.join("\n").contains("multiple `x` packages"));
        assert_eq!(
            judge(Some(101), ARTIFACT, "sccache: died", 1).rc,
            75,
            "compiled, no compiler error: could not run"
        );
        assert_eq!(judge(None, "", "", 1).rc, 1, "killed before judging");
    }
}
