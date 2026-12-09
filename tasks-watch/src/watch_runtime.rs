//! # watch.runtime — contract
//!
//! Replaces `spira-runtime-watch-prod` (`runtime-watch pass --state run/runtime-watch.state --max-files 10`), pattern P1. It files a bump bead when a repo pins a Rust, Node or Python line that upstream no longer supports.
//!
//! ## Tick
//!
//! - No period; single-flight, at most one tick per 6 h. A change under `lifecycle/` or to a registered repository's land ref wakes it, and so does the start of the UTC day a pinned release line reaches its end of life.
//!
//! ## Observe
//!
//! `watch.runtime.observe` returns:
//!
//! ```text
//! { today, repos: [{name, path, ref, files: {path → text|absent},
//!   naming: {needle → [file]}}], rust: stable|err, node: eol|err,
//!   python: eol|err, open_bumps: {(repo, runtime) → bead_id} }
//! ```
//!
//! Each part is read from the component that owns it:
//!
//! - **Repos:** the registry (`spira_config::repos`), in-process (`runtime-watch/src/real.rs:169-179`).
//! - **Pin files:** `git ls-tree` / `git show <ref>:<file>` and `git grep -l -F` at the base ref (`real.rs:117-121,181-196`). The git class stays a child.
//! - **Upstream support:** `curl` of four URLs (`real.rs:88-91,110-115,198-208`), parsed by `parse_rust_stable` / `parse_node` / `parse_python` (`lib.rs:104-160`). These are external and stay children (W1 allow-lists curl).
//! - **Open bumps:** store verbs `show <id>` for the ledgered id, else `list --live --repo <name>` filtered by `names_bump` (`real.rs:144-158,210-226`, `lib.rs:77`). A list or a pin grep that fails fails the probe, never an empty answer. Both run over the in-process `LcClient` (S7a). The lifecycle state (`TERMINAL`, `real.rs:92`) is the store's answer.
//!
//! The probe needs each pin's needle before it can grep, so it runs in two phases: pins (`rust_pins` / `node_pins` / `python_pins`, `lib.rs:177-250`), then `naming` for the stale ones. The observe stays one probe; the probe body calls the pin parsers (pure) between the reads.
//!
//! ## Decide
//!
//! - `decide(carry, snap, max_files) -> (Carry, Vec<Bump>)` is today's `pass` (`lib.rs:290-356`) with the `World` reads served from the snapshot. That covers `rust_stale` / `eol_stale`, already-open skip, the `max_files` bound, and the title `bump <runtime> <old pin> to <target>` (`lib.rs:348`).
//! - The body is `body()` (`lib.rs:275-288`).
//! - Carry is today's `--state` ledger, `"<repo>\t<runtime>" → bead id` (`real.rs:123-142`), emitted as `watch.runtime.state` on each successful filing.
//! - Fixtures: `runtime-watch/src/tests.rs`:
//!   - two-behind files once and a second pass files nothing (`:69`)
//!   - stable or grace files nothing (`:86`)
//!   - unreachable is cannot-check (`:97`)
//!   - node EOL (`:105`)
//!   - python floor (`:120`)
//!   - batch bounded (`:127`)
//!   - unlisted line is cannot-check (`:136`)
//!   - parsers (`:144`)
//!   - bump filed outside the ledger is amended, not duplicated (`:168`)
//!
//! ## Act
//!
//! | Effect | Class | Deadline | Idempotency key | Refuses |
//! |---|---|---|---|---|
//! | `watch.runtime.observe` (probe) | host (curl + git) | 120 s (4 × curl 30 s, `real.rs:112`) | — | — |
//! | `watch.runtime.file_bump` | store | 120 s (`real.rs:162`) | `watch.runtime:<repo>:<runtime>:<target>` | a (repo, runtime) whose carried or listed bump is live |
//! | `watch.runtime.metrics` | host | 5 s | `watch.runtime:metrics:<tick>` | — |
//!
//! - **`watch.runtime.file_bump`** files the bead with `--for builder --repo <repo>`, then adds label `LABEL` (`real.rs:228-237`).
//!   - Today this forks `bead.sh file … --body-file <tmp>` and `bead.sh label add` (`real.rs:160-165,231,235`).
//!   - In the task it is the store's file and label verbs. §2 keeps `bead.sh` as an operator tool, so the task does not fork it.
//! - **`watch.runtime.metrics`** pushes `spira_runtime_watch_cannot_check` (gauge) and `spira_runtime_bumps_filed` (count) (`main.rs:59-61`).
//!
//! No inbox line. The summary `runtime-watch: <f> filed, <o> already open, <c> supported, <x> failed, <n> cannot check` and the `cannot check — …` lines (`main.rs:62-75`) go to `run/runtime-watch.log` (unit stdout). That is the log row `spira/watchers:178`, which `watchd notify` reads.
//!
//! The task keeps the `cannot check` lines only, as a `watch.runtime.log` host append to that file with key `watch.runtime:cc:<tag>:<day>`. "Cannot check" must not go silent, and the per-pass summary is dropped.
//!
//! ## Silence
//!
//! An idle tick (every pin supported or already open) emits the probe and one metrics push. There is no state Emit and no log line.
//!
//! ## Replaces
//!
//! - `spira-runtime-watch-prod.service` and `spira-runtime-watch-prod.timer` (`CPUQuota=25%`, `TimeoutStartSec=600`).
//! - Log row `runtime-watch|log|@SPIRA_RUN@/runtime-watch.log` (`spira/watchers:178`) stays as the read contract.
//! - Children:
//!   - `curl` (`real.rs:112`)
//!   - `git` (`real.rs:118`)
//!   - `spira-lc show` / `list` (`real.rs:146,214`)
//!   - `bead.sh file` / `label add` (`real.rs:162`)
//! - Keys pinned: `--persona` (default `builder`, `main.rs:21`), `--max-files` (10).
//!
//! The catalogue row matches the code: curl, git, spira-lc, bead.sh.
//!
//! ## Reverse
//!
//! Release rollback restores the unit. Observe mode shadows `file_bump`; the ledger is unchanged, so the bump files after the flip.

