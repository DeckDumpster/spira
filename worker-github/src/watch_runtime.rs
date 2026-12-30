//! The GitHub program's `watch.runtime` requests: the registry's pin files through git and the
//! upstream support tables through curl, the bump filed in the store, the metrics pushed and the
//! `cannot check` log line appended.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use deciders::watch_runtime::runtime_watch::urls::*;
use deciders::watch_runtime::upgrade::{Kind, CURRENT, DECLARATION, MOVES};
use deciders::watch_runtime::{
    needles, runtime_watch, Bump, Metrics, NodeTexts, Repo, Snapshot, COMPONENT, FILE_BUMP,
    FILE_DEADLINE_MS, METRICS,
};
use spira_store::lc_call::LcClient;

// batch-job: an upstream download, not a store read (runtime-watch's own fetch carried the same mark)
const CURL_DEADLINE: Duration = Duration::from_secs(30);
/// A local git read: the 5 s call cap runtime-watch's `bounded("git")` held it to.
const GIT_DEADLINE: Duration = Duration::from_secs(5);

/// One child: the git and curl class stay processes (W1), run through the `Proc` port.
fn child(
    proc: &dyn runtime::ports::Proc,
    prog: &str,
    args: &[&str],
    deadline: Duration,
) -> Result<String, String> {
    answer_of(prog, run_child(proc, prog, args, deadline)?)
}

fn run_child(
    proc: &dyn runtime::ports::Proc,
    prog: &str,
    args: &[&str],
    deadline: Duration,
) -> Result<runtime::ports::ProcOutput, String> {
    proc.run(&runtime::ports::ProcSpec {
        prog: prog.into(),
        args: args.iter().map(|a| a.to_string()).collect(),
        stdin: vec![],
        deadline,
    })
}

