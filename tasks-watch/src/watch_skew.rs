//! `watch.skew`'s row: its decision is the `watch.skew` decider's, called on the decider contract;
//! here are the runners that read the host's release, git and queue lock into the snapshot, send
//! the operator question, append the refresh log and run the refresh.

use decider::Decider;
pub use deciders::watch_skew::*;
use runtime::event::{EffectSpec, EventKind, Registration};
use spira_config::process::cfg;
use task_kernel::decide::{Decides, Wiring};

use ports::World;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The values of [`KEYS`] as the host resolves them, or why one cannot be.
pub fn pinned() -> Result<Config, String> {
    let values = decider::Values::of(
        KEYS.iter()
            .map(|k| Ok((*k, cfg(k)?)))
            .collect::<Result<Vec<_>, String>>()?
            .iter()
            .map(|(k, v)| (*k, v.as_str())),
    );
    Decide::configure(&values)
}

/// The decider on its own stream, refused when the keys do not resolve.
pub fn registration(config: Result<Config, String>) -> Registration {
    let wiring = Wiring {
        stream: STREAM,
        wake: TICK,
        state: STATE,
        heard: "watch.skew.heard",
        source: None,
    };
    let refused = config.as_ref().err().cloned();
    Registration::new(
        NAME,
        Decides::new(Decide, config.unwrap_or_default(), wiring),
    )
    .with_refused(refused)
    .with_rows(runtime::row_codec!(STREAM, STATE, ROW_PARTS))
}

pub fn boot() -> (&'static str, &'static str, EventKind) {
    ("watch.skew/boot", STREAM, EventKind::new(TICK, ""))
}

const ROW_PARTS: &[runtime::rows::Part] = &[
    runtime::rows::Part::Map {
        name: "escalated",
        drop: &[],
    },
    runtime::rows::Part::Map {
        name: "declined",
        drop: &[],
    },
    runtime::rows::Part::Field("declined_since"),
];

/// The host's skew world, under the declared harness home.
fn real() -> Result<skew::real::Real, String> {
    Ok(skew::real::Real::new(
        spira_config::resolve::locate_home_for_process()?,
    ))
}

/// The snapshot from the host's skew world: the same reads `check` and `refresh` make there.
pub fn snapshot(w: &dyn World, cfg: &Config) -> Snapshot {
    let home = w.home_repo();
    let repo = w
        .repo_root(&home)
        .filter(|p| w.is_git_repo(p))
        .unwrap_or_else(|| PathBuf::from(w.env("SPIRA_REPO").ok().flatten().unwrap_or_default()));
    let releases = PathBuf::from(&cfg.releases);
    let current = releases.join("current");
    let linked = w.is_symlink(&current);
    let mode = match (w.repo_land(&home).as_str(), linked) {
        ("queue.local", _) => Mode::Local,
        (_, true) => Mode::Release,
        (_, false) => Mode::Checkout,
    };
    let activated = linked.then(|| w.readlink(&current)).flatten();
    let manifest_commit = match &activated {
        Some(name) => w
            .read_to_string(&releases.join(name).join("MANIFEST"))
            .and_then(|t| {
                t.lines()
                    .find_map(|l| l.strip_prefix("commit "))
                    .map(|c| c.trim().to_string())
            }),
        None => w.rev_parse(&repo, "HEAD", false),
    };
    let base = if mode == Mode::Local {
        w.landref(Path::new(&home))
    } else {
        w.landref(&repo)
    };
    let tip = base.as_ref().and_then(|b| w.rev_parse(&repo, b, false));
    let behind = match (&manifest_commit, &tip) {
        (Some(m), Some(t)) if m != t && w.is_ancestor(&repo, m, t) => {
            w.rev_list_count(&repo, &format!("{m}..{t}"))
        }
        _ => None,
    };
    let verify = match (&activated, mode) {
        (Some(name), Mode::Local) => {
            let (ok, out) = w.release_verify_no_pre_activate(name, Some(&releases));
            Verify { ok, out }
        }
        _ => Verify {
            ok: true,
            out: String::new(),
        },
    };
    let hotfix_line = w
        .release_status()
        .lines()
        .find(|l| l.starts_with("RUNNING UNLANDED "))
        .map(str::to_string);
    let tag_sidecar = activated
        .as_ref()
        .and_then(|n| w.read_to_string(&releases.join(".tags").join(n)));
    let (mut tags, mut tag_commits) = (vec![], BTreeMap::new());
    if mode == Mode::Release {
        tags = w.tags_matching(&repo, "spira-release-*");
        tags.extend(w.tags_matching(&repo, "spira-[0-9]*.[0-9]*.[0-9]*"));
        let dir = cfg
            .release_repo
            .strip_prefix("file://")
            .unwrap_or(&cfg.release_repo);
        if tags.is_empty() && dir.starts_with('/') {
            tags = w.local_tag_sidecars(Path::new(dir));
        }
        for t in &tags {
            if let Some(c) = w.rev_parse(&repo, &format!("{t}^{{commit}}"), false) {
                tag_commits.insert(t.clone(), c);
            }
        }
    }
    let queue_lock_held = w.queue_lock_held(&home);
    Snapshot {
        repo: repo.display().to_string(),
        mode,
        activated,
        manifest_commit,
        base,
        tip,
        hotfix_line,
        verify,
        queue_lock_held,
        tags,
        tag_sidecar,
        decline_streak: 0,
        stamps: BTreeMap::new(),
        behind,
        tag_commits,
    }
}

