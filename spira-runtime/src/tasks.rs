//! The table of tasks the service hosts, split into one slice per family so each family's
//! rows live in their own file under `tasks/`. `all()` walks every family in `FAMILIES` order;
//! `registrations()` and the boot list in `main.rs` are both read from it, so a task registered
//! is a task booted.
//!
//! Every family file holds one slice, `TASKS`: each row there is booted, read by
//! `Settings::from_lookup` and named in `SPIRA_TASK_MODES`.
//!
//! A task's contract page under the brain's `wiki/projects/spira/designs/tasks/` is named by
//! [`contract_page`]: `.` and `_` become `-` (`hel.reap_terminal` is `hel-reap-terminal.md`,
//! `sentinel-call` is `sentinel-call.md`).

use runtime::event::{EventKind, Registration};
use runtime::heartbeat::{self, Heartbeat};
use runtime::units;

use crate::review_topics;
use crate::watchers::*;
use crate::{Runner, Settings};

pub mod a;
pub mod b;
pub mod c;
pub mod d;
pub mod e;
pub mod f;
pub mod g;
pub mod h;

/// The topic of the world's halt and drain, for a row that decides from them.
pub const HEARS_WORLD: &[&str] = &[spira_pub::topics::WORLD_STATE];
/// The topics of the scoped stops, overload holds and capacity pauses.
pub const HEARS_STOPS: &[&str] = &[spira_pub::topics::STOPS];
pub const HEARS_WORLD_AND_STOPS: &[&str] =
    &[spira_pub::topics::WORLD_STATE, spira_pub::topics::STOPS];

/// The run-directory entries whose change is said on a topic: a row that watches the directory
/// is not woken by them.
pub fn published_files(s: &Settings) -> Vec<std::path::PathBuf> {
    let run = &s.world.run_dir;
    let mut files = vec![spira_world::halt_stamp_in(run)];
    files.extend(
        spira_world::sysctl::PLANES
            .iter()
            .map(|p| run.join(format!("world.halted.{}", p.name()))),
    );
    files.extend(
        [
            "world.draining",
            "world.reboot-drain",
            "capacity-pause",
            "capacity-pause.d",
            "holds",
            "scoped-stops",
            "gate-yield",
            "noverdict",
            "queue-throttled",
            "lapsed",
        ]
        .map(|f| run.join(f)),
    );
    files
}

/// What a task reads from the store, so the engine can wake it on a change rather than poll.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reads {
    /// No store read.
    None,
    /// The store keys under these prefixes: a change under one wakes the task, which then runs
    /// only at a due time it arms, on a file it declares, on its period if it has one, or when
    /// the in-process sweep finds the store moved.
    Only(&'static [&'static str]),
    /// It reads the store in a way no key prefix states; the reason is in the words.
    Undeclarable(&'static str),
    /// `wakes` as in `Only`; `looks` are side lookups that wake nothing but count as declared.
    Looks {
        wakes: &'static [&'static str],
        looks: &'static [&'static str],
    },
}

impl Reads {
    pub fn prefixes(&self) -> &'static [&'static str] {
        match self {
            Reads::Only(p) => p,
            Reads::Looks { wakes, .. } => wakes,
            Reads::None | Reads::Undeclarable(_) => &[],
        }
    }

    pub fn looks(&self) -> &'static [&'static str] {
        match self {
            Reads::Looks { looks, .. } => looks,
            _ => &[],
        }
    }

    pub fn declared(&self) -> Vec<&'static str> {
        self.prefixes()
            .iter()
            .chain(self.looks())
            .copied()
            .collect()
    }
}

/// Why a row keeps a period (`law-a-task-runs-on-a-cause-never-an-interval`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Duty {
    Heartbeat,
    Sampler,
    Probe,
    Poll,
    /// A pass when no pass of any cause has run for one period; the row keeps every event wake.
    Backstop,
}

/// A row's period and the duty that earns it.
#[derive(Clone, Copy)]
pub struct Period {
    pub duty: Duty,
    pub why: &'static str,
    pub every: fn(&Settings) -> u64,
}

impl Period {
    pub const fn new(duty: Duty, why: &'static str, every: fn(&Settings) -> u64) -> Self {
        Period { duty, why, every }
    }
}

#[derive(Clone, Copy)]
pub struct Task {
    pub name: &'static str,
    pub reads: Reads,
    /// `Signal` is shorthand for every effect of the task on the signal plane; `Work` leaves
    /// each effect on the plane `signal` gives it. A row says which, explicitly.
    pub plane: runtime::Plane,
    /// The task's effects on the signal plane: those whose only act is to page, send mail or
    /// publish a signal, run through a halt; every other effect is held. No signal effect
    /// may write the lifecycle store, start a unit or touch git ([`signal_violations`]).
    pub signal: &'static [&'static str],
    /// The first tick, handed to `Engine::start` each time the process starts: (id, stream, kind).
    pub boot: fn() -> (&'static str, &'static str, EventKind),
    /// The shortest time between two of its ticks, wake or not.
    pub cadence_ms: fn(&Settings) -> u64,
    /// The files and directories it reads, resolved from settings: a change to one wakes it.
    pub files: fn(&Settings) -> Vec<std::path::PathBuf>,
    /// The installed units whose end wakes it, heard on `unit/<name>/ran`, resolved from settings.
    pub units: fn(&Settings) -> Vec<String>,
    /// The forge kinds whose `forge.changed` wakes it.
    pub forge: &'static [runtime::ForgeKind],
    /// The MQTT filters whose messages wake it, each run carrying them in `Ctx::delivered`: the newest
    /// payload of each topic heard since its last run, so a topic it declares states what stands, never one-shot events.
    pub topics: &'static [&'static str],
    /// Its period, for a task whose duty is a period; `None` runs no tick because time passed.
    pub period: Option<Period>,
    /// Every effect or probe name the handler can ask for.
    pub effects: &'static [&'static str],
    /// The runners of the effects this task alone emits; an effect several tasks emit is in `SHARED`.
    pub runners: &'static [(&'static str, Runner)],
    /// Every config key building the task reads, as slices so a wrapped crate's own list joins whole.
    pub keys: &'static [&'static [&'static str]],
    pub build: fn(&Settings) -> Registration,
}

impl Task {
    pub fn stream(&self) -> &'static str {
        (self.boot)().1
    }

    /// The plane a halt reads for this task's effect `name`.
    pub fn plane_of(&self, name: &str) -> runtime::Plane {
        if self.plane == runtime::Plane::Signal
            || self.signal.contains(&name)
            || SIGNAL_EFFECTS.contains(&name)
        {
            runtime::Plane::Signal
        } else {
            runtime::Plane::Work
        }
    }
}

/// A row topic standing for each registered repository's land ref: [`topic_filters`] spells it out.
pub const LAND_REF_TOPICS: &str = "ref/@land";
/// As [`LAND_REF_TOPICS`], for the remote-tracking ref each repository's landings are published to.
pub const PUBLISH_REF_TOPICS: &str = "ref/@publish";
/// Every `spira/` branch of any repository.
pub const SPIRA_BRANCH_TOPICS: &str = "ref/+/refs/heads/spira/#";
/// Every ref of any repository.
pub const ALL_REF_TOPICS: &str = "ref/#";

/// The repository map, which decides whose refs a row reads.
pub fn repo_map_files(s: &Settings) -> Vec<std::path::PathBuf> {
    vec![s.world.repo_map.clone()]
}

/// The MQTT filters row `t` subscribes to. The registry is read when the row is built, so a
/// repository added later is heard from the next restart.
pub fn topic_filters(t: &Task) -> Vec<String> {
    let reg = t
        .topics
        .iter()
        .any(|f| [LAND_REF_TOPICS, PUBLISH_REF_TOPICS].contains(f))
        .then(registry)
        .flatten();
    filters_in(t.topics, reg.as_ref())
}

/// What row `t` subscribes to: its topics, and the end of each unit it declares.
pub fn topics_for(t: &Task, s: &Settings) -> Vec<String> {
    let units = (t.units)(s);
    topic_filters(t)
        .into_iter()
        .chain(units.iter().map(|u| spira_pub::units::filter(u)))
        .collect()
}

fn filters_in(declared: &[&str], reg: Option<&spira_config::repos::Registry>) -> Vec<String> {
    let each =
        |refname: fn(&spira_config::repos::Registry, &str) -> Option<String>| -> Vec<String> {
            let Some(reg) = reg else { return vec![] };
            reg.all()
                .iter()
                .filter_map(|name| Some((name, refname(reg, name)?)))
                .flat_map(|(name, r)| ref_topics(name, &r))
                .collect::<Vec<_>>()
        };
    declared
        .iter()
        .flat_map(|f| match *f {
            LAND_REF_TOPICS => each(spira_config::repos::landref),
            PUBLISH_REF_TOPICS => each(publish_ref),
            other => vec![other.to_string()],
        })
        .collect()
}

/// A name outside `refs/` is a branch or a remote-tracking ref, so both topics are heard.
fn ref_topics(repo: &str, refname: &str) -> Vec<String> {
    let spellings = if refname.starts_with("refs/") {
        vec![refname.to_string()]
    } else {
        vec![
            format!("refs/heads/{refname}"),
            format!("refs/remotes/{refname}"),
        ]
    };
    spellings
        .iter()
        .map(|r| spira_pub::refs::topic(repo, r))
        .collect()
}

/// Each registered repository's `<common>/worktrees`: an entry made or removed there is a tree made or gone.
pub fn worktree_dirs(_: &Settings) -> Vec<std::path::PathBuf> {
    let Ok(home) = spira_config::resolve::locate_home_for_process() else {
        return vec![];
    };
    worktree_dirs_in(&spira_config::repos::Registry::from_env(
        std::env::vars().collect(),
        &home,
    ))
}

fn worktree_dirs_in(reg: &spira_config::repos::Registry) -> Vec<std::path::PathBuf> {
    let mut dirs: Vec<std::path::PathBuf> = vec![];
    for root in reg.all().into_iter().filter_map(|name| reg.root(&name)) {
        let Some((_, common)) = spira_config::git_refs::git_dirs(std::path::Path::new(&root))
        else {
            continue;
        };
        let dir = common.join("worktrees");
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    dirs
}

fn registry() -> Option<spira_config::repos::Registry> {
    let home = spira_config::resolve::locate_home_for_process().ok()?;
    Some(spira_config::repos::Registry::from_env(
        std::env::vars().collect(),
        &home,
    ))
}

/// One path per registered repository, `dir` of its name. Read when the row is built, like [`topic_filters`].
pub fn repo_dirs(dir: impl Fn(&str) -> std::path::PathBuf) -> Vec<std::path::PathBuf> {
    registry()
        .map(|reg| reg.all().iter().map(|n| dir(n)).collect())
        .unwrap_or_default()
}

fn repo_roots() -> Vec<std::path::PathBuf> {
    let Some(reg) = registry() else { return vec![] };
    reg.all()
        .iter()
        .filter_map(|n| reg.root(n))
        .map(std::path::PathBuf::from)
        .collect()
}

/// The object directory and its `pack` directory of each registered repository and of the wiki checkout.
pub fn object_dirs(s: &Settings) -> Vec<std::path::PathBuf> {
    let wiki = Some(s.world.wiki.clone()).filter(|w| !w.as_os_str().is_empty());
    let mut dirs: Vec<std::path::PathBuf> = vec![];
    for root in repo_roots().into_iter().chain(wiki) {
        let Some((_, common)) = spira_config::git_refs::git_dirs(&root) else {
            continue;
        };
        for dir in [common.join("objects"), common.join("objects/pack")] {
            if !dirs.contains(&dir) {
                dirs.push(dir);
            }
        }
    }
    dirs
}

/// The directory holding the running release, where the `current` link is renamed over on a release.
pub fn release_dirs(_: &Settings) -> Vec<std::path::PathBuf> {
    let Some(own) = std::env::var(spira_config::RELEASE_ENV)
        .ok()
        .filter(|r| !r.is_empty())
    else {
        return vec![];
    };
    let own = std::path::PathBuf::from(own);
    let mut dirs: Vec<std::path::PathBuf> = vec![];
    for path in [Some(own.clone()), std::fs::canonicalize(&own).ok()]
        .into_iter()
        .flatten()
    {
        if let Some(parent) = path
            .parent()
            .map(std::path::Path::to_path_buf)
            .filter(|p| !dirs.contains(p))
        {
            dirs.push(parent);
        }
    }
    dirs
}

/// `root` and every directory below it down to `depth` levels.
pub fn dirs_to_depth(root: &std::path::Path, depth: usize) -> Vec<std::path::PathBuf> {
    let mut out = vec![root.to_path_buf()];
    let mut level = vec![root.to_path_buf()];
    for _ in 0..depth {
        level = level.iter().flat_map(|d| subdirs(d)).collect();
        out.extend(level.iter().cloned());
    }
    out
}

/// The remote-tracking ref a repository's landings are published to, as `remote/branch`.
fn publish_ref(reg: &spira_config::repos::Registry, name: &str) -> Option<String> {
    spira_config::repos::publish_forge(reg, name, &std::collections::BTreeMap::new())
        .map(|(remote, branch)| format!("{remote}/{branch}"))
}

/// The repository map, the suspension declarations, and the directory a diagnosing agent's verdict lands in.
fn reconciler_files(s: &Settings) -> Vec<std::path::PathBuf> {
    let verdicts = spira_config::hold_diagnosis::dir(&s.world.run_dir);
    repo_map_files(s)
        .into_iter()
        .chain(
            s.reconciler
                .values
                .get("SPIRA_CTRL")
                .map(std::path::PathBuf::from),
        )
        .chain([verdicts])
        .collect()
}

/// Every directory under `root`, `root` first, outside any `.git`; empty when `root` is not a directory.
fn dirs_under(root: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = vec![];
    let mut todo = vec![root.to_path_buf()];
    while let Some(dir) = todo.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        todo.extend(
            entries
                .flatten()
                .filter(|e| e.file_name() != ".git" && e.file_type().is_ok_and(|t| t.is_dir()))
                .map(|e| e.path()),
        );
        out.push(dir);
    }
    out.sort();
    out
}

fn subdirs(root: &std::path::Path) -> Vec<std::path::PathBuf> {
    std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect()
}

/// The design pages' directories: the projects directory and each project's `designs`.
fn design_dirs(s: &Settings) -> Vec<std::path::PathBuf> {
    let projects = s.world.wiki.join("wiki/projects");
    std::iter::once(projects.clone())
        .chain(subdirs(&projects).into_iter().map(|p| p.join("designs")))
        .collect()
}

/// Each mailbox's `new` and `cur`, and the mail root, so a mailbox made later is heard.
fn mail_dirs(s: &Settings) -> Vec<std::path::PathBuf> {
    std::iter::once(s.world.mail.clone())
        .chain(
            subdirs(&s.world.mail)
                .into_iter()
                .flat_map(|b| [b.join("new"), b.join("cur")]),
        )
        .collect()
}

/// The brain checkout: every directory outside `.git`, and the two files a commit or an add moves.
fn brain_files(s: &Settings) -> Vec<std::path::PathBuf> {
    if s.world.wiki.as_os_str().is_empty() {
        return vec![];
    }
    let mut files = dirs_under(&s.world.wiki);
    files.extend(["HEAD", "index"].map(|f| s.world.wiki.join(".git").join(f)));
    files
}

/// The files the bead sweep decides from besides the store: each repo's integrations record, the repo map.
fn bead_sweep_files(s: &Settings) -> Vec<std::path::PathBuf> {
    let mut files = vec![s.world.repo_map.clone()];
    files.extend(
        subdirs(&s.world.queue_dir)
            .into_iter()
            .map(|d| d.join("integrations")),
    );
    files
}

/// The release's activation lock, closed when an activation ends.
fn writer_grants_files(s: &Settings) -> Vec<std::path::PathBuf> {
    vec![s
        .world
        .run_dir
        .join("release")
        .join(release::waiting::RECORD)]
}

/// The files an override pass depends on: the declared specs and each config layer.
fn overrides_files(s: &Settings) -> Vec<std::path::PathBuf> {
    let layers = spira_config::process::spec().unwrap_or_default();
    std::iter::once(s.world.overrides_dir.clone())
        .chain(
            layers
                .split(':')
                .filter(|l| !l.is_empty())
                .map(std::path::PathBuf::from),
        )
        .collect()
}