use std::collections::BTreeMap;

use runtime::event::*;
use serde::{Deserialize, Serialize};
use spira_config::process::cfg;

use crate::pattern;
use task_kernel::answers::{answered_spec, carried};

pub const NAME: &str = "watch.runtime";
pub const STREAM: &str = "watch.runtime";
pub const TICK: EventKindTag = "watch.runtime.tick";
pub const STATE: EventKindTag = "watch.runtime.state";
pub const OBSERVE: &str = "watch.runtime.observe";
pub const FILE_BUMP: &str = "watch.runtime.file_bump";
pub const METRICS: &str = "watch.runtime.metrics";
pub const LOG: &str = "watch.runtime.log";
pub const EFFECTS: &[&str] = &[OBSERVE, FILE_BUMP, METRICS, LOG];
pub const KEYS: &[&str] = &["SPIRA_RUN"];
/// The unit argv (`main.rs:21`); no config key carries them today.
pub const PERSONA: &str = "builder";
pub const MAX_FILES: usize = 10;
/// `OnUnitActiveSec=6h`.
pub const CADENCE_MS: u64 = 6 * 3_600_000;
const OBSERVE_DEADLINE_MS: u64 = 120_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub run: String,
    pub persona: String,
    pub max_files: usize,
}

impl Config {
    pub fn pinned() -> Result<Config, String> {
        Ok(Config {
            run: cfg("SPIRA_RUN")?,
            persona: PERSONA.into(),
            max_files: MAX_FILES,
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Repo {
    pub name: String,
    pub path: String,
    #[serde(rename = "ref")]
    pub ref_: String,
    /// path → text, `None` when the file is absent at the ref.
    pub files: BTreeMap<String, Option<String>>,
    /// needle → the files naming it.
    pub naming: BTreeMap<String, Vec<String>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub today: String,
    pub repos: Vec<Repo>,
    /// The upstream answers, each the fetched text or why it could not be read.
    pub rust: Result<String, String>,
    pub node: Result<String, String>,
    pub python: Result<String, String>,
    /// `"<repo>\t<runtime>"` → the live bump bead.
    pub open_bumps: BTreeMap<String, String>,
}

/// The `--state` ledger: `"<repo>\t<runtime>"` → bead id.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub ledger: BTreeMap<String, String>,
}

const FILE_DEADLINE_MS: u64 = 120_000;
const ACT_DEADLINE_MS: u64 = 5_000;
/// The component name today's pass pushed its metrics and wrote its log under.
pub const COMPONENT: &str = "runtime-watch";

/// What `watch.runtime.file_bump` is handed; `key` is the ledger's `"<repo>\t<runtime>"`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bump {
    pub key: String,
    pub repo: String,
    pub persona: String,
    pub title: String,
    pub body: String,
}

/// What `watch.runtime.metrics` pushes.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Metrics {
    pub cannot_check: u64,
    pub filed: u64,
}

/// `runtime_watch::World` served from the snapshot: every read is an answer the probe already
/// made, and `file_bump` records the filing to request instead of filing it.
struct SnapWorld<'a> {
    snap: &'a Snapshot,
    persona: &'a str,
    bumps: std::cell::RefCell<Vec<Bump>>,
}

fn key(repo: &runtime_watch::Repo, rt: runtime_watch::Runtime) -> String {
    format!("{}\t{}", repo.name, rt.name())
}

impl SnapWorld<'_> {
    fn repo(&self, r: &runtime_watch::Repo) -> Option<&Repo> {
        self.snap.repos.iter().find(|x| x.name == r.name)
    }
}