/// `watch.skew.observe`, which the git program runs: the snapshot, from the host.
pub fn observe() -> Result<String, String> {
    let cfg = pinned()?;
    serde_json::to_string(&snapshot(&real()?, &cfg)).map_err(|e| e.to_string())
}

/// `watch.skew.escalate`: the operator question, through the mail library in-process.
pub fn escalate<E>(_: &E, _: &str, spec: &EffectSpec) -> Result<String, String> {
    let q: Question = serde_json::from_str(&spec.input).map_err(|e| e.to_string())?;
    real()?
        .mail_send_question(&q.subject, &q.body, &q.default)
        .map(|_| q.subject)
}

/// `watch.skew.log`: one line to `run/skew-refresh.log`, the refresh alarm log row.
pub fn log<E>(_: &E, _: &str, spec: &EffectSpec) -> Result<String, String> {
    real()?.run_log_append(skew::REFRESH_ALARM_LOG, &spec.input);
    Ok(skew::REFRESH_ALARM_LOG.into())
}

/// `watch.skew.refresh`, which the git program runs: skew's own refresh of the repo `input` names
/// (fetch, stage-and-swap or release build/verify/activate, then overrides). Under `queue.local`
/// it is never asked.
pub fn refresh(input: &str) -> Result<String, String> {
    match skew::refresh(&real()?, Some(input), false) {
        0 => Ok(format!("refreshed {input}")),
        rc => Err(format!("skew refresh of {input} exited {rc}")),
    }
}


// ---- the task's row ----

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

impl<S: task_kernel::Settings + 'static, E: 'static> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: task_kernel::Reads::None,
        plane: runtime::Plane::Work,
        signal: &[],
        boot,
        cadence_ms: |_| CADENCE_MS,
        files: skew_files::<S>,
        units: |_| vec![],
        forge: &[],
        topics: &[task_kernel::topics::ALL_REF_TOPICS],
        period: None,
        effects: EFFECTS,
        runners: &[(ESCALATE, escalate), (LOG, log)],
        keys: &[KEYS],
        wake: task_kernel::wake::keep,
        build: |_| registration(pinned()),
    };
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = &[
    ("watch.skew.escalate", runtime::pools::EffectClass::Store),
    ("watch.skew.log", runtime::pools::EffectClass::Host),
    ("watch.skew.observe", runtime::pools::EffectClass::Git),
    ("watch.skew.refresh", runtime::pools::EffectClass::Git),
];

/// The release directory and the `.tags` directory under it: the `current` link is renamed over there.
fn skew_files<S: task_kernel::Settings>(s: &S) -> Vec<std::path::PathBuf> {
    let mut files: Vec<std::path::PathBuf> = s
        .task_config()
        .get("SPIRA_RELEASES")
        .map(std::path::PathBuf::from)
        .into_iter()
        .flat_map(|d| [d.join(".tags"), d])
        .collect();
    files.extend(task_kernel::dirs::repo_map_files(s));
    files
}