/// The service's own tasks: the heartbeat and the watchers under `watchers/`.
pub static CORE: &[Task] = &[
    // Period: an off-box liveness ping, which only the clock can say is due.
    Task { name: heartbeat::NAME, reads: Reads::None, plane: runtime::Plane::Work, signal: &[], boot: Heartbeat::boot, cadence_ms: |s| s.heartbeat_secs * 1000, files: |_| vec![], units: |_| vec![], forge: &[], topics: &[], period: Some(Period::new(Duty::Heartbeat, "an off-box liveness ping that only the clock says is due", |s| s.heartbeat_secs * 1000)), effects: &[heartbeat::PING], runners: &[(heartbeat::PING, |e, _, s| e.ping(s))], keys: &[&["SPIRA_RUNTIME_HEARTBEAT_URL", "SPIRA_RUNTIME_HEARTBEAT_SECS"]], build: |s| Heartbeat { interval_ms: s.heartbeat_secs * 1000, ping_deadline_ms: s.ping_deadline_ms() }.registration() },
    Task { name: deploy_verdict::NAME, reads: Reads::None, plane: runtime::Plane::Work, signal: &[deploy_verdict::OPERATOR_NOTE], boot: deploy_verdict::DeployVerdict::boot, cadence_ms: |_| deploy_verdict::CADENCE_MS, files: |_| vec![], units: |_| vec![], forge: &[runtime::ForgeKind::Push, runtime::ForgeKind::Check], topics: &[], period: None, effects: &[deploy_verdict::OBSERVE, deploy_verdict::OPERATOR_NOTE, WATCH_PUBLISH], runners: &[(deploy_verdict::OBSERVE, |e, _, s| e.world.pr_snapshot(&e.forge, &s.input)), (deploy_verdict::OPERATOR_NOTE, |e, _, s| e.operator_note(&s.input))], keys: &[&["SPIRA_PR_DEPLOY_GIVEUP"]], build: |s| s.deploy_verdict.clone().registration() },
    Task { name: cr_cadence::NAME, reads: Reads::None, plane: runtime::Plane::Work, signal: &[], boot: cr_cadence::CrCadence::boot, cadence_ms: |s| s.cr_cadence.interval_ms, files: |s| dirs_to_depth(&s.world.run_dir.join("cr"), 1), units: |_| vec![], forge: &[], topics: &[], period: None, effects: &[cr_cadence::OBSERVE, cr_cadence::OPEN, WATCH_PUBLISH], runners: &[(cr_cadence::OBSERVE, |e, _, s| {
        e.watch_track(&s.input);
        e.world.cr_cadence_snapshot(&s.input)
    }), (cr_cadence::OPEN, |e, _, _| e.world.cr_open())], keys: &[&["SPIRA_RUNTIME_CR_CADENCE_SECS", "SPIRA_CR_TZ", "SPIRA_CR_OPEN_HOUR", "SPIRA_CR_STALE_DAYS"]], build: |s| s.cr_cadence.clone().registration() },
    Task { name: margin_comments::NAME, reads: Reads::None, plane: runtime::Plane::Work, signal: &[], boot: margin_comments::MarginComments::boot, cadence_ms: |s| s.sweep_secs * 1000, files: |_| vec![], units: |_| vec![], forge: &[], topics: &[], period: None, effects: &[margin_comments::DELIVER, margin_comments::PUBLISH, WATCH_PUBLISH], runners: &[(margin_comments::DELIVER, |e, _, s| e.world.margin_deliver(&|t, v| review_topics::say(&e.dial, t, v), &s.input)), (margin_comments::PUBLISH, |e, _, s| e.world.margin_publish(&|t, v| review_topics::say(&e.dial, t, v), &s.input))], keys: &[&["SPIRA_RUNTIME_SWEEP_SECS"]], build: |s| margin_comments::MarginComments { sweep_ms: s.sweep_secs * 1000 }.registration() },
    Task { name: forge_hook::NAME, reads: Reads::None, plane: runtime::Plane::Work, signal: &[], boot: forge_hook::ForgeHook::boot, cadence_ms: |s| s.sweep_secs * 1000, files: |_| vec![], units: |_| vec![], forge: &[], topics: &[], period: None, effects: &[forge_hook::FUNNEL_RETURNED, WATCH_PUBLISH], runners: &[(forge_hook::FUNNEL_RETURNED, |e, _, _| e.funnel_returned())], keys: &[&["SPIRA_RUNTIME_SWEEP_SECS"]], build: |_| forge_hook::ForgeHook.registration() },
    Task { name: asks::NAME, reads: Reads::Looks { wakes: &["planning/", "lifecycle/"], looks: &["readiness/"] }, plane: runtime::Plane::Work, signal: &[], boot: asks::Asks::boot, cadence_ms: |s| s.sweep_secs * 1000, files: design_dirs, units: |_| vec![], forge: &[], topics: &[], period: None, effects: &[asks::OBSERVE, WATCH_PUBLISH], runners: &[(asks::OBSERVE, |e, _, s| {
        e.watch_track(&s.input);
        e.world.asks_snapshot()
    })], keys: &[&["SPIRA_RUNTIME_SWEEP_SECS"]], build: |s| asks::Asks { interval_ms: s.sweep_secs * 1000 }.registration() },
    Task { name: design_asks::NAME, reads: Reads::Only(&["planning/", "lifecycle/"]), plane: runtime::Plane::Work, signal: &[], boot: design_asks::DesignAsks::boot, cadence_ms: |s| s.design_asks.interval_ms, files: |s| design_dirs(s).into_iter().chain(mail_dirs(s)).collect(), units: |_| vec![], forge: &[], topics: &[], period: None, effects: &[design_asks::OBSERVE, WATCH_PUBLISH], runners: &[(design_asks::OBSERVE, |e, _, s| {
        e.watch_track(&s.input);
        e.world.design_asks_snapshot()
    })], keys: &[&["SPIRA_RUNTIME_DESIGN_ASKS_SECS"]], build: |s| s.design_asks.clone().registration() },
    Task { name: brain_dirty::NAME, reads: Reads::None, plane: runtime::Plane::Work, signal: &[], boot: brain_dirty::BrainDirty::boot, cadence_ms: |s| s.brain_dirty.interval_ms, files: brain_files, units: |_| vec![], forge: &[], topics: &[], period: None, effects: &[brain_dirty::OBSERVE, WATCH_PUBLISH], runners: &[(brain_dirty::OBSERVE, |e, _, s| {
        e.watch_track(&s.input);
        e.world.brain_dirty_snapshot()
    })], keys: &[&["SPIRA_RUNTIME_BRAIN_DIRTY_SECS", "SPIRA_BRAIN_DIRTY_AGE"]], build: |s| s.brain_dirty.clone().registration() },
    Task { name: writer_grants::NAME, reads: Reads::None, plane: runtime::Plane::Work, signal: &[], boot: writer_grants::WriterGrants::boot, cadence_ms: |s| s.writer_grants.interval_ms, files: writer_grants_files, units: |_| vec![], forge: &[], topics: &[spira_pub::topics::SERVE_LC, spira_pub::topics::WRITER_GRANTS], period: None, effects: &[writer_grants::OBSERVE, WATCH_PUBLISH], runners: &[(writer_grants::OBSERVE, |e, _, s| {
        e.watch_track(&s.input);
        e.world.writer_grants_snapshot()
    })], keys: &[&["SPIRA_RUNTIME_WRITER_GRANTS_SECS"]], build: |s| s.writer_grants.clone().registration() },
    Task { name: wake_audit::NAME, reads: Reads::Only(&["task-reads/"]), plane: runtime::Plane::Work, signal: &[], boot: wake_audit::WakeAudit::boot, cadence_ms: |s| s.sweep_secs * 1000, files: |_| vec![], units: |_| vec![], forge: &[], topics: &[], period: None, effects: &[wake_audit::READS, WATCH_PUBLISH], runners: &[(wake_audit::READS, |e, _, s| {
        e.watch_track(&s.input);
        e.world.task_reads_undeclared()
    })], keys: &[&["SPIRA_RUNTIME_SWEEP_SECS"]], build: |s| wake_audit::WakeAudit { interval_ms: s.sweep_secs * 1000 }.registration() },
    Task { name: supersede_duty::NAME, reads: Reads::Looks { wakes: &["lifecycle/", "readiness/"], looks: &["locks/lifecycle/", "planning/"] }, plane: runtime::Plane::Work, signal: &[], boot: supersede_duty::SupersedeDuty::boot, cadence_ms: |s| s.supersede_duty.interval_ms, files: |_| vec![], units: |_| vec![], forge: &[], topics: &[], period: None, effects: &[supersede_duty::OBSERVE, supersede_duty::ACT, WATCH_PUBLISH], runners: &[(supersede_duty::OBSERVE, |e, _, s| {
        let asked: supersede_duty::Asked = serde_json::from_str(&s.input).unwrap_or_default();
        e.watch_track(&asked.watch);
        e.world.supersede_snapshot(&serde_json::to_string(&asked.known).unwrap_or_default())
    }), (supersede_duty::ACT, |e, _, s| e.world.supersede_act(&s.input))], keys: &[&["SPIRA_RUNTIME_SUPERSEDE_DUTY_SECS"]], build: |s| s.supersede_duty.clone().registration() },
    Task { name: skuld_drafts::NAME, reads: Reads::Looks { wakes: &["lifecycle/", "planning/"], looks: &["locks/lifecycle/"] }, plane: runtime::Plane::Work, signal: &[], boot: skuld_drafts::SkuldDrafts::boot, cadence_ms: |_| skuld_drafts::CADENCE_MS, files: |_| vec![], units: |_| vec![], forge: &[], topics: &[], period: None, effects: &[skuld_drafts::OBSERVE, WATCH_PUBLISH], runners: &[(skuld_drafts::OBSERVE, |e, _, s| {
        let asked: skuld_drafts::Asked = serde_json::from_str(&s.input).unwrap_or_default();
        e.watch_track(if asked.watch.is_empty() { &s.input } else { &asked.watch });
        e.world.skuld_drafts_snapshot(&s.input)
    })], keys: &[&["SPIRA_SKULD_LABEL", "SPIRA_STEWARD_DEADLINE_SECS"]], build: |_| skuld_drafts::SkuldDrafts.registration() },
    Task { name: steward_change::NAME, reads: Reads::Looks { wakes: &["lifecycle/", "planning/", "facts/"], looks: &["locks/lifecycle/", "readiness/"] }, plane: runtime::Plane::Work, signal: &[], boot: steward_change::StewardChange::boot, cadence_ms: |_| steward_change::CADENCE_MS, files: |_| vec![], units: |_| vec![], forge: &[], topics: &[], period: None, effects: &[steward_change::OBSERVE, steward_change::ACT, WATCH_PUBLISH], runners: &[(steward_change::OBSERVE, |e, _, s| {
        let asked: steward_change::Asked = serde_json::from_str(&s.input).unwrap_or_default();
        e.watch_track(if asked.watch.is_empty() { &s.input } else { &asked.watch });
        e.world.steward_change_observe(&asked)
    }), (steward_change::ACT, |e, _, s| e.world.steward_change_act(&s.input))], keys: &[&["SPIRA_STEWARD_DEADLINE_SECS"]], build: |_| steward_change::StewardChange.registration() },
    Task { name: claim_count::NAME, reads: Reads::Looks { wakes: &["lifecycle/", "readiness/"], looks: &["locks/lifecycle/"] }, plane: runtime::Plane::Work, signal: &[], boot: claim_count::ClaimCount::boot, cadence_ms: |s| s.claim_count.interval_ms, files: |_| vec![], units: |_| vec![], forge: &[], topics: &[], period: None, effects: &[claim_count::OBSERVE, WATCH_PUBLISH], runners: &[(claim_count::OBSERVE, |e, _, s| {
        e.watch_track(&s.input);
        e.world.claim_count_snapshot()
    })], keys: &[&["SPIRA_RUNTIME_CLAIM_COUNT_SECS", "SPIRA_CLAIM_PAGE_EVERY"]], build: |s| s.claim_count.clone().registration() },
    Task { name: bead_sweep::NAME, reads: Reads::Looks { wakes: &["lifecycle/", "readiness/", "planning/"], looks: &["locks/lifecycle/"] }, plane: runtime::Plane::Work, signal: &[], boot: bead_sweep::BeadSweep::boot, cadence_ms: |s| s.bead_sweep.interval_ms, files: bead_sweep_files, units: |_| vec![], forge: &[], topics: HEARS_STOPS, period: None, effects: &[bead_sweep::OBSERVE, bead_sweep::REPAIR, WATCH_PUBLISH], runners: &[(bead_sweep::OBSERVE, |e, _, s| {
        e.watch_track(&s.input);
        e.world.sweep_snapshot()
    }), (bead_sweep::REPAIR, |e, _, s| e.world.sweep_repair(&s.input))], keys: &[&["SPIRA_RUNTIME_BEAD_SWEEP_SECS", "SPIRA_BEAD_SWEEP_HOLD_MIN", "SPIRA_BEAD_SWEEP_REWORK_MIN", "SPIRA_BEAD_SWEEP_CERT_MIN", "SPIRA_BEAD_SWEEP_WAIT_MIN", "SPIRA_BEAD_SWEEP_BATCH_MIN", "SPIRA_SCOPED_STOP_REVIEW_SECS"]], build: |s| s.bead_sweep.clone().registration() },
    Task { name: publish_backlog::NAME, reads: Reads::None, plane: runtime::Plane::Work, signal: &[], boot: publish_backlog::PublishBacklog::boot, cadence_ms: |s| s.publish_backlog.interval_ms, files: repo_map_files, units: |_| vec![], forge: &[], topics: &[LAND_REF_TOPICS, PUBLISH_REF_TOPICS], period: None, effects: &[publish_backlog::OBSERVE, WATCH_PUBLISH], runners: &[(publish_backlog::OBSERVE, |e, _, s| {
        e.watch_track(&s.input);
        e.world.publish_backlog_snapshot(&e.refs)
    })], keys: &[&["SPIRA_RUNTIME_PUBLISH_BACKLOG_SECS", "SPIRA_RUNTIME_PUBLISH_BACKLOG_RECHECK_SECS", "SPIRA_LOCAL_BACKLOG_COUNT", "SPIRA_LOCAL_BACKLOG_AGE"]], build: |s| s.publish_backlog.clone().registration() },
    Task { name: overrides::NAME, reads: Reads::None, plane: runtime::Plane::Work, signal: &[], boot: overrides::Overrides::boot, cadence_ms: |s| s.overrides.interval_ms, files: overrides_files, units: |_| vec![a::sentinel_pass::LANDING_RUN_UNIT.to_string()], forge: &[], topics: &[], period: None, effects: &[overrides::APPLY, WATCH_PUBLISH], runners: &[(overrides::APPLY, |e, _, s| e.world.overrides_apply(&s.input, &e.overrides_held))], keys: &[&["SPIRA_RUNTIME_OVERRIDES_SECS", "SPIRA_OVERRIDES"]], build: |s| s.overrides.clone().registration() },
    Task { name: readiness_dependents::NAME, reads: Reads::Looks { wakes: &["lifecycle/"], looks: &["planning/", "readiness/"] }, plane: runtime::Plane::Work, signal: &[], boot: readiness_dependents::ReadinessDependents::boot, cadence_ms: |s| s.readiness_dependents.interval_ms, files: |_| vec![], units: |_| vec![], forge: &[], topics: &[], period: None, effects: &[readiness_dependents::LOOK, readiness_dependents::RUN], runners: &[(readiness_dependents::LOOK, |e, _, s| e.world.readiness_look(&s.input)), (readiness_dependents::RUN, |e, _, s| e.world.readiness_dependents(&s.input))], keys: &[&["SPIRA_RUNTIME_READINESS_DEPENDENTS_SECS"]], build: |s| s.readiness_dependents.clone().registration() },
    Task { name: reconciler::NAME, reads: Reads::Looks { wakes: &["lifecycle/", "readiness/", "batches/", "planning/", "gates/", "deliveries/"], looks: &["locks/lifecycle/", "history/", "facts/"] }, plane: runtime::Plane::Work, signal: &[], boot: reconciler::Reconciler::boot, cadence_ms: |_| 0, files: |s| reconciler_files(s).into_iter().chain(crate::row_host::files(s)).collect(), units: |_| vec!["*".to_string()], forge: &[runtime::ForgeKind::JobQueued, runtime::ForgeKind::JobLeftQueue], topics: &[LAND_REF_TOPICS, SPIRA_BRANCH_TOPICS], period: Some(Period::new(Duty::Backstop, "finds what a lost or unpublished event hid, including free disk and untagged images, which no event reports", |s| s.reconciler_backstop_secs * 1000)), effects: &[reconciler_rows::PASS], runners: &[(reconciler_rows::PASS, |e, _, s| e.reconciler_rows_pass(&s.input))], keys: &[&["SPIRA_RUNTIME_RECONCILER_BACKSTOP_SECS", "SPIRA_RUNES", "SPIRA_STRANDED_RUNNER_MIN_AGE", "SPIRA_LC_PASSWORD_FILE"], ::reconciler::Config::KEYS, ::reconciler_engine::table::EngineConfig::KEYS], build: |s| reconciler_rows::hosting(s) },
    Task { name: standing::hold_sweep::NAME, reads: Reads::Looks { wakes: &["lifecycle/", "readiness/", "planning/"], looks: &["locks/lifecycle/", "history/", "deliveries/", "asks/"] }, plane: runtime::Plane::Work, signal: &[], boot: standing::hold_sweep::HoldSweep::boot, cadence_ms: |_| 0, files: |s| vec![spira_config::hold_diagnosis::dir(&s.world.run_dir)], units: |_| vec![], forge: &[], topics: &[SPIRA_BRANCH_TOPICS], period: None, effects: &[standing::hold_sweep::OBSERVE, standing::hold_sweep::RECORD], runners: &[(standing::hold_sweep::OBSERVE, |e, _, s| e.hold_sweep_observe(&s.input)), (standing::hold_sweep::RECORD, |e, _, s| e.hold_sweep_record(&s.input))], keys: &[&["SPIRA_RUNES", "SPIRA_STRANDED_RUNNER_MIN_AGE", "SPIRA_LC_PASSWORD_FILE"], ::reconciler::Config::KEYS], build: |s| standing::hold_sweep::HoldSweep { values: s.reconciler.values.clone() }.registration() },
    Task { name: standing::suspension_reminders::NAME, reads: Reads::Looks { wakes: &["lifecycle/"], looks: &["deliveries/", "readiness/", "locks/lifecycle/"] }, plane: runtime::Plane::Work, signal: &[], boot: standing::suspension_reminders::SuspensionReminders::boot, cadence_ms: |_| 0, files: |s| s.reconciler.values.get("SPIRA_CTRL").map(std::path::PathBuf::from).into_iter().collect(), units: |_| vec![], forge: &[], topics: &[], period: None, effects: &[standing::suspension_reminders::OBSERVE, standing::suspension_reminders::MAIL], runners: &[(standing::suspension_reminders::OBSERVE, |e, _, s| e.suspension_reminders_observe(&s.input)), (standing::suspension_reminders::MAIL, |e, k, s| e.suspension_reminder_mail(k, &s.input))], keys: &[&["SPIRA_RUNES", "SPIRA_STRANDED_RUNNER_MIN_AGE", "SPIRA_LC_PASSWORD_FILE"], ::reconciler::Config::KEYS], build: |s| standing::suspension_reminders::SuspensionReminders { values: s.reconciler.values.clone() }.registration() },
    // Wakes on its store prefixes and file, and on the deadlines each look arms; each look appends one backlog sample to the baseline.
    Task { name: reconciler_flow::NAME, reads: Reads::Looks { wakes: &["lifecycle/", "planning/"], looks: &["readiness/", "locks/lifecycle/"] }, plane: runtime::Plane::Work, signal: &[], boot: reconciler_flow::ReconcilerFlow::boot, cadence_ms: |s| s.reconciler_flow.look_gap_ms, files: |s| vec![s.world.run_dir.join("tsd/.bead-stage-checkpoint-lifecycle.json"), tsd::family_path(&s.world.run_dir, "slots")], units: |_| vec![], forge: &[], topics: HEARS_WORLD, period: None, effects: &[reconciler_flow::OBSERVE, reconciler_flow::STATUS, reconciler_flow::MAIL], runners: &[(reconciler_flow::OBSERVE, |e, _, s| e.world.flow_snapshot(&s.input)), (reconciler_flow::STATUS, |e, _, s| e.world.flow_status(&s.input)), (reconciler_flow::MAIL, |e, _, s| e.concierge_note(&s.input))], keys: &[&["SPIRA_RUNTIME_RECONCILER_BACKSTOP_SECS", "SPIRA_FLOW_WINDOW_HOURS", "SPIRA_FLOW_BASELINE_HOURS", "SPIRA_FLOW_GRACE_SECS", "SPIRA_FLOW_UNOBSERVABLE_GRACE_SECS", "SPIRA_FLOW_REWORK_WINDOW_HOURS", "SPIRA_FLOW_SENTINEL_PERIOD_SECS", "SPIRA_RECONCILER_SHADOW_KINDS"]], build: |s| s.reconciler_flow.clone().registration() },
];

