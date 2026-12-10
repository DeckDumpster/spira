//! `watch.runtime`'s row: its decision is the `watch.runtime` decider's, called on the decider
//! contract with the store's live beads read by the scheduler; here are the runners that read the
//! registry's checkouts through git and the upstream tables through curl, file the bump, push the
//! metrics and append the log.

use std::collections::BTreeMap;

use decider::Decider;
pub use deciders::watch_runtime::runtime_watch::urls::*;
pub use deciders::watch_runtime::*;
use runtime::event::{EventKind, Registration};
use spira_config::process::cfg;
use task_kernel::decide::{Decides, Wiring};

pub const KEYS: &[&str] = &["SPIRA_RUN"];
/// The least time between two ticks.
pub const CADENCE_MS: u64 = 6 * 3_600_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub run: String,
}

impl Config {
    pub fn pinned() -> Result<Config, String> {
        Ok(Config {
            run: cfg("SPIRA_RUN")?,
        })
    }
}

/// The decider on its own stream, refused when the runners' config does not resolve.
pub fn registration(config: Result<Config, String>) -> Registration {
    let decide = Decide::default();
    let asks = decide.declares().to_vec();
    let wiring = Wiring {
        stream: STREAM,
        wake: TICK,
        state: STATE,
        heard: "watch.runtime.heard",
        source: None,
    };
    Registration::new(NAME, Decides::new(decide, (), wiring))
        .with_refused(config.err())
        .with_facts(&asks)
        .with_rows(runtime::row_codec!(STREAM, STATE, ROW_PARTS))
}

pub fn boot() -> (&'static str, &'static str, EventKind) {
    ("watch.runtime/boot", STREAM, EventKind::new(TICK, ""))
}

const ROW_PARTS: &[runtime::rows::Part] = &[runtime::rows::Part::Map {
    name: "ledger",
    drop: &[],
}];

// batch-job: an upstream download, not a store read (runtime-watch's own fetch carried the same mark)
const CURL_DEADLINE: std::time::Duration = std::time::Duration::from_secs(30);
/// A local git read: the 5 s call cap runtime-watch's `bounded("git")` held it to.
const GIT_DEADLINE: std::time::Duration = std::time::Duration::from_secs(5);

/// One child: the git and curl class stay processes (W1), run through the `Proc` port.
fn child(
    proc: &dyn runtime::ports::Proc,
    prog: &str,
    args: &[&str],
    deadline: std::time::Duration,
) -> Result<String, String> {
    answer_of(prog, run_child(proc, prog, args, deadline)?)
}

fn run_child(
    proc: &dyn runtime::ports::Proc,
    prog: &str,
    args: &[&str],
    deadline: std::time::Duration,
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

/// The probe: the registry's repos, each pin file at the base ref, the files naming each pin and
/// the four upstream documents.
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
            let present = !git(proc, &path, &["ls-tree", "--name-only", &ref_, "--", f])?
                .trim()
                .is_empty();
            files.insert(
                f.to_string(),
                if present {
                    Some(git(proc, &path, &["show", &format!("{ref_}:{f}")])?)
                } else {
                    None
                },
            );
        }
        let mut repo = Repo {
            name: name.clone(),
            path: path.clone(),
            ref_: ref_.clone(),
            files,
            naming: BTreeMap::new(),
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

/// The filing: the store's `work - file` (the body as the request body), then the label; the
/// answer is the bead id, which the ledger records.
pub fn file_bump(input: &str) -> Result<String, String> {
    let b: Bump = serde_json::from_str(input).map_err(|e| format!("{FILE_BUMP}: {e}"))?;
    let lc = spira_store::lc_call::LcClient::configured()?
        .within(std::time::Duration::from_millis(FILE_DEADLINE_MS));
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
        runtime_watch::LABEL,
    ]);
    Ok(id)
}

/// `spira_runtime_watch_cannot_check` (gauge) and `spira_runtime_bumps_filed` (count).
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
    Ok(format!(
        "{} cannot check, {} filed",
        m.cannot_check, m.filed
    ))
}

/// A `cannot check` line appended to `run/runtime-watch.log`, the `runtime-watch|log` row.
pub fn log(cfg: &Config, line: &str) -> Result<String, String> {
    use std::io::Write;
    let path = std::path::Path::new(&cfg.run).join("runtime-watch.log");
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    writeln!(f, "{line}").map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(path.display().to_string())
}


// ---- the task's row ----

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

impl<S: task_kernel::Settings + 'static, E: crate::Host> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: task_kernel::Reads::Looks {
            wakes: &["lifecycle/"],
            looks: &["planning/", "readiness/"],
        },
        plane: runtime::Plane::Work,
        signal: &[],
        boot,
        cadence_ms: |_| CADENCE_MS,
        files: |s| task_kernel::dirs::repo_map_files(s),
        units: |_| vec![],
        forge: &[],
        topics: &[task_kernel::topics::ALL_REF_TOPICS],
        period: Some(task_kernel::Period::new(
            task_kernel::Duty::Poll,
            "the upstream support tables cannot push here",
            |_| CADENCE_MS,
        )),
        effects: EFFECTS,
        runners: &[
            (FILE_BUMP, |_, _, s| file_bump(&s.input)),
            (METRICS, |e, _, s| metrics(e.metrics_endpoint(), &s.input)),
            (LOG, |_, _, s| log(&Config::pinned()?, &s.input)),
        ],
        keys: &[KEYS],
        wake: task_kernel::wake::keep,
        build: |_| registration(Config::pinned()),
    };
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = &[
    (
        "watch.runtime.file_bump",
        runtime::pools::EffectClass::Store,
    ),
    ("watch.runtime.log", runtime::pools::EffectClass::Host),
    ("watch.runtime.metrics", runtime::pools::EffectClass::Host),
    ("watch.runtime.observe", runtime::pools::EffectClass::Host),
];