fn answer_of(prog: &str, out: runtime::ports::ProcOutput) -> Result<String, String> {
    if out.code == Some(0) {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(format!(
            "{prog} exited {:?}: {}",
            out.code,
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

/// An upstream document, read with curl.
fn fetch(proc: &dyn runtime::ports::Proc, url: &str) -> Result<String, String> {
    child(
        proc,
        "curl",
        &[
            "--fail",
            "--silent",
            "--show-error",
            "--location",
            "--max-time",
            "25",
            url,
        ],
        CURL_DEADLINE,
    )
    .map_err(|e| format!("cannot fetch {url}: {e}"))
}

fn git(proc: &dyn runtime::ports::Proc, path: &str, args: &[&str]) -> Result<String, String> {
    child(proc, "git", &[&["-C", path], args].concat(), GIT_DEADLINE)
}

/// The files at `ref_` naming `needle`. `git grep` exits 1 when none does, and exits 0 or 1
/// over an object it could not read, saying so only on stderr.
fn naming(
    proc: &dyn runtime::ports::Proc,
    path: &str,
    ref_: &str,
    needle: &str,
) -> Result<Vec<String>, String> {
    let out = run_child(
        proc,
        "git",
        &["-C", path, "grep", "-l", "-F", "-e", needle, ref_],
        GIT_DEADLINE,
    )?;
    let said = String::from_utf8_lossy(&out.stderr);
    if said
        .lines()
        .any(|l| l.starts_with("error:") || l.starts_with("fatal:"))
    {
        return Err(format!("git exited {:?}: {}", out.code, said.trim()));
    }
    if out.code == Some(1) && said.is_empty() {
        return Ok(vec![]);
    }
    let prefix = format!("{ref_}:");
    Ok(answer_of("git", out)?
        .lines()
        .map(|l| l.strip_prefix(&prefix).unwrap_or(l).to_string())
        .collect())
}

/// The text of `file` at `ref_`, `None` when the ref has no such file.
fn at_ref(
    proc: &dyn runtime::ports::Proc,
    path: &str,
    ref_: &str,
    file: &str,
) -> Result<Option<String>, String> {
    if git(proc, path, &["ls-tree", "--name-only", ref_, "--", file])?
        .trim()
        .is_empty()
    {
        return Ok(None);
    }
    git(proc, path, &["show", &format!("{ref_}:{file}")]).map(Some)
}

/// The command `text` declares for the `packages` upgrade; an unreadable or blank one is none.
fn packages_command(text: &str) -> Option<String> {
    let table: toml::Table = text.parse().ok()?;
    let command = table.get(Kind::Packages.name())?.as_str()?.trim();
    (!command.is_empty()).then(|| command.to_string())
}

/// The probe: the registry's repos, each pin file at the base ref, the files naming each pin, the
/// declared upgrade command and the four upstream documents.
pub fn observe(
    registry: &spira_config::repos::Registry,
    proc: &dyn runtime::ports::Proc,
) -> Result<String, String> {
    let fetch = |url: &str| fetch(proc, url);
    use spira_config::repos::Column;
    let mut repos = vec![];
    for name in registry.all() {
        let (Some(path), Some(ref_)) = (
            registry.root(&name).filter(|p| !p.is_empty()),
            registry
                .field(&name, Column::Base)
                .filter(|r| !r.is_empty()),
        ) else {
            continue;
        };
        let mut files = BTreeMap::new();
        for f in runtime_watch::PIN_FILES {
            files.insert(f.to_string(), at_ref(proc, &path, &ref_, f)?);
        }
        let packages = at_ref(proc, &path, &ref_, DECLARATION)?
            .as_deref()
            .and_then(packages_command);
        let mut repo = Repo {
            name: name.clone(),
            path: path.clone(),
            ref_: ref_.clone(),
            files,
            naming: BTreeMap::new(),
            packages,
        };
        for needle in needles(&repo) {
            let hits = naming(proc, &path, &ref_, &needle)
                .map_err(|e| format!("{name}: git grep {needle:?} at {ref_}: {e}"))?;
            repo.naming.insert(needle, hits);
        }
        repos.push(repo);
    }
    let node = fetch(NODE_SCHEDULE_URL).and_then(|schedule| {
        fetch(NODE_INDEX_URL)
            .map(|index| serde_json::to_string(&NodeTexts { schedule, index }).unwrap_or_default())
    });
    let snap = Snapshot {
        repos,
        rust: fetch(RUST_URL),
        node,
        python: fetch(PYTHON_URL),
    };
    serde_json::to_string(&snap).map_err(|e| e.to_string())
}

const NIX_DEADLINE: Duration = Duration::from_secs(280);

/// Whether `nix flake update` would move an input of `repo`: its flake at the base ref is
/// extracted to a scratch directory and updated there, so the repository is never touched.
pub fn nix_check(
    registry: &spira_config::repos::Registry,
    proc: &dyn runtime::ports::Proc,
    run_dir: &Path,
    repo: &str,
) -> Result<String, String> {
    use spira_config::repos::Column;
    let (Some(path), Some(ref_)) = (
        registry.root(repo).filter(|p| !p.is_empty()),
        registry.field(repo, Column::Base).filter(|r| !r.is_empty()),
    ) else {
        return Err(format!("{repo} is not in the registry"));
    };
    let scratch = run_dir.join(format!("nix-check-{repo}"));
    let _ = std::fs::remove_dir_all(&scratch);
    std::fs::create_dir_all(&scratch).map_err(|e| e.to_string())?;
    let said = nix_moves(proc, &path, &ref_, &scratch);
    let _ = std::fs::remove_dir_all(&scratch);
    said.map(|moves| if moves { MOVES } else { CURRENT }.to_string())
}

fn nix_moves(
    proc: &dyn runtime::ports::Proc,
    path: &str,
    ref_: &str,
    scratch: &Path,
) -> Result<bool, String> {
    let (tar, dir) = (scratch.join("flake.tar"), scratch.join("flake"));
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let (tar_s, dir_s) = (tar.to_string_lossy(), dir.to_string_lossy());
    git(
        proc,
        path,
        &["archive", "-o", &tar_s, ref_, "flake.nix", "flake.lock"],
    )?;
    child(proc, "tar", &["-xf", &tar_s, "-C", &dir_s], GIT_DEADLINE)?;
    let before = std::fs::read(dir.join("flake.lock")).map_err(|e| e.to_string())?;
    child(
        proc,
        "nix",
        &["flake", "update", "--flake", &dir_s],
        NIX_DEADLINE,
    )?;
    let after = std::fs::read(dir.join("flake.lock")).map_err(|e| e.to_string())?;
    Ok(before != after)
}

/// The filing: the store's `work - file` (the body as the request body), then the label; the
/// answer is the bead id, which the ledger records.
pub fn file_bump(lc_socket: &Path, input: &str) -> Result<String, String> {
    let b: Bump = serde_json::from_str(input).map_err(|e| format!("{FILE_BUMP}: {e}"))?;
    let lc = LcClient::socket(lc_socket).within(Duration::from_millis(FILE_DEADLINE_MS));
    let out = lc
        .call_stdin(
            &[
                "work",
                "-",
                "file",
                &b.title,
                "--for",
                &b.persona,
                "--repo",
                &b.repo,
                "--body-file",
                "-",
                "--actor",
                COMPONENT,
            ],
            &b.body,
        )
        .map_err(|e| format!("work file {:?}: {e}", b.title))?;
    if out.code != 0 {
        return Err(format!("work file {:?}: {}", b.title, out.why()));
    }
    let id = out
        .out
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .ok_or("work file printed no id")?
        .to_string();
    let _ = lc.call(&[
        "content",
        "update",
        &id,
        "--add-label",
        if b.kind.is_empty() {
            runtime_watch::LABEL
        } else {
            deciders::watch_runtime::upgrade::LABEL
        },
    ]);
    Ok(id)
}

/// `spira_runtime_watch_cannot_check` (gauge) and `spira_runtime_bumps_filed` (count), and `spira_runtime_bumps_refused`.
pub fn metrics(endpoint: Option<&str>, input: &str) -> Result<String, String> {
    use spira_otel::metrics::{MetricsSink, Point};
    let m: Metrics = serde_json::from_str(input).map_err(|e| format!("{METRICS}: {e}"))?;
    let sink = MetricsSink::for_component(endpoint, COMPONENT);
    sink.push(
        &[Point::Gauge {
            name: "spira_runtime_watch_cannot_check",
            value: m.cannot_check as f64,
        }],
        &[],
    );
    sink.push(
        &[Point::Count {
            name: "spira_runtime_bumps_filed",
            value: m.filed,
        }],
        &[],
    );
    sink.push(
        &[Point::Count {
            name: "spira_runtime_bumps_refused",
            value: m.refused,
        }],
        &[],
    );
    Ok(format!(
        "{} cannot check, {} filed, {} refused",
        m.cannot_check, m.filed, m.refused
    ))
}

/// A `cannot check` line appended to `run/runtime-watch.log`, the `runtime-watch|log` row.
pub fn log(run_dir: &Path, line: &str) -> Result<String, String> {
    use std::io::Write;
    let path = run_dir.join("runtime-watch.log");
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    writeln!(f, "{line}").map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(path.display().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(t3nugpl)]
    #[test]
    fn a_filing_with_unreadable_input_is_refused_before_the_store_is_reached() {
        let err = file_bump(Path::new("no-store.sock"), "{").unwrap_err();
        assert!(err.starts_with(FILE_BUMP), "{err}");
    }

    #[test_id(t2lbbd7)]
    #[test]
    fn the_packages_command_is_what_the_declaration_names_and_a_blank_or_unreadable_one_is_none() {
        assert_eq!(
            packages_command("packages = \"make refresh\"\n").as_deref(),
            Some("make refresh")
        );
        for none in [
            "",
            "packages = \" \"",
            "other = \"make\"",
            "packages = 1",
            "packages =",
        ] {
            assert_eq!(packages_command(none), None, "{none:?}");
        }
    }

    #[test_id(t8p0mct)]
    #[test]
    fn metrics_with_unreadable_input_are_refused_and_pushed_to_no_endpoint_when_none_is_set() {
        let err = metrics(None, "{").unwrap_err();
        assert!(err.starts_with(METRICS), "{err}");
        assert_eq!(
            metrics(None, r#"{"cannot_check":2,"filed":1,"refused":3}"#).unwrap(),
            "2 cannot check, 1 filed, 3 refused"
        );
    }

    #[test_id(tqfgk3e)]
    #[test]
    fn the_log_line_is_appended_under_the_run_directory_one_to_a_line() {
        let run = testkit::TempDir::new("runtime-watch-log");
        let path = log(run.path(), "cannot check rust").unwrap();
        log(run.path(), "cannot check node").unwrap();
        assert_eq!(
            std::fs::read_to_string(path).unwrap(),
            "cannot check rust\ncannot check node\n"
        );
    }
}