/// Every family's slice, in boot order. A new family file under `tasks/` joins here.
pub static FAMILIES: &[&[Task]] = &[
    CORE,
    a::TASKS,
    b::TASKS,
    c::TASKS,
    d::TASKS,
    e::TASKS,
    f::TASKS,
    g::TASKS,
    h::TASKS,
];

/// The prefixes every `Only` row declares, each once: what the store's projection must keep current.
pub fn watched_prefixes() -> Vec<&'static str> {
    prefixes_of(self::all())
}

fn prefixes_of<'a>(rows: impl Iterator<Item = &'a Task>) -> Vec<&'static str> {
    let mut all: Vec<&'static str> = rows
        .flat_map(|t| t.reads.prefixes().iter().copied())
        .collect();
    all.sort_unstable();
    all.dedup();
    all
}

/// Every file and directory any row declares under `s`, each once: what the files source must watch.
pub fn watched_files(s: &Settings) -> Vec<std::path::PathBuf> {
    files_of(self::all(), s)
}

/// Every forge kind any row declares: what the forge source admits.
pub fn forge_kinds(s: &Settings) -> std::collections::BTreeSet<runtime::ForgeKind> {
    self::all()
        .flat_map(|t| t.forge.iter().copied())
        .chain(crate::row_host::forge_kinds(s))
        .collect()
}

/// Every topic filter any row declares, each once: what the `topic.changed` source subscribes to.
pub fn declared_topics(s: &Settings) -> Vec<String> {
    let mut all: Vec<String> = self::all().flat_map(|t| topics_for(t, s)).collect();
    all.sort_unstable();
    all.dedup();
    all
}

pub fn topics_of<'a>(rows: impl Iterator<Item = &'a Task>) -> Vec<String> {
    let mut all: Vec<String> = rows.flat_map(topic_filters).collect();
    all.sort_unstable();
    all.dedup();
    all
}

fn files_of<'a>(rows: impl Iterator<Item = &'a Task>, s: &Settings) -> Vec<std::path::PathBuf> {
    let mut all: Vec<std::path::PathBuf> = rows.flat_map(|t| (t.files)(s)).collect();
    all.sort_unstable();
    all.dedup();
    all
}

/// Every task in every family, in `FAMILIES` order.
pub fn all() -> impl Iterator<Item = &'static Task> {
    FAMILIES.iter().flat_map(|f| f.iter())
}

/// The page for task `name` among [`CONTRACT_PAGES`]: `.` and `_` become `-`, so
/// `intake.kit_bump` is `intake-kit-bump` (the file `intake-kit-bump.md`). Task names are
/// otherwise already page names.
pub fn contract_page(name: &str) -> String {
    name.replace(['.', '_'], "-")
}

/// Every task contract page, by basename without `.md`: the listing of the brain's
/// `wiki/projects/spira/designs/tasks/` at brain commit f0573d98, less its hub
/// (`task-contracts`) and `retired`. Copied here because tests run in the test sandbox, which
/// hides the home the brain lives in. A contract added there is added here in the commit that
/// adds its task. The three `source-*` pages are the sources in `tasks::g`, not rows.
pub const CONTRACT_PAGES: &[&str] = &[
    "asks-moot",
    "asks-verify",
    "batcher-forge",
    "batcher-local",
    "cockpit-tier-5s",
    "cockpit-tier-600s",
    "cockpit-tier-60s",
    "gate-worker",
    "hel-reap-stale",
    "hel-reap-terminal",
    "hel-sweep",
    "inbox-notify",
    "incident-alarms",
    "incident-probe",
    "incident-settle",
    "intake-filings",
    "intake-gh",
    "intake-kit-bump",
    "landing",
    "lc-ship",
    "mail-answers",
    "mail-tidy",
    "persona-ops",
    "publish",
    "queue-step",
    "content-close",
    "heimdall-watch",
    "lifecycle-section",
    "reconciler",
    "sentinel-call",
    "sentinel-pass",
    "sift",
    "source-mail-arrived",
    "source-submission",
    "source-unit-ran",
    "submission-provision",
    "sweep-archive",
    "sweep-reclaim",
    "sweep-target",
    "sweep-tsd",
    "trigger-groom",
    "trigger-mimir",
    "trigger-warden",
    "watch-backup-age",
    "watch-ci-spill",
    "watch-mend",
    "watch-off-box",
    "watch-pass-rate",
    "watch-perf",
    "watch-refusals",
    "watch-runtime",
    "watch-skew",
    "watch-sop-lint",
    "watch-tower",
];

/// Each task name and each stream claimed by more than one row across `families`.
pub fn clashes(families: &[&[Task]]) -> Vec<String> {
    let mut names = std::collections::BTreeMap::<&str, usize>::new();
    let mut streams = std::collections::BTreeMap::<&str, usize>::new();
    for t in families.iter().flat_map(|f| f.iter()) {
        *names.entry(t.name).or_default() += 1;
        *streams.entry(t.stream()).or_default() += 1;
    }
    let twice = |kind: &str, m: std::collections::BTreeMap<&str, usize>| {
        m.into_iter()
            .filter(|(_, n)| *n > 1)
            .map(|(k, n)| format!("{kind} {k} x{n}"))
            .collect::<Vec<_>>()
    };
    let mut out = twice("name", names);
    out.extend(twice("stream", streams));
    out
}

/// Effects more than one task emits: the watch publish, and the unit manager's verbs
/// (`runtime::units::EFFECTS`), each run on `Effects::units`.
pub static SHARED: &[(&str, Runner)] = &[
    (WATCH_PUBLISH, |e, _, s| e.watch_publish(&s.input)),
    (units::UNIT_START, |e, _, s| e.unit(s)),
    (units::UNIT_STOP, |e, _, s| e.unit(s)),
    (units::UNIT_RESTART, |e, _, s| e.unit(s)),
    (units::UNIT_FACTS, |e, _, s| e.unit(s)),
    (units::UNIT_START_INSTALLED, |e, _, s| e.unit(s)),
];

/// Effects that run through a halt whichever task asks for them: a watch topic is how a stopped
/// world still reaches the Concierge.
pub const SIGNAL_EFFECTS: &[&str] = &[WATCH_PUBLISH];

/// Every effect on the signal plane, with what its runner touches. Reviewed by hand against
/// the runner: each pages, sends mail, wakes a reader or publishes (or, for a
/// `Signal` task, reads), and none writes the lifecycle store, starts a unit or touches git.
/// A signal effect missing here is one [`signal_violations`] reports.
pub const SIGNAL_SAFE: &[(&str, &str)] = &[
    (
        WATCH_PUBLISH,
        "publishes a watch row's conditions to watch/<row>/<subject> on the broker",
    ),
    (
        g::mail_wake::OBSERVE,
        "reads each mailbox's unread age and count",
    ),
    (
        g::mail_wake::WAKE,
        "runs the mailbox reader's own wake command through the process port",
    ),
    (
        e::incident_probe::OBSERVE,
        "reads the newest probe attempt under the run dir",
    ),
    (
        e::incident_probe::SEND,
        "mails the probe through the mail store (bdq); refuses any other mailbox",
    ),
    (
        b::incident_alarms::PAGE,
        "pages: mail send of an operator ask, the maildir fallback when it fails",
    ),
    (
        b::incident_alarms::FLOOR_ASK,
        "pages the floor ask through the same delivery",
    ),
    (
        e::inbox_notify::ASK,
        "mails the operator a question (watchd send)",
    ),
    (
        e::inbox_notify::CONCIERGE_NOTE,
        "mails the Concierge a note (watchd send)",
    ),
    (
        deploy_verdict::OPERATOR_NOTE,
        "mails the operator a note (mail send)",
    ),
    (
        g::concierge_ensure::ALERT,
        "mails the operator an alert (alert::send)",
    ),
    (e::watch_backup_age::MAIL, "mails an alert (alert::send)"),
    (e::watch_pass_rate::MAIL, "mails an alert (alert::send)"),
    (e::watch_store_unit::MAIL, "mails an alert (alert::send)"),
];