impl runtime_watch::World for SnapWorld<'_> {
    fn repos(&self) -> Vec<runtime_watch::Repo> {
        self.snap
            .repos
            .iter()
            .map(|r| runtime_watch::Repo {
                name: r.name.clone(),
                path: r.path.clone(),
                git_ref: r.ref_.clone(),
            })
            .collect()
    }

    fn read(&self, repo: &runtime_watch::Repo, file: &str) -> Result<Option<String>, String> {
        Ok(self
            .repo(repo)
            .and_then(|r| r.files.get(file).cloned().flatten()))
    }

    fn naming(&self, repo: &runtime_watch::Repo, needle: &str) -> Vec<String> {
        self.repo(repo)
            .and_then(|r| r.naming.get(needle).cloned())
            .unwrap_or_default()
    }

    fn rust(&self) -> Result<runtime_watch::RustSupport, String> {
        self.snap
            .rust
            .clone()
            .and_then(|t| runtime_watch::parse_rust_stable(&t))
            .map(|stable| runtime_watch::RustSupport { stable })
    }

    fn node(&self) -> Result<runtime_watch::EolSupport, String> {
        let pair: NodeTexts = serde_json::from_str(self.snap.node.as_ref().map_err(String::clone)?)
            .map_err(|e| format!("node answer: {e}"))?;
        runtime_watch::parse_node(&pair.schedule, &pair.index, &self.snap.today)
    }

    fn python(&self) -> Result<runtime_watch::EolSupport, String> {
        self.snap
            .python
            .clone()
            .and_then(|t| runtime_watch::parse_python(&t, &self.snap.today))
    }

    fn open_bump(
        &self,
        repo: &runtime_watch::Repo,
        rt: runtime_watch::Runtime,
    ) -> Result<Option<String>, String> {
        Ok(self.snap.open_bumps.get(&key(repo, rt)).cloned())
    }

    fn file_bump(
        &self,
        repo: &runtime_watch::Repo,
        rt: runtime_watch::Runtime,
        title: &str,
        body: &str,
    ) -> Result<String, String> {
        self.bumps.borrow_mut().push(Bump {
            key: key(repo, rt),
            repo: repo.name.clone(),
            persona: self.persona.into(),
            title: title.into(),
            body: body.into(),
        });
        Ok(String::new())
    }

    fn today(&self) -> String {
        self.snap.today.clone()
    }
}

/// Node's answer is two documents: the release schedule and the dist index.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeTexts {
    pub schedule: String,
    pub index: String,
}

/// Today's `pass` over the snapshot: the bumps to file, the metrics push, the `cannot check` lines.
pub fn decide(
    carry: &Carry,
    snap: &Snapshot,
    now_ms: u64,
    cfg: &Config,
) -> (Carry, Vec<EffectSpec>) {
    let w = SnapWorld {
        snap,
        persona: &cfg.persona,
        bumps: Default::default(),
    };
    let o = runtime_watch::pass(&w, cfg.max_files);
    let bumps = w.bumps.into_inner();
    let mut acts: Vec<EffectSpec> = bumps
        .iter()
        .map(|b| {
            EffectSpec::keyed(
                FILE_BUMP,
                format!("{NAME}:{}", b.key.replace('\t', ":")),
                serde_json::to_string(b).unwrap_or_default(),
                FILE_DEADLINE_MS,
            )
        })
        .collect();
    let m = Metrics {
        cannot_check: o.cannot_check.len() as u64,
        filed: bumps.len() as u64,
    };
    acts.push(EffectSpec::keyed(
        METRICS,
        format!("{NAME}:metrics:{now_ms}"),
        serde_json::to_string(&m).unwrap_or_default(),
        ACT_DEADLINE_MS,
    ));
    acts.extend(o.cannot_check.iter().enumerate().map(|(i, c)| {
        EffectSpec::keyed(
            LOG,
            format!("{NAME}:log:{now_ms}:{i}"),
            format!("{COMPONENT}: cannot check — {c}"),
            ACT_DEADLINE_MS,
        )
    }));
    (carry.clone(), acts)
}

/// The ledger once the filing `spec` succeeded with bead id `outcome`.
pub fn filed(carry: &Carry, spec: &EffectSpec, outcome: &str) -> Carry {
    let mut next = carry.clone();
    if let (Ok(b), id) = (serde_json::from_str::<Bump>(&spec.input), outcome.trim()) {
        if !id.is_empty() {
            next.ledger.insert(b.key, id.to_string());
        }
    }
    next
}

const TERMINAL: [&str; 4] = ["LANDED", "SUPERSEDED", "DROPPED", "DONE"];
// batch-job: an upstream download, not a store read (runtime-watch's own fetch carried the same mark)
const CURL_DEADLINE: std::time::Duration = std::time::Duration::from_secs(30);
/// A local git read: the 5 s call cap runtime-watch's `bounded("git")` held it to.
const GIT_DEADLINE: std::time::Duration = std::time::Duration::from_secs(5);

/// One child: the git and curl class stay processes (W1), run through the `Proc` port.
fn child(prog: &str, args: &[&str], deadline: std::time::Duration) -> Result<String, String> {
    answer_of(prog, run_child(prog, args, deadline)?)
}