/// Every signal-plane effect of `rows` that is a unit verb or is not reviewed in
/// [`SIGNAL_SAFE`]: a halt would let it do the world's work.
pub fn signal_violations<'a>(rows: impl Iterator<Item = &'a Task>) -> Vec<String> {
    let safe: Vec<&str> = SIGNAL_SAFE.iter().map(|(n, _)| *n).collect();
    let mut out = vec![];
    for t in rows {
        for e in t
            .effects
            .iter()
            .chain(t.signal)
            .filter(|e| t.plane_of(e) == runtime::Plane::Signal)
        {
            if units::EFFECTS.contains(e) {
                out.push(format!(
                    "{}: {e} is a unit verb on the signal plane",
                    t.name
                ));
            } else if !safe.contains(e) {
                out.push(format!(
                    "{}: {e} is on the signal plane but SIGNAL_SAFE does not clear it",
                    t.name
                ));
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

/// Every runner by effect name. A name owned twice keeps the first; `owners` shows the clash.
pub fn routes() -> std::collections::BTreeMap<&'static str, Runner> {
    let mut out = std::collections::BTreeMap::new();
    for (name, r) in all().flat_map(|t| t.runners.iter()).chain(SHARED) {
        out.entry(*name).or_insert(*r);
    }
    out
}

/// Each effect name with how many places supply its runner.
pub fn owners() -> std::collections::BTreeMap<&'static str, usize> {
    let mut out = std::collections::BTreeMap::new();
    for (name, _) in all().flat_map(|t| t.runners.iter()).chain(SHARED) {
        *out.entry(*name).or_default() += 1;
    }
    out
}

/// The boot ticks of every task, in `all()` order.
pub fn boots() -> Vec<(&'static str, &'static str, EventKind)> {
    all().map(|t| (t.boot)()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use runtime::taskrig::TaskRig;

    /// Every `pub const NAME` declared by a module under `watchers/`, read from the source so the
    /// list does not come from the table it checks.
    fn watcher_names() -> Vec<String> {
        let dir = testkit::manifest_dir().join("src/watchers");
        let mut out = vec![];
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let src = std::fs::read_to_string(e.path()).unwrap();
            for line in src.lines() {
                if let Some(rest) = line.strip_prefix("pub const NAME: &str = \"") {
                    out.push(rest.trim_end_matches("\";").to_string());
                }
            }
        }
        out.sort();
        out
    }

    /// Whether watching `path` watches refs: it is under a `refs/` directory of a git dir, is a
    /// `packed-refs`, or is a git dir, whose entries `packed-refs` is one of.
    fn watches_refs(path: &std::path::Path) -> bool {
        let text = path.to_string_lossy();
        text.contains("/.git/refs") || text.ends_with("/packed-refs") || text.ends_with("/.git")
        // not a path: fragments of one
    }

    #[test_id(t7f5awu)]
    #[test]
    fn no_registered_rows_files_watch_a_ref_directory_or_packed_refs() {
        let (s, tree) = settings_over_a_tree();
        let repo = tree.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        for args in [
            vec!["init", "-q", "-b", "main"],
            vec![
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.invalid",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "x",
            ],
            vec!["branch", "spira/sp-x"],
            vec!["pack-refs", "--all"],
        ] {
            assert!(std::process::Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(&args)
                .status()
                .unwrap()
                .success());
        }
        let map = tree.path().join("repos.map");
        std::fs::write(&map, format!("planted|{}|push|main||\n", repo.display())).unwrap();
        let toml = spira_config::process::fixture_toml(
            tree.path(),
            &[
                ("SPIRA_REPO_MAP", map.to_str().unwrap()),
                ("SPIRA_HOME_REPO", "planted"),
            ],
        );
        let _env = testkit::env(&[
            ("SPIRA_REPO_MAP", map.to_str()),
            ("SPIRA_TOML", toml.to_str()),
            ("SPIRA_REPO", Some("")),
            ("SPIRA_HOME_REPO", Some("planted")),
        ]);
        for planted in [".git", ".git/refs/heads", ".git/packed-refs"] {
            assert!(
                watches_refs(&repo.join(planted)),
                "positive control: {planted}"
            );
        }
        assert!(!watches_refs(&repo.join(".git/HEAD")));
        let rows: Vec<&Task> = all().collect();
        assert!(
            !rows.is_empty()
                && topic_filters(rows.iter().find(|t| t.name == a::queue_step::NAME).unwrap())
                    .contains(&"ref/planted/refs/heads/main".to_string()),
            "the planted repository is registered"
        );
        let offenders: Vec<String> = rows
            .iter()
            .flat_map(|t| {
                (t.files)(&s)
                    .into_iter()
                    .filter(|p| watches_refs(p))
                    .map(move |p| format!("{}: {}", t.name, p.display()))
            })
            .collect();
        assert!(offenders.is_empty(), "{}", offenders.join("\n"));
    }

    #[test_id(t8gculx)]
    #[test]
    fn a_ref_topic_placeholder_spells_each_repositorys_ref_and_a_static_filter_stands() {
        let env = [("SPIRA_REPO", ""), ("SPIRA_HOME_REPO", "planted")]
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .into_iter()
            .collect();
        let dir = testkit::TempDir::new("ref-filters");
        std::fs::create_dir(dir.path().join(".git")).unwrap();
        let map = format!("planted|{}|queue.local|trunk||\n", dir.path().display());
        let reg = spira_config::repos::Registry::new(Some(&map), &env, dir.path())
            .with_git("true".into());
        let heard = filters_in(
            &[ALL_REF_TOPICS, SPIRA_BRANCH_TOPICS, LAND_REF_TOPICS],
            Some(&reg),
        );
        assert_eq!(
            heard,
            [
                ALL_REF_TOPICS,
                SPIRA_BRANCH_TOPICS,
                "ref/planted/refs/heads/trunk",
                "ref/planted/refs/remotes/trunk"
            ]
        );
        assert_eq!(
            filters_in(&[LAND_REF_TOPICS], None),
            Vec::<String>::new(),
            "no registry, no land ref topic"
        );
        assert_eq!(
            ref_topics("r", "refs/heads/main"),
            ["ref/r/refs/heads/main"]
        );
    }

    #[test_id(txbybk9)]
    #[test]
    fn the_cert_sweeps_are_retired() {
        for gone in ["cert.full", "cert.sample"] {
            assert!(!all().any(|t| t.name == gone), "{gone} is still a task");
            let table = crate::modes::parse(&format!("{gone}=observe")).unwrap();
            let err = crate::modes::apply(vec![], &table).err().unwrap();
            assert!(err.contains(gone), "{err}");
        }
    }

    #[test_id(tv7fpqa)]
    #[test]
    fn every_watcher_module_and_the_heartbeat_have_a_row() {
        let names = watcher_names();
        assert!(
            names.len() >= 14 && names.contains(&"design-asks".to_string()),
            "the source scan must find the watchers: {names:?}"
        );
        let rows: Vec<&str> = all().map(|t| t.name).collect();
        let missing: Vec<&String> = names
            .iter()
            .filter(|n| !rows.contains(&n.as_str()))
            .collect();
        assert!(missing.is_empty(), "watchers with no task row: {missing:?}");
        assert!(rows.contains(&heartbeat::NAME));
        let mut sorted = rows.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), rows.len(), "a task name appears twice");
    }

    /// Every file under `tasks/`, by stem, that `tasks.rs` does not declare as a module and list
    /// in `FAMILIES` (its `TASKS`). `src` is the text of `tasks.rs`.
    fn unreachable_families(src: &str, stems: &[String]) -> Vec<String> {
        let families = src
            .split("pub static FAMILIES: ")
            .nth(1)
            .and_then(|r| r.split(';').next())
            .unwrap_or("");
        stems
            .iter()
            .filter(|s| {
                !src.contains(&format!("pub mod {s};"))
                    || !families.contains(&format!("{s}::TASKS"))
            })
            .cloned()
            .collect()
    }

    fn family_stems() -> Vec<String> {
        let dir = testkit::manifest_dir().join("src/tasks");
        // Files only: each family also has a `tasks/<x>/` directory of task modules beside `<x>.rs`.
        let mut out: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_file() && p.extension().is_some_and(|x| x == "rs"))
            .filter_map(|p| p.file_stem().map(|s| s.to_string_lossy().into_owned()))
            .collect();
        out.sort();
        out
    }

    #[test_id(tg6izw7)]
    #[test]
    fn every_family_file_is_in_the_families_list() {
        let src = std::fs::read_to_string(testkit::manifest_dir().join("src/tasks.rs")).unwrap();
        let stems = family_stems();
        assert_eq!(
            stems,
            ["a", "b", "c", "d", "e", "f", "g", "h"],
            "the scan must find the family files"
        );
        let planted = [stems.clone(), vec!["planted".to_string()]].concat();
        assert_eq!(
            unreachable_families(&src, &planted),
            ["planted"],
            "a family file left out of FAMILIES must be caught"
        );
        assert_eq!(unreachable_families(&src, &stems), Vec::<String>::new());
        assert_eq!(
            FAMILIES.len(),
            1 + stems.len(),
            "CORE plus one slice per family file"
        );
        assert_eq!(
            all().count(),
            FAMILIES.iter().map(|f| f.len()).sum::<usize>()
        );
    }

    #[test_id(tm29r2l)]
    #[test]
    fn a_task_name_maps_to_its_contract_page() {
        assert_eq!(contract_page("hel.reap_terminal"), "hel-reap-terminal");
        assert_eq!(contract_page("intake.kit_bump"), "intake-kit-bump");
        assert_eq!(contract_page("sentinel-call"), "sentinel-call");
        assert_eq!(contract_page("cockpit-tier-5s"), "cockpit-tier-5s");
    }

    /// Each contract page, less the `source-*` pages, that no row in `rows` is named by.
    fn pages_with_no_row(rows: &[&str]) -> Vec<String> {
        let rows: Vec<String> = rows.iter().map(|n| contract_page(n)).collect();
        CONTRACT_PAGES
            .iter()
            .filter(|p| !p.starts_with("source-") && !rows.contains(&p.to_string()))
            .map(|p| format!("page {p} has no row"))
            .collect()
    }

    #[test_id(t4zyg9i)]
    #[test]
    fn every_contract_page_has_a_row() {
        let rows: Vec<&str> = CONTRACT_PAGES
            .iter()
            .copied()
            .filter(|p| !p.starts_with("source-"))
            .collect();
        assert_eq!(pages_with_no_row(&rows), Vec::<String>::new());
        assert_eq!(
            pages_with_no_row(&rows[1..]),
            [format!("page {} has no row", rows[0])],
            "a page with no row must be caught"
        );
        assert_eq!(
            pages_with_no_row(&all().map(|t| t.name).collect::<Vec<_>>()),
            Vec::<String>::new()
        );
    }

    #[test_id(tromiq7)]
    #[test]
    fn no_two_tasks_across_families_share_a_name_or_a_stream() {
        static PLANTED: &[Task] = &[Task {
            name: heartbeat::NAME,
            reads: Reads::None,
            plane: runtime::Plane::Work,
            signal: &[],
            boot: Heartbeat::boot,
            cadence_ms: |_| 1,
            files: |_| vec![],
            units: |_| vec![],
            forge: &[],
            topics: &[],
            period: Some(Period::new(
                Duty::Heartbeat,
                "an off-box liveness ping that only the clock says is due",
                |_| 1,
            )),
            effects: &[],
            runners: &[],
            keys: &[],
            build: |s| (CORE[0].build)(s),
        }];
        let caught = clashes(&[CORE, PLANTED]);
        assert!(
            caught.iter().any(|c| c.starts_with("name "))
                && caught.iter().any(|c| c.starts_with("stream ")),
            "a row planted in a second family must be caught: {caught:?}"
        );
        assert_eq!(clashes(FAMILIES), Vec::<String>::new());
    }

    #[test_id(tgh8oe2)]
    #[test]
    fn the_registrations_and_the_boot_list_are_the_table() {
        let s = crate::settings::fixture();
        let regs: Vec<String> = crate::registrations(&s)
            .into_iter()
            .map(|r| r.name)
            .collect();
        assert_eq!(regs, all().map(|t| t.name.to_string()).collect::<Vec<_>>());
        assert_eq!(
            boots().iter().map(|b| b.1).collect::<Vec<_>>(),
            all().map(|t| t.stream()).collect::<Vec<_>>()
        );
    }

    #[test_id(tx9i6kc)]
    #[test]
    fn every_declared_effect_has_one_runner_and_every_runner_is_declared() {
        let routes = routes();
        let declared: Vec<&str> = all().flat_map(|t| t.effects.iter().copied()).collect();
        let missing: Vec<String> = all()
            .flat_map(|t| {
                t.effects
                    .iter()
                    .filter(|n| !routes.contains_key(*n))
                    .map(move |n| format!("{}: {n}", t.name))
            })
            .collect();
        assert!(
            missing.is_empty(),
            "declared effects with no runner: {missing:?}"
        );
        let twice: Vec<_> = owners().into_iter().filter(|(_, n)| *n > 1).collect();
        assert!(
            twice.is_empty(),
            "effects with more than one runner: {twice:?}"
        );
        let orphan: Vec<&&str> = routes
            .keys()
            .filter(|n| !declared.contains(n) && !units::EFFECTS.contains(n))
            .collect();
        assert!(orphan.is_empty(), "runners no task declares: {orphan:?}");
    }

    /// `rows` as the Rust literal `sim::doubles::TASK_EFFECTS` holds, so a mismatch prints the fix.
    fn task_effects_literal(rows: &[(&str, Vec<&str>)]) -> String {
        rows.iter()
            .map(|(n, es)| {
                format!(
                    "    ({n:?}, &[{}]),\n",
                    es.iter()
                        .map(|e| format!("{e:?}"))
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            })
            .collect()
    }

    /// Whether `have` names the same rows with the same effects as `want`.
    fn same_task_effects(have: &[(&str, Vec<&str>)], want: &[(&str, Vec<&str>)]) -> bool {
        fn set(rows: &[(&str, Vec<&str>)]) -> std::collections::BTreeSet<(String, Vec<String>)> {
            rows.iter()
                .map(|(n, es)| (n.to_string(), es.iter().map(|e| e.to_string()).collect()))
                .collect()
        }
        have.len() == want.len() && set(have) == set(want)
    }

    #[test_id(t18pz6m)]
    #[test]
    fn the_sim_names_a_double_for_every_effect_of_every_row() {
        let want: Vec<(&str, Vec<&str>)> = all().map(|t| (t.name, t.effects.to_vec())).collect();
        let have: Vec<(&str, Vec<&str>)> = sim::doubles::TASK_EFFECTS
            .iter()
            .map(|(n, es)| (*n, es.to_vec()))
            .collect();
        let mut moved = want.clone();
        moved.rotate_left(1);
        assert!(
            same_task_effects(&moved, &want),
            "the table's order does not matter, only its rows"
        );
        let mut lost = want.clone();
        lost.pop();
        assert!(
            !same_task_effects(&lost, &want),
            "a row missing from TASK_EFFECTS must be caught"
        );
        assert!(
            same_task_effects(&have, &want),
            "sim::doubles::TASK_EFFECTS must name every row's effects, in any order:\n{}",
            task_effects_literal(&want)
        );
        let doubles = sim::doubles::service().names();
        let undoubled = |declared: &[&'static str]| -> Vec<&'static str> {
            declared
                .iter()
                .copied()
                .filter(|e| !doubles.iter().any(|d| d == e))
                .collect()
        };
        assert_eq!(
            undoubled(&["planted.no_such_effect"]),
            ["planted.no_such_effect"],
            "an effect with no double is caught"
        );
        let declared: Vec<&str> = all().flat_map(|t| t.effects.iter().copied()).collect();
        let missing = undoubled(&declared);
        assert!(
            missing.is_empty(),
            "declared effects with no sim double: {missing:?}"
        );
        let shared: Vec<&str> = SHARED.iter().map(|(n, _)| *n).collect();
        assert!(
            undoubled(&shared).is_empty(),
            "every shared effect has a double"
        );
    }

    #[test_id(t12urlu)]
    #[test]
    fn the_unit_effects_are_shared_and_run_on_the_configured_unit_manager() {
        use runtime::host::EffectRunner;
        use std::sync::Arc;
        for e in units::EFFECTS {
            assert_eq!(
                SHARED.iter().filter(|(n, _)| *n == e).count(),
                1,
                "{e} is one shared runner"
            );
            assert!(
                all().all(|t| t.runners.iter().all(|(n, _)| *n != e)),
                "{e} has a runner on a row as well"
            );
        }
        let start = |input: &str| {
            runtime::EffectSpec::keyed(units::UNIT_START, units::UNIT_START, input, 1)
        };
        let spec = serde_json::to_string(&units::UnitSpec {
            task: "watch.skew".into(),
            key: "k1".into(),
            argv: vec!["true".into()],
            env: vec![],
            cwd: None,
        })
        .unwrap();
        assert_eq!(
            crate::Effects::default().run("k", &start(&spec)),
            Err("no unit manager configured".into()),
            "no backend is refused, not guessed"
        );
        let scripted = Arc::new(units::ScriptedUnits::new(Arc::new(
            runtime::ports::VirtualClock::new(0),
        )));
        scripted.script("watch.skew", 1_000, units::Exit::Code(0));
        let fx = crate::Effects {
            units: Some(scripted.clone()),
            ..crate::Effects::default()
        };
        let handle: units::UnitHandle =
            serde_json::from_str(&fx.run("k", &start(&spec)).unwrap()).unwrap();
        assert_eq!(handle, units::UnitHandle::of("watch.skew", "k1").unwrap());
        let facts = runtime::EffectSpec::keyed(
            units::UNIT_FACTS,
            units::UNIT_FACTS,
            serde_json::to_string(&handle).unwrap(),
            1,
        );
        let facts: units::UnitFacts = serde_json::from_str(&fx.run("k", &facts).unwrap()).unwrap();
        assert_eq!(facts.state, units::UnitState::Active);
        let stop = runtime::EffectSpec::keyed(
            units::UNIT_STOP,
            units::UNIT_STOP,
            serde_json::to_string(&handle).unwrap(),
            1,
        );
        assert_eq!(fx.run("k", &stop), Ok(String::new()));
        assert!(
            scripted.calls().iter().any(|c| c.starts_with("start "))
                && scripted.calls().iter().any(|c| c.starts_with("stop ")),
            "{:?}",
            scripted.calls()
        );
    }

    #[test_id(t026ac4)]
    #[test]
    fn the_overrides_task_runs_nothing_until_an_override_is_declared() {
        let dir = testkit::TempDir::new("overrides-declared");
        let task = all().find(|t| t.name == overrides::NAME).unwrap();
        let runner = task
            .runners
            .iter()
            .find(|(n, _)| *n == overrides::APPLY)
            .unwrap()
            .1;
        let started_by_boot_and_a_tick = || {
            let fx = std::sync::Arc::new(crate::Effects {
                world: crate::world::World {
                    overrides_dir: dir.path().to_path_buf(),
                    ..Default::default()
                },
                ..Default::default()
            });
            let apply = move |input: &str| {
                runner(
                    &fx,
                    "k",
                    &runtime::EffectSpec::keyed(overrides::APPLY, overrides::APPLY, input, 1),
                )
            };
            let mut rig =
                runtime::taskrig::TaskRig::new(1, (task.build)(&crate::fixture::fixture()))
                    .unwrap()
                    .double(overrides::APPLY, apply);
            let before = spira_config::bounded::started();
            let (_, stream, kind) = (task.boot)();
            rig.tick(stream, kind).unwrap();
            rig.advance(5_000).unwrap();
            assert!(
                rig.requested()
                    .iter()
                    .filter(|r| r.name == overrides::APPLY)
                    .count()
                    >= 2,
                "boot and a tick each ask for a pass"
            );
            spira_config::bounded::started() - before
        };
        assert_eq!(
            started_by_boot_and_a_tick(),
            0,
            "no override declared, no overrides.sh"
        );
        std::fs::write(dir.join("hold.override"), "").unwrap();
        assert!(
            started_by_boot_and_a_tick() >= 1,
            "a declared override is applied"
        );
    }

    #[test_id(t9qkqh0)]
    #[test]
    fn an_unknown_effect_name_is_refused_by_the_router() {
        use runtime::host::EffectRunner;
        let spec = runtime::EffectSpec::keyed(
            runtime::taskrig::PLANTED_UNKNOWN,
            runtime::taskrig::PLANTED_UNKNOWN,
            String::new(),
            1,
        );
        assert_eq!(
            crate::Effects::default().run("k", &spec),
            Err(format!(
                "no runner for effect {}",
                runtime::taskrig::PLANTED_UNKNOWN
            ))
        );
        let ping = runtime::EffectSpec::keyed(heartbeat::PING, heartbeat::PING, String::new(), 1);
        assert_eq!(
            crate::Effects::default().run("k", &ping),
            Ok("no heartbeat url configured".into()),
            "a declared name reaches its runner"
        );
    }

    /// A halt lets signal-plane effects run, so none may do the world's work: every one, of
    /// every row, is cleared in `SIGNAL_SAFE` and is no unit verb.
    #[test_id(tvjnjad)]
    #[test]
    fn no_signal_task_does_work() {
        for (name, _) in SIGNAL_SAFE {
            assert!(
                !units::EFFECTS.contains(name),
                "{name} is a unit verb; it cannot be safe through a halt"
            );
        }
        assert_eq!(signal_violations(all()), Vec::<String>::new());
        let signal: usize = all()
            .map(|t| {
                t.effects
                    .iter()
                    .filter(|e| t.plane_of(e) == runtime::Plane::Signal)
                    .count()
            })
            .sum();
        assert!(signal > 0, "the signal effects are on the signal plane");
        for t in all() {
            for e in t.signal {
                assert!(
                    t.effects.contains(e),
                    "{}: signal effect {e} is not one of the row's effects",
                    t.name
                );
            }
        }
    }

    /// The rule is per effect: a row on `Work` with a unit start or an unreviewed effect on the
    /// signal plane is reported, and a `Signal` row is shorthand for every effect signal.
    #[test_id(ttpjygh)]
    #[test]
    fn a_signal_effect_that_starts_a_unit_or_is_unreviewed_is_reported() {
        let base = all()
            .find(|t| t.name == e::inbox_notify::NAME)
            .expect("inbox.notify is a row");
        let starts = Task {
            signal: &[units::UNIT_START, e::inbox_notify::ASK],
            ..*base
        };
        assert_eq!(
            signal_violations([&starts].into_iter()),
            vec![format!(
                "{}: {} is a unit verb on the signal plane",
                base.name,
                units::UNIT_START
            )]
        );
        let whole = Task {
            plane: runtime::Plane::Signal,
            signal: &[],
            ..*base
        };
        let found = signal_violations([&whole].into_iter());
        assert!(
            found.iter().any(|v| v.contains(units::UNIT_START))
                && found.iter().any(|v| v.contains(e::inbox_notify::SOP_MATCH)),
            "a Signal row puts every effect on the signal plane: {found:?}"
        );
        assert_eq!(base.plane_of(e::inbox_notify::ASK), runtime::Plane::Signal);
        assert_eq!(
            base.plane_of(units::UNIT_START),
            runtime::Plane::Work,
            "inbox.notify's unit starts stay on Work"
        );
    }

    fn period_violations<'a>(rows: impl Iterator<Item = &'a Task>) -> Vec<String> {
        rows.filter_map(|t| {
            t.period
                .filter(|p| p.why.trim().is_empty())
                .map(|_| format!("{}: a period with no stated duty", t.name))
        })
        .collect()
    }

    #[test_id(tb62fq8)]
    #[test]
    fn a_row_declaring_a_period_with_no_stated_duty_is_refused_and_every_row_with_a_period_states_one(
    ) {
        let base = all()
            .find(|t| t.name == heartbeat::NAME)
            .expect("heartbeat is a row");
        let bare = Task {
            period: Some(Period::new(Duty::Poll, " ", |_| 1)),
            ..*base
        };
        assert_eq!(
            period_violations([&bare].into_iter()),
            [format!("{}: a period with no stated duty", base.name)],
            "the check must see a period with no duty"
        );
        let periods: Vec<&str> = all()
            .filter(|t| t.period.is_some())
            .map(|t| t.name)
            .collect();
        assert!(
            periods.contains(&heartbeat::NAME),
            "heartbeat keeps a period, so the check below has something to read"
        );
        assert_eq!(period_violations(all()), Vec::<String>::new());
    }

    fn backstop_violations<'a>(rows: impl Iterator<Item = &'a Task>) -> Vec<String> {
        const HOLDERS: [&str; 1] = [reconciler::NAME];
        rows.filter(|t| {
            t.period.is_some_and(|p| p.duty == Duty::Backstop) != HOLDERS.contains(&t.name)
        })
        .map(|t| {
            format!(
                "{}: {}",
                t.name,
                if HOLDERS.contains(&t.name) {
                    "no backstop duty"
                } else {
                    "a backstop duty it may not hold"
                }
            )
        })
        .collect()
    }

    #[test_id(tufb38m)]
    #[test]
    fn only_the_engines_row_holds_the_backstop_duty_and_a_planted_second_is_refused() {
        let s = crate::settings::fixture();
        assert_eq!(backstop_violations(all()), Vec::<String>::new());
        let engine = all().find(|t| t.name == reconciler::NAME).unwrap();
        assert_eq!(
            engine.period.map(|p| (p.duty, (p.every)(&s))),
            Some((Duty::Backstop, s.reconciler_backstop_secs * 1000))
        );
        let base = all()
            .find(|t| t.name == heartbeat::NAME)
            .expect("heartbeat is a row");
        let planted = Task {
            period: Some(Period::new(
                Duty::Backstop,
                "a second row wanting the duty",
                |_| 1,
            )),
            ..*base
        };
        assert_eq!(
            backstop_violations([&planted].into_iter()),
            [format!("{}: a backstop duty it may not hold", base.name)],
            "the check must see a second holder"
        );
        let stripped = Task {
            period: None,
            ..*all().find(|t| t.name == reconciler::NAME).unwrap()
        };
        assert_eq!(
            backstop_violations([&stripped].into_iter()),
            [format!("{}: no backstop duty", reconciler::NAME)]
        );
    }

    #[test_id(trui6vw)]
    #[test]
    fn no_effect_is_declared_by_two_tasks_and_the_engines_row_alone_keeps_a_backstop_over_all_registered_tasks(
    ) {
        let mut owners: std::collections::BTreeMap<&str, Vec<&str>> = Default::default();
        for t in all() {
            for e in t
                .effects
                .iter()
                .filter(|e| **e != WATCH_PUBLISH && !e.starts_with("unit."))
            {
                owners.entry(e).or_default().push(t.name);
            }
        }
        let shared: Vec<_> = owners.iter().filter(|(_, o)| o.len() > 1).collect();
        assert!(
            shared.is_empty(),
            "an effect with two actuators: {shared:?}"
        );
        let holders: Vec<&str> = all()
            .filter(|t| t.period.is_some_and(|p| p.duty == Duty::Backstop))
            .map(|t| t.name)
            .collect();
        assert_eq!(holders, [reconciler::NAME], "only the engine's row");
        let named: Vec<&str> = all()
            .flat_map(|t| t.effects.iter().copied())
            .filter(|e| e.starts_with("reconcil"))
            .collect();
        assert_eq!(
            named,
            [reconciler_rows::PASS],
            "only the engine's row acts under the reconciler's name"
        );
    }

    /// How long after boot a row may take its first look from a `Due` it armed at boot.
    const BOOT_WINDOW_MS: u64 = 300_000;

    /// `reg` booted under the engine's sweep as production wakes it, its effects answered empty, and an hour of virtual time gone by; and the times it ticked because time passed by the end of the boot window.
    fn an_hour_of_a_period_less_row(
        reg: Registration,
        effects: &[&str],
        stream: &str,
        boot: EventKind,
    ) -> (TaskRig, u64) {
        let mut rig = TaskRig::new(1, reg).unwrap().with_sweep();
        for effect in effects {
            let body = match idle_answer(effect) {
                runtime::Outcome::Succeeded(body) => body,
                _ => String::new(),
            };
            rig = rig.double(effect, move |_| Ok(body.clone()));
        }
        rig.tick(stream, boot).unwrap();
        rig.advance(BOOT_WINDOW_MS).unwrap();
        let at_boot = timer_runs(&rig);
        rig.advance(HOUR_MS).unwrap();
        (rig, at_boot)
    }

    fn timer_runs(rig: &TaskRig) -> u64 {
        rig.engine().status().tasks[0]
            .runs_by_wake
            .get("timer")
            .copied()
            .unwrap_or(0)
    }

    /// What is wrong with a row that declares no period: it ticked because time passed, or asked for an effect it does not declare.
    fn period_less_boot_problems(t: &Task, s: &Settings) -> Vec<String> {
        let (_, stream, kind) = (t.boot)();
        let (rig, at_boot) = an_hour_of_a_period_less_row(
            crate::waking(t, s, (t.build)(s)),
            t.effects,
            stream,
            kind,
        );
        let mut problems = vec![];
        match timer_runs(&rig) - at_boot {
            0 => {}
            n => problems.push(format!(
                "{}: a row with no period ticked {n} times because time passed",
                t.name
            )),
        }
        problems.extend(
            rig.requested()
                .iter()
                .filter(|q| !t.effects.contains(&q.name.as_str()))
                .map(|q| {
                    format!(
                        "{} asked for {} which its row does not declare",
                        t.name, q.name
                    )
                }),
        );
        problems
    }

    const HOUR_MS: u64 = 3_600_000;

    #[test_id(tvi4d89)]
    #[test]
    fn every_row_boots_arms_its_period_and_asks_only_for_declared_effects() {
        let s = crate::settings::fixture();
        let mut jittered = Vec::new();
        for t in all() {
            let (_, stream, kind) = (t.boot)();
            if let Some(p) = t.period.filter(|p| p.duty == Duty::Backstop) {
                let mut rig = TaskRig::new(1, crate::waking(t, &s, (t.build)(&s)))
                    .unwrap()
                    .with_sweep();
                rig.tick(stream, kind).unwrap();
                assert_eq!(
                    (crate::wake(t, &s).backstop_ms, crate::wake(t, &s).period_ms),
                    (Some((p.every)(&s)), None),
                    "{}: a backstop is no timer of the row's own",
                    t.name
                );
                for q in rig.requested() {
                    assert!(
                        t.effects.contains(&q.name.as_str()),
                        "{} asked for {} which its row does not declare",
                        t.name,
                        q.name
                    );
                }
                continue;
            }
            let Some(period) = t.period.map(|p| (p.every)(&s)) else {
                let problems = period_less_boot_problems(t, &s);
                assert!(problems.is_empty(), "{problems:?}");
                continue;
            };
            let mut rig = TaskRig::new(1, (t.build)(&s)).unwrap();
            rig.tick(stream, kind).unwrap();
            let next = rig.engine().next_timer_at();
            let first = if t.name == g::concierge_ensure::NAME {
                g::concierge_ensure::FIRST_TICK_MS
            } else {
                period
            };
            let jitter_ms = t
                .keys
                .iter()
                .flat_map(|ks| ks.iter())
                .filter(|k| k.ends_with("_JITTER_SECS"))
                .filter_map(|k| s.task_config.get(*k))
                .filter_map(|v| v.trim().parse::<u64>().ok())
                .max()
                .unwrap_or(0)
                * 1000;
            let armed =
                next.unwrap_or_else(|| panic!("{}: the boot tick armed no next tick", t.name));
            assert!((first..first + jitter_ms.max(1)).contains(&armed), "{}: the boot tick must arm the next one in [{first}, {first} + {jitter_ms} ms), got {armed}", t.name);
            if armed != first {
                jittered.push(t.name);
            }
            for q in rig.requested() {
                assert!(
                    t.effects.contains(&q.name.as_str()),
                    "{} asked for {} which its row does not declare",
                    t.name,
                    q.name
                );
            }
        }
        for name in ["hel.sweep", "hel.reap_terminal"]
            .into_iter()
            .filter(|n| all().any(|t| t.name == *n && t.period.is_some()))
        {
            assert!(jittered.contains(&name), "{name}: a task declaring a jitter key must fire off its slot at a non-zero jitter; jittered: {jittered:?}");
        }
    }

    /// Plants an offender so the check above can be believed when it is silent: a row with no
    /// period whose boot tick arms a timer under another tag, which the engine does not drop.
    #[test_id(tsqu7km)]
    #[test]
    fn a_row_with_no_period_that_arms_a_timer_of_its_own_is_caught_and_one_that_does_not_is_not() {
        use runtime::{Command, Ctx, Event, EventKind, EventKindTag, Handler, Projection};
        struct Planted(bool);
        impl Handler for Planted {
            fn interests(&self) -> &[EventKindTag] {
                &["planted", "planted.later"]
            }
            fn handle(&self, _: &Ctx, _: &Projection, ev: &Event) -> Vec<Command> {
                let tag = if self.0 { "planted.later" } else { "planted" };
                vec![Command::Timer {
                    at: ev.at + 60_000,
                    kind: EventKind::new(tag, ""),
                }]
            }
        }
        let row = Task {
            name: "planted",
            boot: || ("planted/boot", "planted", EventKind::new("planted", "")),
            period: None,
            effects: &[],
            build: |_| Registration::new("planted", Planted(false)),
            ..*all().next().unwrap()
        };
        let side = Task {
            build: |_| Registration::new("planted", Planted(true)),
            ..row
        };
        let s = crate::settings::fixture();
        assert!(
            !period_less_boot_problems(&side, &s).is_empty(),
            "a timer under another tag still ticks a row with no period"
        );
        assert_eq!(
            period_less_boot_problems(&row, &s),
            Vec::<String>::new(),
            "the engine drops a row's own-tick timer when it has no period"
        );
    }

    /// A task whose effect times out asks the world before it asks again: a retry on timeout
    /// that never observed repeats an act whose first run may have landed.
    #[test_id(tf5e4lv)]
    #[test]
    fn no_task_retries_an_act_on_timeout_without_observing_first() {
        use runtime::taskrig::retries_without_observing;
        use runtime::{
            Command, Ctx, EffectSpec, Event, EventKind, EventKindTag, Handler, Projection,
            Registration, EFFECT_TIMED_OUT,
        };
        struct Retrier(std::sync::atomic::AtomicUsize);
        impl Handler for Retrier {
            fn interests(&self) -> &[EventKindTag] {
                &["planted.go", EFFECT_TIMED_OUT]
            }
            fn handle(&self, _: &Ctx, _: &Projection, _: &Event) -> Vec<Command> {
                let asked = self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if asked >= 2 {
                    return vec![];
                }
                vec![Command::Effect(EffectSpec::keyed(
                    "planted.act",
                    "planted.act",
                    "x",
                    1_000,
                ))]
            }
        }
        let mut planted =
            TaskRig::new(1, Registration::new("planted", Retrier(Default::default())))
                .unwrap()
                .timing_out();
        planted
            .tick("planted", EventKind::new("planted.go", ""))
            .unwrap();
        planted.advance(5_000).unwrap();
        assert!(
            !retries_without_observing(planted.requested()).is_empty(),
            "the check must see a retry that never looked: {:?}",
            planted.requested()
        );

        let s = crate::settings::fixture();
        let mut acts = 0;
        for t in all() {
            let mut rig = TaskRig::new(1, (t.build)(&s)).unwrap().timing_out();
            let (_, stream, kind) = (t.boot)();
            rig.tick(stream, kind).unwrap();
            rig.advance(3 * (t.cadence_ms)(&s)).unwrap();
            assert_eq!(
                retries_without_observing(rig.requested()),
                Vec::<String>::new(),
                "{} retried an act after it timed out, without observing first",
                t.name
            );
            acts += rig.requested().iter().filter(|r| r.journaled).count();
        }
        assert!(
            acts > 0,
            "no row asked for an act under timeout, so the check above proves nothing"
        );
    }

    #[test_id(tfrxphk)]
    #[test]
    fn every_declared_prefix_names_a_whole_store_directory_the_projection_may_hold() {
        let mut declared = 0;
        for t in all() {
            for p in t.reads.prefixes() {
                declared += 1;
                assert!(
                    p.ends_with('/') && p.len() > 1,
                    "{}: {p:?} is not a directory prefix",
                    t.name
                );
                assert!(
                    !p.starts_with("runtime/"),
                    "{}: {p:?} is the scheduler's own key space",
                    t.name
                );
                assert_ne!(
                    *p, "telemetry/",
                    "{}: the whole of telemetry/ changes every second",
                    t.name
                );
                assert_ne!(*p, state_store::EVENTS_PREFIX, "{}: {p:?} moves on every audited write, the scheduler's own journal turns included; declare the directory the row decides from", t.name);
            }
            if let Reads::Undeclarable(why) = t.reads {
                assert!(!why.trim().is_empty(), "{} gives no reason", t.name);
            }
            if let Reads::Only(p) = t.reads {
                assert!(!p.is_empty(), "{} declares reads and names none", t.name);
            }
            if let Reads::Looks { looks, .. } = t.reads {
                assert!(
                    !looks.is_empty(),
                    "{} is a Looks row and names no look",
                    t.name
                );
            }
            for l in t.reads.looks() {
                assert!(
                    l.ends_with('/') && l.len() > 1,
                    "{}: look {l:?} is not a directory prefix",
                    t.name
                );
                assert!(
                    !t.reads.prefixes().contains(l),
                    "{}: {l:?} is both a look and a wake",
                    t.name
                );
            }
        }
        assert!(declared > 0);
    }

    #[test_id(t8ickjl)]
    #[test]
    fn the_watched_prefixes_are_the_union_of_every_declared_one() {
        let watched = watched_prefixes();
        let mut want: Vec<&str> = all()
            .flat_map(|t| t.reads.prefixes().iter().copied())
            .collect();
        want.sort_unstable();
        want.dedup();
        assert_eq!(watched, want);
        assert!(watched.contains(&"work-requests/") && watched.contains(&"lifecycle/"));
        assert!(
            all().any(|t| matches!(t.reads, Reads::Undeclarable(_))),
            "the table has no row that cannot declare"
        );
    }

    #[test_id(tmxkat9)]
    #[test]
    fn the_family_a_batch_rows_declare_what_they_read() {
        let row = |name: &str| *all().find(|t| t.name == name).unwrap();
        let batcher = row(a::batcher_local::NAME).reads;
        assert_eq!(
            (batcher.prefixes(), batcher.looks()),
            (
                &[
                    "lifecycle/",
                    "planning/",
                    "batches/",
                    "readiness/",
                    "deliveries/"
                ][..],
                &["batch-ids/", "locks/lifecycle/"][..]
            )
        );
        let forge = row(a::batcher_forge::NAME).reads;
        assert_eq!(
            (forge.prefixes(), forge.looks()),
            (
                &[
                    "lifecycle/",
                    "planning/",
                    "batches/",
                    "readiness/",
                    "deliveries/"
                ][..],
                &["locks/lifecycle/"][..]
            )
        );
        let publish = row(a::publish::NAME).reads;
        assert_eq!(
            (publish.prefixes(), publish.looks()),
            (
                &["batches/", "lifecycle/", "planning/", "readiness/"][..],
                &[][..]
            )
        );
    }

    #[test_id(tw8sn7k)]
    #[test]
    fn the_core_and_family_b_c_d_rows_wake_audit_reported_declare_what_they_read() {
        let row = |name: &str| {
            all()
                .find(|t| t.name == name)
                .unwrap_or_else(|| panic!("no row {name}"))
                .reads
        };
        let pin = |name: &str, wakes: &[&str], looks: &[&str]| {
            let r = row(name);
            assert_eq!((r.prefixes(), r.looks()), (wakes, looks), "{name}");
        };
        pin(
            "readiness-dependents",
            &["lifecycle/"],
            &["planning/", "readiness/"],
        );
        pin(
            "supersede-duty",
            &["lifecycle/", "readiness/"],
            &["locks/lifecycle/", "planning/"],
        );
        pin(
            "reconciler",
            &[
                "lifecycle/",
                "readiness/",
                "batches/",
                "planning/",
                "gates/",
                "deliveries/",
            ],
            &["locks/lifecycle/", "history/", "facts/"],
        );
        pin("incident.alarms", &["telemetry/sections/"], &[]);
        pin(
            "incident.settle",
            &[
                "lifecycle/",
                "planning/",
                "incidents/",
                "readiness/",
                "deliveries/",
            ],
            &["locks/lifecycle/"],
        );
        pin("content.close", &["lifecycle/", "planning/", "asks/"], &[]);
        pin(
            "lifecycle.section",
            &["lifecycle/"],
            &["telemetry/sections/"],
        );
        pin(
            "hel.sweep",
            &["lifecycle/", "planning/", "readiness/", "deliveries/"],
            &["locks/lifecycle/"],
        );
        pin(
            "hel.reap_terminal",
            &["lifecycle/", "planning/", "readiness/", "deliveries/"],
            &["locks/lifecycle/"],
        );
        pin(
            "hel.reap_stale",
            &["lifecycle/", "planning/", "readiness/", "deliveries/"],
            &["locks/lifecycle/"],
        );
        pin("roundvm.section", &[], &["telemetry/sections/"]);
        let looks = &[
            "lifecycle/",
            "locks/lifecycle/",
            "planning/",
            "readiness/",
            "incidents/",
        ][..];
        pin(
            "incident.file",
            &["incidents/"],
            &["lifecycle/", "locks/lifecycle/", "planning/", "readiness/"],
        );
        pin("watch.refusals", &["refusals/"], looks);
        pin("watch.sop_lint", &[], looks);
        pin(
            "watch.throughput",
            &["lifecycle/", "batches/", "deliveries/", "planning/"],
            &["locks/lifecycle/", "readiness/", "incidents/", "history/"],
        );
        pin(
            "watch.tower",
            &["lifecycle/", "planning/", "readiness/"],
            &["events/", "locks/lifecycle/"],
        );
    }

    #[test_id(ttfj5f0)]
    #[test]
    fn the_sift_and_watch_transitions_rows_declare_what_they_read() {
        let row = |name: &str| all().find(|t| t.name == name).unwrap().reads;
        let sift = row(a::sift::NAME);
        assert_eq!(
            (sift.prefixes(), sift.looks()),
            (
                &[
                    "lifecycle/",
                    "planning/",
                    "batches/",
                    "readiness/",
                    "deliveries/"
                ][..],
                &["locks/lifecycle/"][..]
            )
        );
        let transitions = row(e::watch_transitions::NAME);
        assert_eq!(
            (transitions.prefixes(), transitions.looks()),
            (
                &["lifecycle/", "batches/", "deliveries/", "planning/"][..],
                &[][..]
            )
        );
    }

    fn observes_after_a_change_under(name: &str, key: &str) -> bool {
        const MINUTE_MS: u64 = 60_000;
        let t = all().find(|t| t.name == name).unwrap();
        let s = crate::settings::fixture();
        let observe = t.effects[0];
        let mut rig = runtime::taskrig::TaskRig::new(1, crate::waking(t, &s, (t.build)(&s)))
            .unwrap()
            .with_sweep();
        for effect in t.effects {
            rig = rig.double(effect, |_| Ok(String::new()));
        }
        let body = match idle_answer(observe) {
            runtime::Outcome::Succeeded(body) => body,
            _ => String::new(),
        };
        rig = rig.double(observe, move |_| Ok(body.clone()));
        let (_, stream, kind) = (t.boot)();
        rig.tick(stream, kind).unwrap();
        rig.advance((t.cadence_ms)(&s) + MINUTE_MS).unwrap();
        let count = |rig: &runtime::taskrig::TaskRig| {
            rig.requested().iter().filter(|q| q.name == observe).count()
        };
        let before = count(&rig);
        rig.deliver(
            runtime::event::STORE_STREAM,
            runtime::StoreChanged {
                rev: 10,
                keys: vec![key.into()],
                reload: false,
                ..Default::default()
            }
            .kind(),
        )
        .unwrap();
        rig.advance(MINUTE_MS).unwrap();
        count(&rig) > before
    }

    /// How many observes of `name` one `file.changed` naming `path` asks for, under `s`.
    fn observes_after_a_file_change(name: &str, s: &Settings, path: &std::path::Path) -> usize {
        const MINUTE_MS: u64 = 60_000;
        let t = all().find(|t| t.name == name).unwrap();
        let observe = t.runners.first().map_or(t.effects[0], |r| r.0);
        let mut rig = runtime::taskrig::TaskRig::new(1, crate::waking(t, s, (t.build)(s)))
            .unwrap()
            .with_sweep();
        for effect in t.effects {
            rig = rig.double(effect, |_| Ok(String::new()));
        }
        let body = match name {
            n if n == a::batcher_forge::NAME => {
                serde_json::to_string(&a::batcher_forge::Snapshot::default()).unwrap()
            }
            n if n == a::batcher_local::NAME => {
                serde_json::to_string(&a::batcher_local::Snapshot::default()).unwrap()
            }
            n if n == a::queue_step::NAME => {
                serde_json::to_string(&a::queue_step::Snapshot::default()).unwrap()
            }
            n if n == c::hel_sweep::NAME => {
                serde_json::to_string(&c::hel_sweep::Snapshot::default()).unwrap()
            }
            _ => match idle_answer(observe) {
                runtime::Outcome::Succeeded(body) => body,
                _ => String::new(),
            },
        };
        rig = rig.double(observe, move |_| Ok(body.clone()));
        let (_, stream, kind) = (t.boot)();
        rig.tick(stream, kind).unwrap();
        rig.advance((t.cadence_ms)(s) + MINUTE_MS).unwrap();
        let count = |rig: &runtime::taskrig::TaskRig| {
            rig.requested().iter().filter(|q| q.name == observe).count()
        };
        let before = count(&rig);
        let change = runtime::FileChanged {
            seq: 1,
            paths: vec![path.to_string_lossy().into_owned()],
            overflow: false,
            ..Default::default()
        };
        rig.deliver(runtime::event::FILE_STREAM, change.kind())
            .unwrap();
        rig.advance((t.cadence_ms)(s) + MINUTE_MS).unwrap();
        count(&rig) - before
    }

    #[test_id(tfd4r7q)]
    #[test]
    fn a_file_change_to_each_path_a_task_decides_from_wakes_it_once() {
        let (mut s, tree) = settings_over_a_tree();
        let run = s.world.run_dir.clone();
        let repo = tree.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        for args in [
            vec!["init", "-q", "-b", "main"],
            vec![
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.invalid",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "x",
            ],
        ] {
            assert!(std::process::Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(&args)
                .status()
                .unwrap()
                .success());
        }
        let releases = tree.path().join("releases");
        std::fs::create_dir_all(releases.join("r1")).unwrap();
        let map = tree.path().join("repos.map");
        std::fs::write(&map, format!("planted|{}|push|main||\n", repo.display())).unwrap();
        let toml = spira_config::process::fixture_toml(
            tree.path(),
            &[
                ("SPIRA_REPO_MAP", map.to_str().unwrap()),
                ("SPIRA_HOME_REPO", "planted"),
            ],
        );
        let _env = testkit::env(&[
            ("SPIRA_REPO_MAP", map.to_str()),
            ("SPIRA_TOML", toml.to_str()),
            ("SPIRA_REPO", Some("")),
            ("SPIRA_HOME_REPO", Some("planted")),
            ("SPIRA_RELEASE", releases.join("r1").to_str()),
        ]);
        for dir in [
            "holds/standing/h1",
            "capacity-pause.d",
            "worktree/wt1",
            "gate-admission",
            "foreign-cache/r/runs",
            "cr/1",
            "hold-diagnosis",
        ] {
            std::fs::create_dir_all(run.join(dir)).unwrap();
        }
        std::fs::create_dir_all(s.world.wiki.join("wiki/projects/p")).unwrap();
        s.task_config
            .insert("SPIRA_IDENTITY_PROJECTS".into(), "wiki/projects".into());
        s.task_config
            .insert("SPIRA_RUN".into(), run.display().to_string());
        s.task_config.insert(
            c::sweep_reclaim::CACHE_DIR_KEY.into(),
            tree.path().join("cache").display().to_string(),
        );
        let roots = repo_roots();
        assert!(
            !roots.is_empty(),
            "no registered repository: the object rows below would prove nothing"
        );
        let mut table: Vec<(&str, std::path::PathBuf)> = vec![
            (
                standing::hold_sweep::NAME,
                run.join("hold-diagnosis/sp-a-poison-1.answer.json"),
            ),
            (a::sentinel_call::NAME, run.join("worktree/wt1/marker")),
            (
                a::sift::NAME,
                s.world.wiki.join("wiki/projects/p/identity.md"),
            ),
            (a::gate_worker::NAME, run.join("gate-admission/lease")),
            (a::gate_worker::NAME, run.join("rounds/r1.event")),
            (a::sweep_target::NAME, run.join("foreign-cache/r/runs/run1")),
            (c::hel_sweep::NAME, run.join("hold-x.pid")),
            (e::watch_transitions::NAME, run.join("gate-admission/lease")),
            (cr_cadence::NAME, run.join("cr/1/review.json")),
            (c::hel_reap_terminal::NAME, run.join("worktree/wt1/.git")),
            (
                c::sweep_reclaim::NAME,
                run.join(c::sweep_reclaim::RECONCILER_LOG),
            ),
            (a::batcher_forge::NAME, s.world.repo_map.clone()),
            (a::sentinel_pass::NAME, s.world.repo_map.clone()),
            (
                a::sentinel_pass::NAME,
                run.join("hold-diagnosis/sp-a-strand-1.answer.json"),
            ),
            (a::sentinel_call::NAME, releases.join("current")),
            (a::sentinel_pass::NAME, releases.join("current")),
        ];
        for root in &roots {
            let (_, common) = spira_config::git_refs::git_dirs(root).unwrap();
            table.push((c::sweep_reclaim::NAME, common.join("objects/pack/x.pack")));
            table.push((c::sweep_reclaim::NAME, common.join("objects/ab")));
        }
        let mut failures = vec![];
        for (name, path) in &table {
            let seen = observes_after_a_file_change(name, &s, path);
            if seen != 1 {
                failures.push(format!(
                    "{name}: a change to {} ran {seen} observes, not one",
                    path.display()
                ));
            }
        }
        drop(tree);
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    #[test_id(tpvqg8u)]
    #[tokio::test]
    async fn a_write_in_the_run_directory_wakes_hel_sweep_only_when_it_is_a_holder_record() {
        let (s, _tree) = settings_over_a_tree();
        let run = s.world.run_dir.clone();
        std::fs::create_dir_all(&run).unwrap();
        let declared = c::hel_sweep::files(&s);
        let mut watch = crate::sources::watch::platform().unwrap();
        watch.add_all(&run).unwrap();
        // Written before the source starts, so both are in its first batch.
        for name in ["dwarf-builder-x.lease", "hold-x.pid"] {
            std::fs::write(run.join(name), "1").unwrap();
        }
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        let watched = declared.clone();
        let running =
            tokio::spawn(async move { crate::sources::files::run(&watched, watch, tx).await });
        let heard =
            runtime::FileChanged::parse(&rx.recv().await.expect("one file.changed").kind.body)
                .unwrap();
        running.abort();
        assert_eq!(
            heard.paths,
            [run.join("hold-x.pid").to_string_lossy().into_owned()]
        );
        for (name, wakes) in [
            ("dwarf-builder-x.lease", 0),
            ("hold-x.pid", 1),
            ("hold-x.unit", 1),
            ("dwarf-builder-x.pid", 1),
        ] {
            assert_eq!(
                observes_after_a_file_change(c::hel_sweep::NAME, &s, &run.join(name)),
                wakes,
                "{name}"
            );
        }
    }

    fn landing_rig(
        merged: std::sync::Arc<std::sync::atomic::AtomicBool>,
        reads: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    ) -> (runtime::taskrig::TaskRig, &'static Task) {
        use a::landing::{BeadRow, Branch, PrState, Repo, Snapshot};
        use std::sync::atomic::Ordering;
        let s = crate::settings::fixture();
        let t = all().find(|t| t.name == a::landing::NAME).unwrap();
        let mut rig = runtime::taskrig::TaskRig::new(1, crate::waking(t, &s, (t.build)(&s)))
            .unwrap()
            .with_sweep();
        for effect in t.effects {
            rig = rig.double(effect, |_| Ok(String::new()));
        }
        rig = rig.double(a::landing::OBSERVE, move |_| {
            reads.fetch_add(1, Ordering::SeqCst);
            let pr_state = if merged.load(Ordering::SeqCst) {
                PrState::Merged
            } else {
                PrState::Open
            };
            let bead = BeadRow {
                id: "sp-a".into(),
                repo: "spira".into(),
                handed_on: true,
                ..Default::default()
            };
            let branch = Branch {
                br: "spira/sp-a".into(),
                tip: "t1".into(),
                bead: Some(bead),
                pr_state,
                merge_sha: Some("m1".into()),
                ..Default::default()
            };
            Ok(serde_json::to_string(&Snapshot {
                forge_enabled: true,
                at: 1,
                repos: vec![Repo {
                    name: "spira".into(),
                    branches: vec![branch],
                    ..Default::default()
                }],
                ..Default::default()
            })
            .unwrap())
        });
        let (_, stream, kind) = (t.boot)();
        rig.tick(stream, kind).unwrap();
        (rig, t)
    }

    #[test_id(t3k8hk8)]
    #[test]
    fn a_pull_request_delivery_makes_landing_record_the_merged_branch_landed_with_no_time_passing()
    {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        let (merged, reads) = (
            std::sync::Arc::new(AtomicBool::new(false)),
            std::sync::Arc::new(AtomicUsize::new(0)),
        );
        let (mut rig, _) = landing_rig(merged.clone(), reads.clone());
        let asked = |rig: &runtime::taskrig::TaskRig| {
            rig.requested()
                .iter()
                .filter(|q| q.name == a::landing::DELIVER_PR_MERGED)
                .count()
        };
        assert_eq!(
            (reads.load(Ordering::SeqCst), asked(&rig)),
            (1, 0),
            "the boot read finds the pull request open"
        );
        rig.advance(24 * 3_600_000).unwrap();
        assert_eq!(
            reads.load(Ordering::SeqCst),
            1,
            "a day of the clock alone read nothing"
        );
        merged.store(true, Ordering::SeqCst);
        let before = rig.now();
        rig.deliver(
            runtime::FORGE_STREAM,
            runtime::ForgeChanged {
                repository: "acme/widgets".into(),
                kind: runtime::ForgeKind::PullRequest,
                number: Some(7),
            }
            .kind(),
        )
        .unwrap();
        assert_eq!(rig.now(), before, "no virtual time was advanced");
        assert_eq!(
            asked(&rig),
            1,
            "the delivery woke landing, which recorded the merge"
        );
    }

    #[test_id(td8w8dm)]
    #[test]
    fn a_virtual_day_with_no_delivery_makes_landing_read_nothing_from_the_forge() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        let reads = std::sync::Arc::new(AtomicUsize::new(0));
        let (mut rig, _) = landing_rig(std::sync::Arc::new(AtomicBool::new(false)), reads.clone());
        rig.advance(24 * 3_600_000).unwrap();
        assert_eq!(reads.load(Ordering::SeqCst), 1, "only the boot read");
    }

    #[test_id(tlk0wak)]
    #[test]
    fn a_look_is_declared_but_wakes_nothing() {
        let base = *all().find(|t| t.name == claim_count::NAME).unwrap();
        let row = Task {
            reads: Reads::Looks {
                wakes: &["lifecycle/"],
                looks: &["events/"],
            },
            ..base
        };
        assert_eq!(row.reads.declared(), ["lifecycle/", "events/"]);
        let s = crate::settings::fixture();
        let reg = crate::waking(&row, &s, (row.build)(&s));
        assert_eq!(
            reg.wake.as_ref().expect("woken by its wakes").reads,
            ["lifecycle/"]
        );
        assert_eq!(prefixes_of([row].iter()), ["lifecycle/"]);
        assert!(
            observes_after_a_change_under(claim_count::NAME, "lifecycle/x"),
            "a change under a wake runs nothing, so the silence below proves nothing"
        );
        assert!(
            !observes_after_a_change_under(claim_count::NAME, "events/x"),
            "a change under a look ran an observe"
        );
    }

    #[test_id(tr7cv3m)]
    #[test]
    fn a_deliveries_change_runs_the_cockpit_minute_tier_observe() {
        assert!(observes_after_a_change_under(
            g::cockpit_tier_60s::NAME,
            "deliveries/x"
        ));
    }

    #[test_id(tnc9dol)]
    #[test]
    fn a_lifecycle_readiness_deliveries_or_lock_change_runs_no_closeout_observe_and_a_closeout_row_does(
    ) {
        let name = f::intake_gh_closeout::NAME;
        assert!(
            observes_after_a_change_under(name, "gh-closeout/x"),
            "a change under its wake runs nothing, so the silence below proves nothing"
        );
        for key in [
            "lifecycle/x",
            "readiness/x",
            "deliveries/x",
            "locks/lifecycle/x",
        ] {
            assert!(!observes_after_a_change_under(name, key), "{key}");
        }
    }

    #[test_id(tabml66)]
    #[test]
    fn a_lock_change_runs_no_skuld_drafts_observe_and_a_planning_change_does() {
        assert!(
            observes_after_a_change_under(skuld_drafts::NAME, "planning/x"),
            "a change under its wake runs nothing, so the silence below proves nothing"
        );
        assert!(!observes_after_a_change_under(
            skuld_drafts::NAME,
            "locks/lifecycle/x"
        ));
    }

    #[test_id(t6dyrxw)]
    #[test]
    fn the_cockpit_minute_tier_closeout_and_skuld_drafts_rows_declare_what_they_read() {
        let row = |name: &str| {
            all()
                .find(|t| t.name == name)
                .unwrap_or_else(|| panic!("no row {name}"))
                .reads
        };
        let pin = |name: &str, wakes: &[&str], looks: &[&str]| {
            let r = row(name);
            assert_eq!((r.prefixes(), r.looks()), (wakes, looks), "{name}");
        };
        pin(
            g::cockpit_tier_60s::NAME,
            &[
                "lifecycle/",
                "readiness/",
                "batches/",
                "planning/",
                "asks/",
                "edges/",
                "stays/",
                "telemetry/sections/",
                "deliveries/",
            ],
            &["locks/lifecycle/"],
        );
        pin(
            f::intake_gh_closeout::NAME,
            &["gh-closeout/"],
            &[
                "deliveries/",
                "lifecycle/",
                "locks/lifecycle/",
                "readiness/",
            ],
        );
        pin(
            skuld_drafts::NAME,
            &["lifecycle/", "planning/"],
            &["locks/lifecycle/"],
        );
    }

    #[test_id(tmecds5)]
    #[test]
    fn the_throughput_and_cockpit_tier_rows_declare_what_they_read() {
        let row = |name: &str| all().find(|t| t.name == name).unwrap().reads;
        let throughput = row(e::watch_throughput::NAME);
        assert_eq!(
            (throughput.prefixes(), throughput.looks()),
            (
                &["lifecycle/", "batches/", "deliveries/", "planning/"][..],
                &["locks/lifecycle/", "readiness/", "incidents/", "history/"][..]
            )
        );
        let tier5 = row(g::cockpit_tier_5s::NAME);
        assert_eq!(
            (tier5.prefixes(), tier5.looks()),
            (
                &[
                    "lifecycle/",
                    "readiness/",
                    "batches/",
                    "planning/",
                    "conditions/",
                    "asks/",
                    "mendings/",
                    "landed/",
                    "deliveries/"
                ][..],
                &["locks/lifecycle/"][..]
            )
        );
        let tier60 = row(g::cockpit_tier_60s::NAME);
        assert_eq!(
            (tier60.prefixes(), tier60.looks()),
            (
                &[
                    "lifecycle/",
                    "readiness/",
                    "batches/",
                    "planning/",
                    "asks/",
                    "edges/",
                    "stays/",
                    "telemetry/sections/",
                    "deliveries/"
                ][..],
                &["locks/lifecycle/"][..]
            )
        );
    }

    #[test_id(ttk52oy)]
    #[test]
    fn the_watched_files_are_the_union_of_every_rows_declared_files_each_once() {
        let s = crate::settings::fixture();
        let base = *all().next().unwrap();
        let (a, b) = (
            Task {
                files: |_| vec!["d/one".into(), "d/two".into()],
                ..base
            },
            Task {
                files: |_| vec!["d/two".into(), "e".into()],
                ..base
            },
        );
        assert_eq!(
            files_of([a, b].iter(), &s),
            ["d/one", "d/two", "e"].map(std::path::PathBuf::from)
        );
    }

    #[test_id(ta3snng)]
    #[test]
    fn a_lifecycle_readiness_planning_or_delivery_change_wakes_the_sentinel_pass_which_keeps_no_period(
    ) {
        let row = all().find(|t| t.name == a::sentinel_pass::NAME).unwrap();
        assert_eq!(
            row.reads.prefixes(),
            [
                "lifecycle/",
                "readiness/",
                "planning/",
                "deliveries/",
                "asks/",
                "telemetry/sections/"
            ]
        );
        assert_eq!(row.reads.looks(), ["events/", "locks/lifecycle/", "facts/"]);
        let wake = crate::registrations(&crate::settings::fixture())
            .into_iter()
            .find(|r| r.name == a::sentinel_pass::NAME)
            .unwrap()
            .wake
            .expect("woken by its reads");
        assert_eq!(
            wake.period_ms, None,
            "it runs on what it declared and on a due it arms, never on a period"
        );
    }

    #[test_id(tnac1pr)]
    #[test]
    fn a_section_change_reaches_the_sentinel_pass_wake_and_an_events_change_does_not() {
        let wake = crate::registrations(&crate::settings::fixture())
            .into_iter()
            .find(|r| r.name == a::sentinel_pass::NAME)
            .unwrap()
            .wake
            .expect("woken by its reads");
        let reaches = |key: &str| wake.reads.iter().any(|p| key.starts_with(*p));
        assert!(reaches("telemetry/sections/Round/a"));
        assert!(!reaches("events/00000000000000000001"));
        assert!(!reaches("facts/sp-x/r1/0000"));
    }

    #[test_id(tqojuex)]
    #[test]
    fn an_item_facts_change_wakes_the_steward_change_which_judges_from_it_and_not_the_reconciler() {
        let rows = crate::registrations(&crate::settings::fixture());
        let woken = |name: &str| {
            let wake = rows
                .iter()
                .find(|r| r.name == name)
                .and_then(|r| r.wake.as_ref())
                .unwrap_or_else(|| panic!("{name} is woken by its reads"));
            wake.reads
                .iter()
                .any(|p| "facts/sp-x/r1/0000".starts_with(*p))
        };
        assert!(woken(steward_change::NAME));
        assert!(!woken(reconciler::NAME));
    }

    #[test_id(tn4audp)]
    #[test]
    fn a_lifecycle_readiness_or_planning_change_wakes_the_sentinel_call_which_keeps_no_period() {
        let row = all().find(|t| t.name == a::sentinel_call::NAME).unwrap();
        assert_eq!(
            row.reads.prefixes(),
            ["lifecycle/", "readiness/", "planning/"]
        );
        assert_eq!(row.reads.looks(), ["locks/lifecycle/"]);
        let wake = crate::registrations(&crate::settings::fixture())
            .into_iter()
            .find(|r| r.name == a::sentinel_call::NAME)
            .unwrap()
            .wake
            .expect("woken by its reads");
        assert_eq!(
            wake.period_ms, None,
            "it runs on what it declared and on a due it arms, never on a period"
        );
    }

    #[test_id(tgw04ey)]
    #[test]
    fn a_row_with_no_declared_period_runs_no_tick_for_time_and_every_row_has_a_wake() {
        let s = crate::settings::fixture();
        let regs = crate::registrations(&s);
        let wake = |name: &str| regs.iter().find(|r| r.name == name).unwrap().wake.clone();
        let cadence = |name: &str| (all().find(|t| t.name == name).unwrap().cadence_ms)(&s);
        let only = wake(claim_count::NAME).expect("claim-count declares its reads");
        assert_eq!(
            (only.period_ms, only.min_gap_ms),
            (None, cadence(claim_count::NAME))
        );
        let polled = wake(design_asks::NAME).expect("design-asks declares its reads");
        assert_eq!(
            (polled.period_ms, polled.min_gap_ms),
            (None, cadence(design_asks::NAME))
        );
        assert_eq!(
            wake(writer_grants::NAME)
                .expect("every row has a wake")
                .period_ms,
            None
        );
        assert_eq!(
            wake(heartbeat::NAME)
                .expect("every row has a wake")
                .period_ms,
            Some(cadence(heartbeat::NAME))
        );
        assert!(
            regs.iter().all(|r| r.wake.is_some()),
            "a row without a wake keeps its own timer unseen by the engine"
        );
    }

    #[test_id(tzeu8r1)]
    #[test]
    fn the_writer_grants_row_wakes_when_an_activation_ends_and_when_the_store_server_starts_or_retakes_its_verdict(
    ) {
        let s = crate::settings::fixture();
        let wake = crate::registrations(&s)
            .into_iter()
            .find(|r| r.name == writer_grants::NAME)
            .unwrap()
            .wake
            .unwrap();
        assert!(
            wake.files
                .contains(&s.world.run_dir.join("release/activating")),
            "{:?}",
            wake.files
        );
        assert_eq!(wake.topics, ["serve/spira-lc", "serve/writer-grants"]);
    }

    #[test_id(tjcbvgc)]
    #[test]
    fn the_flow_monitor_wakes_on_the_slot_samples_and_the_halt_flag_it_reads() {
        let s = crate::settings::fixture();
        let wake = crate::registrations(&s)
            .into_iter()
            .find(|r| r.name == reconciler_flow::NAME)
            .unwrap()
            .wake
            .unwrap();
        let slots = tsd::family_path(&s.world.run_dir, "slots");
        assert!(
            wake.files.contains(&slots),
            "{} is read and not watched: {:?}",
            slots.display(),
            wake.files
        );
        assert!(wake
            .topics
            .iter()
            .any(|t| t == spira_pub::topics::WORLD_STATE));
        assert_eq!((wake.period_ms, wake.backstop_ms), (None, None));
    }

    #[test_id(trbl2p7)]
    #[test]
    fn the_rows_that_decide_from_a_bead_transition_wake_on_its_lifecycle_key_and_not_on_the_audit_or_the_journal(
    ) {
        let s = crate::settings::fixture();
        let regs = crate::registrations(&s);
        let (audit, journal) = (state_store::events_key(7), "runtime/state/t/k");
        for name in [
            readiness_dependents::NAME,
            reconciler_flow::NAME,
            b::reconcile_content::NAME,
        ] {
            let wake = regs
                .iter()
                .find(|r| r.name == name)
                .unwrap()
                .wake
                .clone()
                .unwrap_or_else(|| panic!("{name} declares its reads"));
            let names = |key: &str| wake.reads.iter().any(|p| key.starts_with(p));
            assert!(
                names("lifecycle/sp-x"),
                "{name} must wake on a bead transition"
            );
            assert!(
                !names(&audit) && !names(journal),
                "{name} wakes on a write that is no bead transition"
            );
        }
    }

    /// Counts what reaches the journal: turns committed and poison reads.
    struct Counting {
        inner: std::sync::Arc<runtime::MemJournal>,
        commits: std::sync::atomic::AtomicU64,
        poison_reads: std::sync::atomic::AtomicU64,
    }

    impl runtime::Journal for Counting {
        fn record(&self, ev: &runtime::Event) {
            self.inner.record(ev)
        }
        fn boot(&self) -> runtime::Result<runtime::Boot> {
            self.inner.boot()
        }
        fn commit(&self, turn: &runtime::Turn) -> runtime::Result<()> {
            self.commits
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.inner.commit(turn)
        }
        fn poison(&self, p: &runtime::Poison) -> runtime::Result<()> {
            self.inner.poison(p)
        }
        fn poisoned(
            &self,
            stream: &runtime::StreamKey,
        ) -> runtime::Result<Option<runtime::Poison>> {
            self.poison_reads
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.inner.poisoned(stream)
        }
        fn poisoned_all(&self) -> runtime::Result<Vec<runtime::Poison>> {
            self.poison_reads
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.inner.poisoned_all()
        }
    }

    fn answer_every_effect(e: &mut runtime::Engine, asked: &mut u64) {
        use runtime::Executor;
        for p in e.pending_effects() {
            *asked += 1;
            let out = if p.spec.name == readiness_dependents::LOOK {
                runtime::Outcome::Succeeded(r#"{"through":1,"keys":[]}"#.into())
            } else {
                runtime::Outcome::Failed("scripted".into())
            };
            e.complete(&p.key, out).unwrap();
        }
        e.run_until_idle().unwrap();
    }

    #[test_id(t4l3har)]
    #[test]
    fn an_idle_hour_of_the_four_store_only_rows_runs_nothing_commits_nothing_and_reads_no_poison() {
        use runtime::ports::Clock;
        use runtime::Executor;
        let s = crate::settings::fixture();
        let only = [
            d::broker_exec::NAME,
            readiness_dependents::NAME,
            claim_count::NAME,
            supersede_duty::NAME,
        ];
        let regs: Vec<Registration> = crate::registrations(&s)
            .into_iter()
            .filter(|r| only.contains(&r.name.as_str()))
            .collect();
        assert_eq!(regs.len(), 4);
        let clock = runtime::ports::VirtualClock::new(0);
        let changes = std::sync::Arc::new(runtime::changes::ScriptedChanges::default());
        let journal = std::sync::Arc::new(Counting {
            inner: runtime::MemJournal::new(),
            commits: Default::default(),
            poison_reads: Default::default(),
        });
        let mut e =
            runtime::Engine::open(journal.clone(), std::sync::Arc::new(clock.clone()), regs, 1)
                .unwrap()
                .with_sweep(60_000, changes.clone());
        changes.set(1);
        for name in only {
            let (_, stream, kind) = (all().find(|t| t.name == name).unwrap().boot)();
            e.start(stream, kind);
        }
        let mut asked = 0;
        e.run_until_idle().unwrap();
        answer_every_effect(&mut e, &mut asked);
        assert!(
            asked > 0,
            "the boot ticks asked for nothing, so the quiet below proves nothing"
        );
        let (commits, reads) = (
            journal.commits.load(std::sync::atomic::Ordering::SeqCst),
            journal
                .poison_reads
                .load(std::sync::atomic::Ordering::SeqCst),
        );
        asked = 0;
        for _ in 0..61 {
            clock.advance(60_000);
            e.run_until_idle().unwrap();
            answer_every_effect(&mut e, &mut asked);
        }
        assert_eq!(asked, 0, "an effect ran in an idle hour");
        assert_eq!(
            (
                journal.commits.load(std::sync::atomic::Ordering::SeqCst),
                journal
                    .poison_reads
                    .load(std::sync::atomic::Ordering::SeqCst)
            ),
            (commits, reads)
        );
        let next = e.next_timer_at();
        assert_eq!(next, Some(clock.now_ms() + 60_000));
        for t in e.status().tasks {
            assert_eq!(t.next_due_at, next, "{}", t.name);
        }
    }

    /// The answer each CORE row's observe gets when nothing in the world has moved.
    fn idle_answer(effect: &str) -> runtime::Outcome {
        let far = 4_000_000_000u64;
        let body = match effect {
            e if e == cr_cadence::OBSERVE => format!(r#"{{"reviews":[],"due_at":{far},"blocker":null}}"#),
            e if e == asks::OBSERVE => r#"{"open":[],"moot":[]}"#.into(),
            e if e == design_asks::OBSERVE => r#"{"failure":null,"asks":"","pages":[]}"#.into(),
            e if e == brain_dirty::OBSERVE => r#"{"wiki":"","not_repo":false,"dirty":[]}"#.into(),
            e if e == writer_grants::OBSERVE => r#"{"checked_at":1,"writer":true,"missing":[],"error":null}"#.into(),
            e if e == supersede_duty::OBSERVE => r#"{"held":[]}"#.into(),
            e if e == skuld_drafts::OBSERVE => r#"{"through":1,"requests":[]}"#.into(),
            e if e == steward_change::OBSERVE => r#"{"through":1,"items":[]}"#.into(),
            e if e == f::intake_gh_closeout::OBSERVE => r#"{"halted":false,"pending":{"Ok":0},"rev":""}"#.into(),
            e if e == claim_count::OBSERVE => r#"{"rows":[]}"#.into(),
            e if e == reconciler_flow::OBSERVE => serde_json::to_string(&reconciler_flow::FlowSnapshot::halted(1)).unwrap(),
            e if e == wake_audit::READS => "[]".into(),
            e if e == reconciler_rows::PASS => serde_json::to_string(&crate::row_host::PassOut::default()).unwrap(),
            e if e == standing::hold_sweep::OBSERVE || e == standing::suspension_reminders::OBSERVE => serde_json::to_string(&::reconciler::Observation::default()).unwrap(),
            e if e == bead_sweep::OBSERVE => r#"{"rows":[],"content":[],"terminal":[],"stops":[],"reserved":[],"carried":[],"pr_repos":[]}"#.into(),
            e if e == publish_backlog::OBSERVE => r#"{"repos":[]}"#.into(),
            e if e == deploy_verdict::OBSERVE => r#"{"repos":[]}"#.into(),
            e if e == overrides::APPLY => String::new(),
            e if e == readiness_dependents::LOOK => r#"{"through":1,"keys":[]}"#.into(),
            e if e == heartbeat::PING => String::new(),
            e if e == e::watch_off_box::OBSERVE => serde_json::to_string(&e::watch_off_box::Snapshot::NoDestination).unwrap(),
            _ => return runtime::Outcome::Failed("scripted".into()),
        };
        runtime::Outcome::Succeeded(body)
    }

    fn answer_idle(e: &mut runtime::Engine, asked: &mut u64) {
        use runtime::Executor;
        for p in e.pending_effects() {
            *asked += 1;
            e.complete(&p.key, idle_answer(&p.spec.name)).unwrap();
        }
        e.run_until_idle().unwrap();
    }

    #[test_id(tro3ej7)]
    #[test]
    fn an_idle_hour_of_the_core_rows_runs_none_of_their_observes() {
        use runtime::ports::Clock;
        use runtime::Executor;
        let s = crate::settings::fixture();
        let periodless: Vec<&str> = CORE
            .iter()
            .filter(|t| t.period.is_none())
            .map(|t| t.name)
            .collect();
        let regs: Vec<Registration> = crate::registrations(&s)
            .into_iter()
            .filter(|r| periodless.contains(&r.name.as_str()))
            .collect();
        assert_eq!(regs.len(), periodless.len());
        assert!(periodless.len() > 10, "{periodless:?}");
        let clock = runtime::ports::VirtualClock::new(0);
        let changes = std::sync::Arc::new(runtime::changes::ScriptedChanges::default());
        let mut e = runtime::Engine::open(
            runtime::MemJournal::new(),
            std::sync::Arc::new(clock.clone()),
            regs,
            1,
        )
        .unwrap()
        .with_sweep(60_000, changes.clone());
        changes.set(1);
        for name in &periodless {
            let (_, stream, kind) = (CORE.iter().find(|t| t.name == *name).unwrap().boot)();
            e.start(stream, kind);
        }
        let mut asked = 0;
        e.run_until_idle().unwrap();
        answer_idle(&mut e, &mut asked);
        assert!(
            asked > 0,
            "the boot ticks asked for nothing, so the quiet below proves nothing"
        );
        asked = 0;
        for _ in 0..61 {
            clock.advance(60_000);
            e.run_until_idle().unwrap();
            answer_idle(&mut e, &mut asked);
        }
        assert_eq!(asked, 0, "an effect ran in an idle hour");
        assert!(e.next_timer_at().is_some_and(|at| at >= clock.now_ms()));
    }

    /// How many causes row `t` declares, and what is wrong with it where one change to a cause does not run it once within its `min_gap_ms`.
    fn run_row_once_per_cause(t: &Task, s: &Settings) -> (usize, Vec<String>) {
        use runtime::Executor;
        let reg = crate::registration(t, s).with_mode(s.task_modes[t.name]);
        let wake = reg.wake.clone().unwrap();
        let gap = (t.cadence_ms)(s);
        let clock = runtime::ports::VirtualClock::new(0);
        let changes = std::sync::Arc::new(runtime::changes::ScriptedChanges::default());
        let mut e = runtime::Engine::open(
            runtime::MemJournal::new(),
            std::sync::Arc::new(clock.clone()),
            vec![reg],
            1,
        )
        .unwrap()
        .with_sweep(60_000, changes.clone());
        changes.set(1);
        let (_, stream, kind) = (t.boot)();
        e.start(stream, kind);
        let mut asked = 0;
        e.run_until_idle().unwrap();
        answer_idle(&mut e, &mut asked);
        clock.advance(gap);
        e.run_until_idle().unwrap();
        answer_idle(&mut e, &mut asked);
        let mut causes: Vec<(String, runtime::EventKind, &str)> = vec![];
        for (i, prefix) in wake.reads.iter().enumerate() {
            let change = runtime::StoreChanged {
                rev: 10 + i as u64,
                keys: vec![format!("{prefix}x")],
                reload: false,
                ..Default::default()
            };
            causes.push((
                format!("store {prefix}"),
                change.kind(),
                runtime::event::STORE_STREAM,
            ));
        }
        for (i, file) in wake.files.iter().enumerate() {
            let change = runtime::FileChanged {
                seq: i as u64,
                paths: vec![file.to_string_lossy().into_owned()],
                overflow: false,
                ..Default::default()
            };
            causes.push((
                format!("file {}", file.display()),
                change.kind(),
                runtime::event::FILE_STREAM,
            ));
        }
        for unit in &wake.units {
            // `*` is every unit, so any one stands for it.
            let name = if unit == "*" { "planted.service" } else { unit };
            causes.push((
                format!("unit {unit}"),
                runtime::units::scripted_end(name, "success"),
                runtime::TOPIC_STREAM,
            ));
        }
        let mut problems = vec![];
        let declared = causes.len();
        for (n, (what, kind, stream)) in causes.into_iter().enumerate() {
            let mut observes = 0;
            e.submit(&format!("cause/{n}"), stream, kind).unwrap();
            e.run_until_idle().unwrap();
            answer_idle(&mut e, &mut observes);
            clock.advance(gap);
            e.run_until_idle().unwrap();
            answer_idle(&mut e, &mut observes);
            if observes != 1 {
                problems.push(format!(
                    "{}: {what} ran {observes} observes within {gap} ms, not one",
                    t.name
                ));
            }
            clock.advance(gap);
            e.run_until_idle().unwrap();
            answer_idle(&mut e, &mut observes);
        }
        (declared, problems)
    }

    /// Settings whose wiki, mail and queue directories exist, so the declarations that walk or list them have something to find.
    fn settings_over_a_tree() -> (Settings, testkit::TempDir) {
        let tree = testkit::TempDir::new("core-causes");
        for dir in [
            "wiki/sub/deep",
            "wiki/.git",
            "wiki/wiki/projects/p/designs",
            "mail/box/new",
            "mail/box/cur",
            "queue/repo",
            "run",
            "overrides",
        ] {
            std::fs::create_dir_all(tree.path().join(dir)).unwrap();
        }
        let mut s = crate::settings::fixture();
        let at = |p: &str| tree.path().join(p);
        (
            s.world.wiki,
            s.world.mail,
            s.world.run_dir,
            s.world.queue_dir,
        ) = (at("wiki"), at("mail"), at("run"), at("queue"));
        (s.world.overrides_dir, s.lc_socket) = (at("overrides"), at("lc.sock"));
        (s, tree)
    }

    #[test_id(t5avidf)]
    #[test]
    fn no_core_row_without_a_period_waits_on_the_store_sweep_alone() {
        let (s, _tree) = settings_over_a_tree();
        let event_fed = [margin_comments::NAME, forge_hook::NAME];
        let bare: Vec<&str> = CORE
            .iter()
            .filter(|t| {
                t.period.is_none()
                    && t.forge.is_empty()
                    && t.reads.prefixes().is_empty()
                    && (t.files)(&s).is_empty()
                    && (t.units)(&s).is_empty()
            })
            .map(|t| t.name)
            .collect();
        assert_eq!(
            bare, event_fed,
            "a row with no period, reads, files or units is woken by nothing but its own events"
        );
    }

    #[test_id(t6ofsj8)]
    #[test]
    fn every_declared_cause_of_a_core_row_wakes_it_once() {
        let (s, _tree) = settings_over_a_tree();
        let files: Vec<std::path::PathBuf> = all().flat_map(|t| (t.files)(&s)).collect();
        for (what, want) in [
            ("the brain's subdirectory", "wiki/sub/deep"),
            ("a project's designs", "wiki/wiki/projects/p/designs"),
            ("a mailbox's new", "mail/box/new"),
            ("a mailbox's cur", "mail/box/cur"),
            ("a repo's integrations", "queue/repo/integrations"),
        ] {
            assert!(
                files.iter().any(|f| f.ends_with(want)),
                "no row declares {what}"
            );
        }
        let mut causes = 0;
        for t in CORE.iter().filter(|t| t.name != reconciler::NAME) {
            let (declared, problems) = run_row_once_per_cause(t, &s);
            causes += declared;
            assert!(problems.is_empty(), "{problems:?}");
        }
        assert!(causes > 20, "{causes} declared causes");
    }

    fn readiness_rig() -> (
        runtime::Engine,
        runtime::ports::VirtualClock,
        std::sync::Arc<runtime::changes::ScriptedChanges>,
    ) {
        use runtime::Executor;
        let s = crate::settings::fixture();
        let row = all()
            .find(|t| t.name == readiness_dependents::NAME)
            .unwrap();
        let regs =
            vec![crate::registration(row, &s).with_mode(s.task_modes[readiness_dependents::NAME])];
        let clock = runtime::ports::VirtualClock::new(0);
        let changes = std::sync::Arc::new(runtime::changes::ScriptedChanges::default());
        changes.set(1);
        let mut e = runtime::Engine::open(
            runtime::MemJournal::new(),
            std::sync::Arc::new(clock.clone()),
            regs,
            1,
        )
        .unwrap()
        .with_sweep(60_000, changes.clone());
        let (_, stream, kind) = readiness_dependents::ReadinessDependents::boot();
        e.start(stream, kind);
        e.run_until_idle().unwrap();
        (e, clock, changes)
    }

    fn asked(e: &runtime::Engine, name: &str) -> usize {
        use runtime::Executor;
        e.pending_effects()
            .iter()
            .filter(|p| p.spec.name == name)
            .count()
    }

    fn answer(e: &mut runtime::Engine, name: &str, out: runtime::Outcome) {
        use runtime::Executor;
        let key = e
            .pending_effects()
            .into_iter()
            .find(|p| p.spec.name == name)
            .unwrap_or_else(|| panic!("{name} not asked"))
            .key;
        e.complete(&key, out).unwrap();
        e.run_until_idle().unwrap();
    }

    #[test_id(tr4d8ua)]
    #[test]
    fn a_failed_readiness_run_is_looked_for_again_after_its_interval_and_before_any_sweep() {
        use runtime::Executor;
        for out in [
            runtime::Outcome::Failed("store down".into()),
            runtime::Outcome::TimedOut,
        ] {
            let (mut e, clock, _) = readiness_rig();
            answer(
                &mut e,
                readiness_dependents::LOOK,
                runtime::Outcome::Succeeded(r#"{"through":42,"keys":["sp-a"]}"#.into()),
            );
            answer(&mut e, readiness_dependents::RUN, out.clone());
            assert_eq!(asked(&e, readiness_dependents::LOOK), 0);
            let interval = crate::settings::fixture().readiness_dependents.interval_ms;
            assert!(interval < 60_000);
            clock.advance(interval);
            e.run_until_idle().unwrap();
            assert_eq!(
                asked(&e, readiness_dependents::LOOK),
                1,
                "{out:?}: asked again at its interval, not at the sweep"
            );
        }
    }

    #[test_id(tj9x5hc)]
    #[test]
    fn a_failed_readiness_look_is_looked_for_again_after_its_interval_and_before_any_sweep() {
        use runtime::Executor;
        for out in [
            runtime::Outcome::Failed("store down".into()),
            runtime::Outcome::TimedOut,
        ] {
            let (mut e, clock, _) = readiness_rig();
            answer(&mut e, readiness_dependents::LOOK, out.clone());
            clock.advance(crate::settings::fixture().readiness_dependents.interval_ms);
            e.run_until_idle().unwrap();
            assert_eq!(asked(&e, readiness_dependents::LOOK), 1, "{out:?}");
        }
    }

    #[test_id(tvrskln)]
    #[test]
    fn a_readiness_cursor_behind_the_head_looks_again_at_its_interval_with_the_store_quiet() {
        use crate::world::EVENT_SEQ_SPAN;
        use runtime::event::{StoreChanged, STORE_STREAM};
        use runtime::Executor;
        let interval = crate::settings::fixture().readiness_dependents.interval_ms;
        let full = 5 + EVENT_SEQ_SPAN;
        for (through, keys, again) in [
            (full, "[]", true),
            (full, r#"["sp-a"]"#, true),
            (full - 1, "[]", false),
            (full - 1, r#"["sp-a"]"#, false),
        ] {
            let (mut e, clock, _) = readiness_rig();
            answer(
                &mut e,
                readiness_dependents::LOOK,
                runtime::Outcome::Succeeded(r#"{"through":5,"keys":[]}"#.into()),
            );
            clock.advance(10_000);
            let c = StoreChanged {
                rev: 2,
                keys: vec!["lifecycle/sp-a".into()],
                reload: false,
                ..Default::default()
            };
            e.submit("c1", STORE_STREAM, c.kind()).unwrap();
            e.run_until_idle().unwrap();
            answer(
                &mut e,
                readiness_dependents::LOOK,
                runtime::Outcome::Succeeded(format!(r#"{{"through":{through},"keys":{keys}}}"#)),
            );
            if keys != "[]" {
                answer(
                    &mut e,
                    readiness_dependents::RUN,
                    runtime::Outcome::Succeeded(format!(r#"{{"through":{through},"changed":1}}"#)),
                );
            }
            clock.advance(interval);
            e.run_until_idle().unwrap();
            let looks: Vec<String> = e
                .pending_effects()
                .into_iter()
                .filter(|p| p.spec.name == readiness_dependents::LOOK)
                .map(|p| p.spec.input)
                .collect();
            let expected = if again {
                vec![format!(r#"{{"through":{through},"changed":0,"keys":[]}}"#)]
            } else {
                vec![]
            };
            assert_eq!(looks, expected, "through {through}, keys {keys}");
        }
    }

    #[test_id(tk1y6bo)]
    #[test]
    fn a_lifecycle_change_wakes_readiness_dependents_with_no_sweep_tick() {
        use runtime::event::{StoreChanged, STORE_STREAM};
        use runtime::Executor;
        let (mut e, clock, _) = readiness_rig();
        answer(
            &mut e,
            readiness_dependents::LOOK,
            runtime::Outcome::Succeeded(r#"{"through":41,"keys":[]}"#.into()),
        );
        assert_eq!(asked(&e, readiness_dependents::LOOK), 0);
        clock.advance(10_000);
        let c = StoreChanged {
            rev: 2,
            keys: vec!["lifecycle/sp-a".into()],
            reload: false,
            ..Default::default()
        };
        e.submit("c1", STORE_STREAM, c.kind()).unwrap();
        e.run_until_idle().unwrap();
        assert_eq!(asked(&e, readiness_dependents::LOOK), 1);
    }

    #[test_id(tw5s0nc)]
    #[test]
    fn a_lifecycle_change_and_the_sweep_falling_due_together_look_once() {
        use runtime::event::{StoreChanged, STORE_STREAM};
        use runtime::Executor;
        let (mut e, clock, changes) = readiness_rig();
        answer(
            &mut e,
            readiness_dependents::LOOK,
            runtime::Outcome::Succeeded(r#"{"through":1,"keys":[]}"#.into()),
        );
        clock.advance(56_000);
        changes.set(2);
        let c = StoreChanged {
            rev: 2,
            keys: vec!["lifecycle/sp-a".into()],
            reload: false,
            ..Default::default()
        };
        e.submit("c1", STORE_STREAM, c.kind()).unwrap();
        e.run_until_idle().unwrap();
        answer(
            &mut e,
            readiness_dependents::LOOK,
            runtime::Outcome::Succeeded(r#"{"through":2,"keys":["sp-a"]}"#.into()),
        );
        answer(
            &mut e,
            readiness_dependents::RUN,
            runtime::Outcome::Succeeded(String::new()),
        );
        clock.advance(1_000);
        changes.set(3);
        let c = StoreChanged {
            rev: 3,
            keys: vec!["lifecycle/sp-a".into()],
            reload: false,
            ..Default::default()
        };
        e.submit("c2", STORE_STREAM, c.kind()).unwrap();
        e.run_until_idle().unwrap();
        clock.advance(4_000);
        e.run_until_idle().unwrap();
        assert_eq!(
            asked(&e, readiness_dependents::LOOK),
            1,
            "the wake and the sweep are one run"
        );
        answer(
            &mut e,
            readiness_dependents::LOOK,
            runtime::Outcome::Succeeded(r#"{"through":3,"keys":[]}"#.into()),
        );
        for rev in [4, 5] {
            changes.set(rev);
            let c = StoreChanged {
                rev,
                keys: vec!["readiness/sp-a".into()],
                reload: false,
                ..Default::default()
            };
            e.submit(&format!("r{rev}"), STORE_STREAM, c.kind())
                .unwrap();
            e.run_until_idle().unwrap();
        }
        let t = &e.status().tasks[0];
        assert_eq!(t.sweep_found, 0);
        assert_eq!(
            (
                t.runs_by_wake.get("signal").copied(),
                t.runs_by_wake.get("sweep").copied()
            ),
            (Some(2), Some(1))
        );
    }
}