fn run_child(
    prog: &str,
    args: &[&str],
    deadline: std::time::Duration,
) -> Result<runtime::ports::ProcOutput, String> {
    use runtime::ports::Proc;
    let spec = runtime::ports::ProcSpec {
        prog: prog.into(),
        args: args.iter().map(|a| a.to_string()).collect(),
        stdin: vec![],
        deadline,
    };
    runtime::ports::SysProc.run(&spec)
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

fn fetch(url: &str) -> Result<String, String> {
    child(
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

fn git(path: &str, args: &[&str]) -> Result<String, String> {
    child("git", &[&["-C", path], args].concat(), GIT_DEADLINE)
}

/// The files at `ref_` naming `needle`. `git grep` exits 1 when none does, and exits 0 or 1
/// over an object it could not read, saying so only on stderr.
fn naming(path: &str, ref_: &str, needle: &str) -> Result<Vec<String>, String> {
    let out = run_child(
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

/// The repository's live beads; a list that cannot be read is an error, never an empty one.
fn live_beads(
    lc: &spira_store::lc_call::LcClient,
    repo: &str,
) -> Result<Vec<serde_json::Value>, String> {
    let unread = |why: String| format!("{repo}: spira-lc list --live --repo {repo}: {why}");
    let reply = store_view::call_held(lc, &["list", "--live", "--repo", repo]).map_err(unread)?;
    if reply.code != 0 {
        return Err(unread(format!("exit {}: {}", reply.code, reply.why())));
    }
    serde_json::from_str(&reply.out).map_err(|e| unread(e.to_string()))
}

/// A live bump for `(repo, rt)`: the ledgered id when the store shows it live, else the first
/// live bead of the repo whose title names a bump of `rt` (`runtime-watch/src/real.rs:144-226`).
fn open_bump(
    lc: &spira_store::lc_call::LcClient,
    ledgered: Option<&String>,
    live: &[serde_json::Value],
    rt: runtime_watch::Runtime,
) -> Result<Option<String>, String> {
    if let Some(id) = ledgered {
        let out = lc
            .call(&["show", id.as_str()])
            .map_err(|e| format!("cannot tell whether {id} is open: {e}"))?;
        match out.code {
            1 => {}
            0 => {
                let doc: serde_json::Value =
                    serde_json::from_str(&out.out).map_err(|e| format!("{id}: not JSON: {e}"))?;
                let state = doc["bead"]["state"]
                    .as_str()
                    .ok_or_else(|| format!("{id}: no state"))?;
                if !TERMINAL.contains(&state) {
                    return Ok(Some(id.clone()));
                }
            }
            _ => {
                return Err(format!(
                    "cannot tell whether {id} is open: {}",
                    out.out.trim()
                ))
            }
        }
    }
    Ok(live
        .iter()
        .filter(|b| b["state"].as_str().is_some_and(|s| !TERMINAL.contains(&s)))
        .find(|b| {
            b["title"]
                .as_str()
                .is_some_and(|t| runtime_watch::names_bump(t, rt))
        })
        .and_then(|b| b["bead_id"].as_str().map(str::to_string)))
}

/// The probe (`input` is the carried ledger): the registry's repos, each pin file at the base
/// ref, the files naming each pin, the four upstream documents, and each live bump.
pub fn observe(input: &str) -> Result<String, String> {
    let home = spira_config::resolve::locate_home_for_process()?;
    let registry = spira_config::repos::Registry::from_env(std::env::vars().collect(), &home);
    observe_over(
        input,
        &registry,
        &spira_store::lc_call::LcClient::configured()?,
        &fetch,
    )
}

/// [`observe`] over the registry, store client and upstream fetch it is handed.
pub fn observe_over(
    input: &str,
    registry: &spira_config::repos::Registry,
    lc: &spira_store::lc_call::LcClient,
    fetch: &dyn Fn(&str) -> Result<String, String>,
) -> Result<String, String> {
    use spira_config::repos::Column;
    let ledger: BTreeMap<String, String> = serde_json::from_str(input).unwrap_or_default();
    let mut repos = vec![];
    let mut open_bumps = BTreeMap::new();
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
            let present = !git(&path, &["ls-tree", "--name-only", &ref_, "--", f])?
                .trim()
                .is_empty();
            files.insert(
                f.to_string(),
                if present {
                    Some(git(&path, &["show", &format!("{ref_}:{f}")])?)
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
        let probe = Snapshot {
            today: String::new(),
            repos: vec![repo.clone()],
            rust: Err(String::new()),
            node: Err(String::new()),
            python: Err(String::new()),
            open_bumps: BTreeMap::new(),
        };
        let w = SnapWorld {
            snap: &probe,
            persona: "",
            bumps: Default::default(),
        };
        let r = runtime_watch::World::repos(&w).remove(0);
        let pins = [
            runtime_watch::rust_pins(&w, &r),
            runtime_watch::node_pins(&w, &r),
            runtime_watch::python_pins(&w, &r),
        ]
        .into_iter()
        .flat_map(Result::unwrap_or_default);
        for p in pins {
            let hits = naming(&path, &ref_, &p.needle)
                .map_err(|e| format!("{name}: git grep {:?} at {ref_}: {e}", p.needle))?;
            repo.naming.insert(p.needle, hits);
        }
        let live = live_beads(lc, &name)?;
        for rt in runtime_watch::Runtime::ALL {
            let k = key(&r, rt);
            if let Some(id) = open_bump(lc, ledger.get(&k), &live, rt)? {
                open_bumps.insert(k, id);
            }
        }
        repos.push(repo);
    }
    let node = fetch(runtime_watch::real::NODE_SCHEDULE_URL).and_then(|schedule| {
        fetch(runtime_watch::real::NODE_INDEX_URL)
            .map(|index| serde_json::to_string(&NodeTexts { schedule, index }).unwrap_or_default())
    });
    let today = runtime_watch::civil_date(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64),
    );
    let snap = Snapshot {
        today,
        repos,
        rust: fetch(runtime_watch::real::RUST_URL),
        node,
        python: fetch(runtime_watch::real::PYTHON_URL),
        open_bumps,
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

pub struct WatchRuntime {
    pub config: Result<Config, String>,
}

impl WatchRuntime {
    pub fn new(config: Config) -> Self {
        WatchRuntime { config: Ok(config) }
    }

    pub fn pinned() -> Self {
        WatchRuntime {
            config: Config::pinned(),
        }
    }

    pub fn boot() -> (&'static str, &'static str, EventKind) {
        ("watch.runtime/boot", STREAM, EventKind::new(TICK, ""))
    }

    pub fn registration(self) -> Registration {
        let refused = self.config.as_ref().err().cloned();
        Registration::new(NAME, self)
            .with_refused(refused)
            .with_rows(runtime::row_codec!(STREAM, STATE, ROW_PARTS))
    }
}

const ROW_PARTS: &[runtime::rows::Part] = &[runtime::rows::Part::Map {
    name: "ledger",
    drop: &[],
}];

impl Handler for WatchRuntime {
    fn interests(&self) -> &[EventKindTag] {
        &[TICK, EFFECT_SUCCEEDED]
    }

    fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        if ev.stream.0 != STREAM {
            return vec![];
        }
        if ev.kind.tag == TICK {
            let ledger = serde_json::to_string(&carried::<Carry>(view, &ev.stream, STATE).ledger)
                .unwrap_or_default();
            return pattern::tick(ev, OBSERVE, ledger, OBSERVE_DEADLINE_MS, ev.at + CADENCE_MS);
        }
        if let Some(spec) = answered_spec(view, ev)
            .filter(|s| s.name == FILE_BUMP && ev.kind.tag == EFFECT_SUCCEEDED)
        {
            let carry = carried::<Carry>(view, &ev.stream, STATE);
            return pattern::commands(STATE, &carry, &filed(&carry, &spec, &ev.kind.body), vec![]);
        }
        pattern::on_answer_due(
            ctx,
            view,
            ev,
            OBSERVE,
            STATE,
            &self.config,
            decide,
            |_, snap: &Snapshot, _, _| next_eol(snap),
        )
    }
}

/// When the earliest pinned release line not yet past its end of life reaches it, in ms: the
/// start of that UTC day, which is when the pass reads the pin as stale.
pub fn next_eol(snap: &Snapshot) -> Option<u64> {
    use runtime_watch::World;
    let w = SnapWorld {
        snap,
        persona: "",
        bumps: Default::default(),
    };
    let (node, python) = (w.node().ok(), w.python().ok());
    let mut ends = vec![];
    for repo in w.repos() {
        for p in runtime_watch::node_pins(&w, &repo).unwrap_or_default() {
            ends.extend(
                node.as_ref()
                    .and_then(|s| s.eol.get(p.value.split('.').next().unwrap_or("")).cloned()),
            );
        }
        for p in runtime_watch::python_pins(&w, &repo).unwrap_or_default() {
            ends.extend(python.as_ref().and_then(|s| {
                s.eol
                    .get(&p.value.split('.').take(2).collect::<Vec<_>>().join("."))
                    .cloned()
            }));
        }
    }
    let day = ends
        .into_iter()
        .filter(|end| end.as_str() > snap.today.as_str())
        .min()?;
    state_store_sqlite::dated::parse_date(&day)
        .and_then(|d| u64::try_from(d).ok())
        .map(|d| d * 86_400_000)
}

// ---- the task's row ----

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

impl<S: task_kernel::Settings + 'static, E: crate::Host> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: task_kernel::Reads::Only(&["lifecycle/"]),
        plane: runtime::Plane::Work,
        signal: &[],
        boot: WatchRuntime::boot,
        cadence_ms: |_| CADENCE_MS,
        files: |s| task_kernel::dirs::repo_map_files(s),
        units: |_| vec![],
        forge: &[],
        topics: &[task_kernel::topics::ALL_REF_TOPICS],
        period: None,
        effects: EFFECTS,
        runners: &[
            (OBSERVE, |_, _, s| observe(&s.input)),
            (FILE_BUMP, |_, _, s| file_bump(&s.input)),
            (METRICS, |e, _, s| metrics(e.metrics_endpoint(), &s.input)),
            (LOG, |_, _, s| log(&Config::pinned()?, &s.input)),
        ],
        keys: &[KEYS],
        wake: task_kernel::wake::keep,
        build: |_| WatchRuntime::pinned().registration(),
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

#[cfg(test)]
mod tests {
    use super::*;
    use runtime::taskrig::TaskRig;

    const TODAY: &str = "2026-10-21";

    fn config() -> Config {
        Config {
            run: "nowhere/run".into(),
            persona: "forger".into(),
            max_files: 10,
        }
    }

    fn channel(stable: &str) -> String {
        format!("[pkg.rust]\nversion = \"{stable} (abc 2026-01-01)\"\n")
    }

    fn toolchain(v: &str) -> String {
        format!("[toolchain]\nchannel = \"{v}\"\n")
    }

    fn repo(name: &str, files: &[(&str, &str)]) -> Repo {
        Repo {
            name: name.into(),
            path: format!("r/{name}"),
            ref_: "main".into(),
            files: files
                .iter()
                .map(|(f, t)| (f.to_string(), Some(t.to_string())))
                .collect(),
            naming: BTreeMap::new(),
        }
    }

    fn snap(repos: Vec<Repo>) -> Snapshot {
        Snapshot {
            today: TODAY.into(),
            repos,
            rust: Ok(channel("1.94.0")),
            node: Err("node unreachable".into()),
            python: Err("python unreachable".into()),
            open_bumps: BTreeMap::new(),
        }
    }

    fn stale_rust() -> Snapshot {
        snap(vec![repo(
            "old",
            &[("rust-toolchain.toml", &toolchain("1.92.0"))],
        )])
    }

    fn named<'a>(acts: &'a [EffectSpec], name: &str) -> Vec<&'a EffectSpec> {
        acts.iter().filter(|a| a.name == name).collect()
    }

    fn metrics_of(acts: &[EffectSpec]) -> Metrics {
        let m = named(acts, METRICS);
        assert_eq!(m.len(), 1, "one metrics push a pass");
        serde_json::from_str(&m[0].input).unwrap()
    }

    fn with_node(mut s: Snapshot, schedule: &str, index: &str) -> Snapshot {
        s.node = Ok(serde_json::to_string(&NodeTexts {
            schedule: schedule.into(),
            index: index.into(),
        })
        .unwrap());
        s
    }

    fn node_pinned(nvmrc: &str, schedule: &str) -> Snapshot {
        with_node(
            snap(vec![repo("web", &[(".nvmrc", nvmrc)])]),
            schedule,
            r#"[{"version":"v22.11.0","lts":"Jod"}]"#,
        )
    }

    fn rig(snapshot: Snapshot) -> TaskRig {
        let answer = serde_json::to_string(&snapshot).unwrap();
        TaskRig::new(1, WatchRuntime::new(config()).registration())
            .unwrap()
            .double(OBSERVE, move |_| Ok(answer.clone()))
            .double(FILE_BUMP, |_| Ok("sp-new\n".into()))
            .double(METRICS, |_| Ok(String::new()))
            .double(LOG, |_| Ok(String::new()))
    }

    fn tick() -> EventKind {
        EventKind::new(TICK, "")
    }

    #[test_id(tvjzs13)]
    #[test]
    fn a_rust_pin_two_releases_behind_commands_one_keyed_bump_under_the_configured_persona() {
        let (_, acts) = decide(&Carry::default(), &stale_rust(), 5_000, &config());
        let bumps = named(&acts, FILE_BUMP);
        assert_eq!(bumps.len(), 1);
        assert_eq!(bumps[0].key, "watch.runtime:old:rust");
        assert_eq!(bumps[0].deadline_ms, FILE_DEADLINE_MS);
        let b: Bump = serde_json::from_str(&bumps[0].input).unwrap();
        assert_eq!(b.key, "old\trust");
        assert_eq!(b.repo, "old");
        assert_eq!(b.persona, "forger");
        assert_eq!(b.title, "bump rust 1.92.0 to 1.94.0");
        assert!(b.body.contains("- rust-toolchain.toml"), "{}", b.body);
    }

    #[test_id(tc4gnbu)]
    #[test]
    fn a_pass_that_files_counts_it_in_its_one_metrics_push_keyed_by_the_tick_time() {
        let (_, acts) = decide(&Carry::default(), &stale_rust(), 7_000, &config());
        assert_eq!(
            metrics_of(&acts),
            Metrics {
                cannot_check: 0,
                filed: 1
            }
        );
        let m = named(&acts, METRICS)[0];
        assert_eq!(m.key, "watch.runtime:metrics:7000");
        assert_eq!(m.deadline_ms, ACT_DEADLINE_MS);
        assert!(named(&acts, LOG).is_empty());
    }

    #[test_id(ty9s073)]
    #[test]
    fn a_pin_on_stable_or_within_the_grace_files_nothing_and_only_pushes_metrics() {
        let s = snap(vec![
            repo("current", &[("rust-toolchain.toml", &toolchain("1.94.0"))]),
            repo("grace", &[("rust-toolchain.toml", &toolchain("1.93.1"))]),
        ]);
        let (_, acts) = decide(&Carry::default(), &s, 0, &config());
        assert_eq!(acts.len(), 1, "{acts:?}");
        assert_eq!(metrics_of(&acts), Metrics::default());
    }

    #[test_id(t93vhkp)]
    #[test]
    fn a_pin_with_a_live_bump_open_is_not_filed_again() {
        let mut s = stale_rust();
        s.open_bumps.insert("old\trust".into(), "sp-live".into());
        let (_, acts) = decide(&Carry::default(), &s, 0, &config());
        assert!(named(&acts, FILE_BUMP).is_empty());
        assert_eq!(metrics_of(&acts).filed, 0);
    }

    #[test_id(ttp1y6n)]
    #[test]
    fn an_open_bump_of_another_runtime_or_repo_does_not_stop_the_filing() {
        let mut s = stale_rust();
        s.open_bumps.insert("old\tnode".into(), "sp-n".into());
        s.open_bumps.insert("other\trust".into(), "sp-o".into());
        let (_, acts) = decide(&Carry::default(), &s, 0, &config());
        assert_eq!(named(&acts, FILE_BUMP).len(), 1);
    }

    #[test_id(tzsk6gz)]
    #[test]
    fn an_upstream_that_cannot_be_read_files_nothing_and_logs_each_cannot_check_once() {
        let mut s = stale_rust();
        s.rust = Err("rust upstream down".into());
        s.repos.push(repo("web", &[(".nvmrc", "18\n")]));
        let (_, acts) = decide(&Carry::default(), &s, 9_000, &config());
        assert!(named(&acts, FILE_BUMP).is_empty());
        let logs = named(&acts, LOG);
        assert_eq!(logs.len(), 2);
        assert!(logs
            .iter()
            .all(|l| l.input.starts_with("runtime-watch: cannot check — ")));
        assert!(logs[0].input.contains("old rust"), "{}", logs[0].input);
        assert!(logs[1].input.contains("web node"), "{}", logs[1].input);
        assert_eq!(logs[0].key, "watch.runtime:log:9000:0");
        assert_eq!(logs[1].key, "watch.runtime:log:9000:1");
        assert_eq!(
            metrics_of(&acts),
            Metrics {
                cannot_check: 2,
                filed: 0
            }
        );
    }

    #[test_id(td7re4c)]
    #[test]
    fn a_node_pin_past_its_end_of_life_is_filed_and_one_still_supported_is_not() {
        let mut s = with_node(
            snap(vec![repo("web", &[(".nvmrc", "v18.20.0\n")])]),
            r#"{"v18":{"end":"2025-04-30"},"v22":{"end":"2027-04-30"}}"#,
            r#"[{"version":"v22.11.0","lts":"Jod"}]"#,
        );
        s.repos.push(repo("ok", &[(".nvmrc", "22\n")]));
        let (_, acts) = decide(&Carry::default(), &s, 0, &config());
        let bumps = named(&acts, FILE_BUMP);
        assert_eq!(bumps.len(), 1);
        let b: Bump = serde_json::from_str(&bumps[0].input).unwrap();
        assert_eq!(b.key, "web\tnode");
        assert_eq!(b.title, "bump node 18.20.0 to 22.11.0");
    }

    #[test_id(t5j3i8y)]
    #[test]
    fn a_node_pin_the_upstream_does_not_list_is_cannot_check_not_a_filing() {
        let s = node_pinned("17\n", r#"{"v22":{"end":"2027-04-30"}}"#);
        let (_, acts) = decide(&Carry::default(), &s, 0, &config());
        assert!(named(&acts, FILE_BUMP).is_empty());
        assert_eq!(metrics_of(&acts).cannot_check, 1);
    }

    #[test_id(taw9h8e)]
    #[test]
    fn a_pass_files_no_more_than_max_files_bumps() {
        let repos = ["a", "b", "c"]
            .iter()
            .map(|n| repo(n, &[("rust-toolchain.toml", &toolchain("1.80.0"))]))
            .collect();
        let cfg = Config {
            max_files: 2,
            ..config()
        };
        let (_, acts) = decide(&Carry::default(), &snap(repos), 0, &cfg);
        assert_eq!(named(&acts, FILE_BUMP).len(), 2);
        assert_eq!(metrics_of(&acts).filed, 2);
    }

    #[test_id(ttww7hv)]
    #[test]
    fn deciding_never_moves_the_ledger_only_a_successful_filing_does() {
        let carry = Carry {
            ledger: [("old\tnode".to_string(), "sp-1".to_string())].into(),
        };
        let (next, _) = decide(&carry, &stale_rust(), 0, &config());
        assert_eq!(next, carry);
    }

    #[test_id(t254d29)]
    #[test]
    fn a_succeeded_filing_records_the_trimmed_bead_id_under_the_ledger_key() {
        let (_, acts) = decide(&Carry::default(), &stale_rust(), 0, &config());
        let spec = named(&acts, FILE_BUMP)[0].clone();
        let next = filed(&Carry::default(), &spec, "  sp-new\n");
        assert_eq!(
            next.ledger.get("old\trust").map(String::as_str),
            Some("sp-new")
        );
    }

    #[test_id(t178705)]
    #[test]
    fn a_filing_that_answered_no_id_or_an_unreadable_request_leaves_the_ledger_alone() {
        let (_, acts) = decide(&Carry::default(), &stale_rust(), 0, &config());
        let spec = named(&acts, FILE_BUMP)[0].clone();
        assert_eq!(filed(&Carry::default(), &spec, " \n"), Carry::default());
        let junk = EffectSpec {
            input: "not json".into(),
            ..spec
        };
        assert_eq!(filed(&Carry::default(), &junk, "sp-x"), Carry::default());
    }

    #[test_id(tqvdt1z)]
    #[test]
    fn the_next_wake_is_the_start_of_the_day_the_earliest_pinned_line_ends() {
        let s = node_pinned(
            "22\n",
            r#"{"v22":{"end":"2027-04-30"},"v24":{"end":"2030-04-30"}}"#,
        );
        let day = state_store_sqlite::dated::parse_date("2027-04-30").unwrap();
        assert_eq!(next_eol(&s), Some(day as u64 * 86_400_000));
    }

    #[test_id(tp0j9h8)]
    #[test]
    fn a_line_already_past_its_end_is_not_a_wake_and_nor_is_an_unpinned_one() {
        let past = node_pinned(
            "18\n",
            r#"{"v18":{"end":"2025-04-30"},"v22":{"end":"2027-04-30"}}"#,
        );
        assert_eq!(next_eol(&past), None);
        assert_eq!(next_eol(&snap(vec![repo("bare", &[])])), None);
    }

    #[test_id(tm5gh1w)]
    #[test]
    fn a_tick_asks_one_observe_carrying_the_ledger_and_arms_the_next_tick_a_cadence_on() {
        let mut r = rig(stale_rust());
        r.tick(STREAM, tick()).unwrap();
        let first = &r.requested()[0];
        assert_eq!(first.name, OBSERVE);
        assert!(!first.journaled);
        assert_eq!(first.input, "{}");
        assert_eq!(r.engine().next_timer_at(), Some(CADENCE_MS));
    }

    #[test_id(tsxo801)]
    #[test]
    fn an_observe_answer_with_a_stale_pin_requests_the_bump_and_the_metrics_push() {
        let mut r = rig(stale_rust());
        r.tick(STREAM, tick()).unwrap();
        let names: Vec<_> = r.requested().iter().map(|q| q.name.as_str()).collect();
        assert_eq!(names, [OBSERVE, FILE_BUMP, METRICS]);
        assert!(r.requested()[1].journaled);
        assert!(r.refused().is_empty());
    }

    #[test_id(tv97qt7)]
    #[test]
    fn a_succeeded_filing_is_carried_and_the_next_tick_hands_the_ledger_to_the_probe() {
        let mut r = rig(stale_rust());
        r.tick(STREAM, tick()).unwrap();
        r.advance(CADENCE_MS).unwrap();
        let probes: Vec<_> = r.requested().iter().filter(|q| q.name == OBSERVE).collect();
        assert_eq!(probes.len(), 2);
        let ledger: BTreeMap<String, String> = serde_json::from_str(&probes[1].input).unwrap();
        assert_eq!(ledger.get("old\trust").map(String::as_str), Some("sp-new"));
        assert!(r
            .journaled()
            .iter()
            .any(|e| e.kind.tag == STATE && e.kind.body.contains("sp-new")));
    }

    #[test_id(tb2cwbh)]
    #[test]
    fn a_filing_that_failed_leaves_the_ledger_unwritten() {
        let answer = serde_json::to_string(&stale_rust()).unwrap();
        let mut r = TaskRig::new(1, WatchRuntime::new(config()).registration())
            .unwrap()
            .double(OBSERVE, move |_| Ok(answer.clone()))
            .double(FILE_BUMP, |_| Err("store down".into()))
            .double(METRICS, |_| Ok(String::new()));
        r.tick(STREAM, tick()).unwrap();
        assert!(r.journaled().iter().all(|e| e.kind.tag != STATE));
    }

    #[test_id(tpr56hf)]
    #[test]
    fn a_timed_out_probe_commands_nothing_and_carries_nothing() {
        let mut r = rig(stale_rust()).timing_out();
        r.tick(STREAM, tick()).unwrap();
        assert!(r.requested().iter().all(|q| q.name == OBSERVE));
        assert!(r.journaled().iter().all(|e| e.kind.tag != STATE));
    }
}
