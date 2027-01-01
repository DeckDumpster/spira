//! `batcher.local`'s requests: each runner's real work, in this program. The seam is
//! `batcher_cut::io`, the batcher's own IO library (git as a child, the store through `spira-lc`'s
//! socket, the queue's round verbs where the store has no door yet); every long leg is a unit on
//! `Ports::units`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use batcher_cut::io::{self, Env};
use batcher_cut::{pace, seeds};
use runtime::units::{ScopeSpec, UnitSpec, UNIT_RUN_SCOPE, UNIT_START};

use bl::{
    Assembled, BuildTie, Landed, Leg, Member, Opened, Promoted, RedRecord, Repo, Rerun,
    RerunAnswer, Round, Snapshot,
};
use deciders::batcher_local as bl;
use lifecycle::mending::ProbeAnswer;

/// Each gate-red row's mark, followed by where the gate recorded the failure when it did.
pub(super) fn with_failing(
    rows: Vec<(String, String, String)>,
    failing: impl Fn(&str, &str) -> Option<String>,
) -> Vec<(String, String, String)> {
    rows.into_iter()
        .map(|(id, tip, mark)| match failing(&id, &tip) {
            Some(at) => (id, tip, format!("{mark}; {at}")),
            None => (id, tip, mark),
        })
        .collect()
}

type Said<'a> = &'a dyn Fn(&str) -> Result<String, String>;

/// What the runners reach outside themselves through, so a test hands them fakes.
pub struct Ports<'a> {
    /// `$SPIRA_RUN`.
    pub run: &'a Path,
    /// The seam's environment, built for each request.
    pub env: &'a dyn Fn() -> Result<Env, String>,
    /// A registered repository by name.
    pub repo: &'a dyn Fn(&Env, &str) -> Result<io::Repo, String>,
    pub units: Option<&'a dyn runtime::units::Units>,
    /// Where a fetch says the refs it moved.
    pub refs: &'a spira_pub::refs::RefBus,
    /// `queue round land <batch> <repo>`, tried again while the repo's lock is busy.
    pub land: &'a dyn Fn(&Env, &io::Repo, &str) -> Result<io::LandRun, String>,
    /// The repo's rounds as the store holds them now, not as a watched projection last saw them.
    pub rounds: &'a dyn Fn(&str) -> Result<Vec<io::OpenRound>, String>,
    /// Files an operator ask through the alarms delivery; the input is an [`bl::Ask`].
    pub send_ask: Said<'a>,
    /// Whether the store a want is awaited in holds its tag: [`store_holds_image`].
    pub holds_image: &'a HoldsImage<'a>,
}

/// Answers within the time given; `Err` is a store that could not say.
pub type HoldsImage<'a> =
    dyn Fn(&io::Repo, &str, &bl::ImageWant, Duration) -> Result<bool, String> + Sync + 'a;

/// The seam's environment from the pinned config, as the `batcher` binary builds it.
pub fn env() -> Result<Env, String> {
    let home = spira_config::resolve::locate_home_for_process()?;
    let run = PathBuf::from(spira_config::process::cfg("SPIRA_RUN")?);
    batcher_cut::env_from_cfg(home, run, None)
}

pub fn leg(name: &str, input: &str) -> Result<Leg, String> {
    serde_json::from_str(input).map_err(|e| format!("{name}: bad input: {e}"))
}

/// The store's rounds of `repo`, read through a private projection: refreshing the shared
/// watched one would drop its held bead rows.
pub fn fresh_rounds(repo: &str) -> Result<Vec<io::OpenRound>, String> {
    fresh_rounds_at(repo, 0)
}

/// [`fresh_rounds`], each round aged against `now` (epoch seconds).
pub fn fresh_rounds_at(repo: &str, now: u64) -> Result<Vec<io::OpenRound>, String> {
    let views = spira_store::lc_call::LcClient::configured()
        .and_then(store_view::Projection::configured)?;
    let view = views
        .refresh_batches()
        .and_then(|()| views.round_view(repo))
        .map_err(|e| e.to_string())?;
    Ok(view
        .value
        .rounds
        .iter()
        .map(|r| io::open_round_of(r, now))
        .collect())
}

fn json<T: serde::Serialize>(v: &T) -> Result<String, String> {
    serde_json::to_string(v).map_err(|e| e.to_string())
}

fn core_members(members: &[(String, String)]) -> Vec<batcher::core::Member> {
    members
        .iter()
        .map(|(id, tip)| batcher::core::Member {
            id: id.clone(),
            tip: tip.clone(),
            title: String::new(),
            priority: None,
            express: false,
            base_fix: false,
            certified_at: 0,
            stack: BTreeMap::new(),
            blocked_by: vec![],
            provisional: false,
            entangled: vec![],
        })
        .collect()
}

pub use task_kernel::unit_env::{base_env, leg_env, with_defaults};

fn with_base_env(vars: Vec<(String, String)>) -> Result<Vec<(String, String)>, String> {
    Ok(base_env(vars, &spira_config::process::spec()?))
}

fn logged(task: &str, key: &str, started: Result<String, String>) -> Result<String, String> {
    match &started {
        Ok(_) => eprintln!("{task}: leg {key} started"),
        Err(why) => eprintln!("{task}: leg {key} did not start: {why}"),
    }
    started
}

pub fn start_unit(
    units: Option<&dyn runtime::units::Units>,
    task: &str,
    key: &str,
    argv: Vec<String>,
    vars: Vec<(String, String)>,
    cwd: Option<PathBuf>,
) -> Result<String, String> {
    logged(
        task,
        key,
        start_unit_quiet(units, task, key, argv, vars, cwd),
    )
}

fn start_unit_quiet(
    units: Option<&dyn runtime::units::Units>,
    task: &str,
    key: &str,
    argv: Vec<String>,
    vars: Vec<(String, String)>,
    cwd: Option<PathBuf>,
) -> Result<String, String> {
    let units = units.ok_or("no unit manager configured")?;
    let mut vars = with_base_env(vars)?;
    vars.extend(forge::spend::env_for(task));
    let unit = UnitSpec {
        task: task.into(),
        key: key.into(),
        argv,
        env: vars,
        cwd,
    };
    let quota = std::env::var("ROUND_CPU_QUOTA")
        .ok()
        .and_then(|q| q.trim().trim_end_matches('%').parse::<u32>().ok());
    let cpu_weight = spira_config::process::build_cpu_weight()?;
    if quota.is_some() {
        let scope = round_scope_spec(unit.clone(), quota, cpu_weight);
        if let Ok(h) = runtime::units::effect(units, UNIT_RUN_SCOPE, &json(&scope)?) {
            return Ok(h);
        }
    }
    let start = runtime::units::StartSpec {
        unit,
        props: runtime::units::UnitProps {
            cpu_weight: Some(cpu_weight),
            ..Default::default()
        },
    };
    runtime::units::effect(units, UNIT_START, &json(&start)?)
}

pub(super) fn round_scope_spec(unit: UnitSpec, quota: Option<u32>, cpu_weight: u64) -> ScopeSpec {
    ScopeSpec {
        unit,
        cpu_quota_pct: quota,
        cpu_weight: Some(cpu_weight),
        memory_max_bytes: None,
    }
}

/// A leg whose stdout comes back on its `unit.ran` (`UNIT_RUN_SCOPE`): the attribution and
/// certify legs, judged by their own lines. Under the round's CPU quota when one is set.
pub fn start_scope(
    units: Option<&dyn runtime::units::Units>,
    task: &str,
    key: &str,
    argv: Vec<String>,
    vars: Vec<(String, String)>,
    cwd: Option<PathBuf>,
) -> Result<String, String> {
    logged(
        task,
        key,
        start_scope_quiet(units, task, key, argv, vars, cwd),
    )
}

fn start_scope_quiet(
    units: Option<&dyn runtime::units::Units>,
    task: &str,
    key: &str,
    argv: Vec<String>,
    vars: Vec<(String, String)>,
    cwd: Option<PathBuf>,
) -> Result<String, String> {
    let units = units.ok_or("no unit manager configured")?;
    let mut vars = with_base_env(vars)?;
    vars.extend(forge::spend::env_for(task));
    let quota = std::env::var("ROUND_CPU_QUOTA")
        .ok()
        .and_then(|q| q.trim().trim_end_matches('%').parse::<u32>().ok());
    let scope = round_scope_spec(
        UnitSpec {
            task: task.into(),
            key: key.into(),
            argv,
            env: vars,
            cwd,
        },
        quota,
        spira_config::process::build_cpu_weight()?,
    );
    runtime::units::effect(units, UNIT_RUN_SCOPE, &json(&scope)?)
}

fn attribute_argv(batcher: String, round_vm: &Path, run: &Path, leg: &Leg) -> Vec<String> {
    let mut argv = vec![
        batcher,
        "attribute".into(),
        leg.repo.clone(),
        "--members".into(),
        batcher_cut::attribute::members_arg(&leg.members),
        "--wt".into(),
        leg.wt.clone(),
        "--base".into(),
        leg.base.clone(),
        "--round-vm".into(),
        round_vm.display().to_string(),
    ];
    if !leg.batch.is_empty() {
        argv.extend(["--batch".into(), leg.batch.clone()]);
    }
    if !leg.reds.is_empty() {
        argv.extend(["--suites".into(), leg.reds.join(",")]);
    }
    if leg.after_certify && !leg.batch.is_empty() {
        argv.extend([
            "--after-pass".into(),
            batcher_cut::io::round_results_dir(run, &leg.batch)
                .display()
                .to_string(),
        ]);
    } else if !leg.after_pass.is_empty() {
        let pass = Path::new(&leg.after_pass);
        let pass = if pass.is_relative() {
            run.parent().unwrap_or(run).join(pass)
        } else {
            pass.to_path_buf()
        };
        argv.extend(["--after-pass".into(), pass.display().to_string()]);
    }
    argv
}

/// `batcher attribute` on the red round: `drive::attribute_round` as one captured leg.
pub fn attribute_for(
    task: &str,
    units: Option<&dyn runtime::units::Units>,
    env: &Env,
    leg: &Leg,
) -> Result<String, String> {
    let argv = attribute_argv(
        spira_config::release_env::tool("batcher")?,
        &env.round_vm,
        &env.run,
        leg,
    );
    start_scope(units, task, &leg.unit, argv, home_vars(env), None)
}

fn home_vars(env: &Env) -> Vec<(String, String)> {
    vec![
        ("SPIRA_HOME".into(), env.home.display().to_string()),
        ("SPIRA_RUN".into(), env.run.display().to_string()),
    ]
}

/// The probe: every admitted `queue.local` repo's pool, open round, base and hold.
pub fn observe(p: &Ports, input: &str) -> Result<String, String> {
    let asked: bl::ObserveIn =
        serde_json::from_str(input).map_err(|e| format!("observe: bad input: {e}"))?;
    let carried = asked.carry;
    let env = (p.env)()?;
    io::lc_forget(&env);
    if let Some(rows) = asked
        .pool
        .and_then(|p| serde_json::from_str::<Vec<serde_json::Value>>(&p).ok())
    {
        *env.lc_handed.lock().unwrap_or_else(|e| e.into_inner()) = Some(rows);
    }
    let handed = std::sync::Arc::new(batcher_cut::handed::Handed::new(
        asked.batches.as_deref(),
        asked.rows.as_deref(),
        &asked.rows_for,
        &asked.shown,
    ));
    *env.handed.lock().unwrap_or_else(|e| e.into_inner()) = Some(handed.clone());
    let reg = io::registry(&env);
    let mut snap = Snapshot {
        now_ms: asked.now_ms,
        ..Snapshot::default()
    };
    let units = p.units;
    let mut wanted = Vec::new();
    for name in reg
        .names()
        .into_iter()
        .filter(|n| reg.land(n) == "queue.local" && (asked.enabled || n != reg.home_repo()))
    {
        let repo = (p.repo)(&env, &name)?;
        let mut seen = match observe_repo(&env, &repo, units) {
            Ok(seen) => seen,
            Err(_) if !handed.unhanded().is_empty() => continue,
            Err(why) => return Err(why),
        };
        seen.live_legs = live_legs(units);
        seen.marked_tips = carried
            .repos
            .get(&name)
            .filter(|rc| !rc.owing.is_empty())
            .and_then(|rc| {
                let tips = io::repo_branch_tips(&repo).ok()?;
                Some(marked_tips(&rc.owing, &tips))
            })
            .unwrap_or_default();
        if let Some(rc) = carried.repos.get(&name) {
            push_oldest_owed(&name, &rc.owing);
        }
        seen.scoped_batches = units.and_then(|u| scoped_batches_in(u, &name, &carried));
        if let Some(rc) = carried.repos.get(&name) {
            let want = |(tag, w): (&String, &bl::ImageWant)| (repo.clone(), tag.clone(), w.clone());
            wanted.extend(rc.images.iter().map(want));
        }
        seen.image_trees = image_trees(&env.run, &name);
        seen.recuts = overrides(&env.run, &name, carried.repos.get(&name));
        (seen.settled, seen.landed) = carried
            .repos
            .get(&name)
            .map(|rc| settled_batches(&env, rc, &seen))
            .unwrap_or_default();
        snap.repos.insert(name.clone(), seen);
    }
    read_images(p.holds_image, &wanted, &mut snap.repos);
    snap.registry_landed = registry_landed(&env);
    snap.rows_asked = handed.asked();
    snap.rows_covered = handed.covered();
    *env.handed.lock().unwrap_or_else(|e| e.into_inner()) = None;
    json(&snap)
}

/// When the oldest solo trial still owed was first marked. A repo that owes none pushes nothing,
/// so its series ends.
fn push_oldest_owed(repo: &str, owing: &[bl::Owing]) {
    let Some(since) = owing.iter().map(|o| o.since_ms).filter(|at| *at > 0).min() else {
        return;
    };
    let endpoint = spira_config::process::cfg("SPIRA_METRICS_ENDPOINT").ok();
    spira_otel::metrics::sink_for(endpoint.as_deref(), "batcher").push(
        &[spira_otel::metrics::Point::Gauge {
            name: "spira_batcher_solo_owed_oldest_at",
            value: since as f64 / 1e3,
        }],
        &[("repo", repo)],
    );
}

/// The overrides the repo's carry can still use; the rest are removed. A repo with no carry
/// is left alone: nothing then says an override is of no use.
fn overrides(run: &Path, repo: &str, rc: Option<&bl::RepoCarry>) -> Vec<pace::Recut> {
    let files = pace::Files::new(run, repo);
    if let Some(rc) = rc {
        files.prune_recuts(|r| {
            if r.members.is_empty() {
                rc.unjudged.iter().any(|u| u.usable(r))
            } else {
                !rc.recut_done.contains(&bl::recut_key(r))
            }
        });
    }
    files.recuts()
}

/// Every want is asked at once, so the reading waits `IMAGE_CHECK_MS` at most however many
/// stores are silent.
fn read_images(
    holds: &HoldsImage<'_>,
    wanted: &[(io::Repo, String, bl::ImageWant)],
    repos: &mut BTreeMap<String, Repo>,
) {
    let within = Duration::from_millis(bl::IMAGE_CHECK_MS);
    let tally = spira_config::bounded::tally();
    std::thread::scope(|s| {
        let asked: Vec<_> = wanted
            .iter()
            .map(|(repo, tag, want)| {
                let tally = tally.clone();
                let ask = move || {
                    spira_config::bounded::in_tally(tally, || holds(repo, tag, want, within))
                };
                (&repo.name, tag, s.spawn(ask))
            })
            .collect();
        for (name, tag, answer) in asked {
            let Some(seen) = repos.get_mut(name) else {
                continue;
            };
            match answer
                .join()
                .unwrap_or_else(|e| std::panic::resume_unwind(e))
            {
                Ok(true) => seen.images_present.push(tag.clone()),
                Ok(false) => {}
                Err(why) => {
                    eprintln!(
                        "{} {name}: whether image {tag} is present is unknown: {why}",
                        bl::NAME
                    );
                    seen.images_unknown.push(tag.clone());
                }
            }
        }
    });
}

/// Where `want` is awaited: the round executor it names, else the host's store by the check
/// round-vm makes before it places a round there.
pub fn store_holds_image(
    repo: &io::Repo,
    tag: &str,
    want: &bl::ImageWant,
    within: Duration,
) -> Result<bool, String> {
    if want.executor.is_some() {
        let round_vm = spira_config::release_env::tool("round-vm")?;
        return executor_holds_image(&round_vm, &repo.name, &repo.path, &want.tip, within);
    }
    let client = round_vm::host::Client::of(&round_vm::host::declared_backend()?).within(within);
    round_vm::host::image_present_on(&client, tag)
}

/// Whether the round executor `repo` names holds the image `rev` needs, by `round_vm image-check`.
pub fn executor_holds_image(
    round_vm: &str,
    repo: &str,
    tree: &std::path::Path,
    rev: &str,
    within: Duration,
) -> Result<bool, String> {
    let out = spira_config::bounded::bounded(round_vm)
        .deadline(within)
        .args(["image-check", "--repo", repo, "--tree"])
        .arg(tree)
        .args(["--rev", rev])
        .output()
        .map_err(|e| format!("{round_vm} image-check: {e}"))?;
    image_check_answer(out.status.code(), &out.stdout)
}

pub fn image_check_answer(code: Option<i32>, stdout: &[u8]) -> Result<bool, String> {
    let said = String::from_utf8_lossy(stdout);
    match (code, said.trim()) {
        (Some(0), "present") => Ok(true),
        (Some(0), line) if line.starts_with("absent ") => Ok(false),
        (code, line) => Err(format!(
            "image-check gave no answer (exit {code:?}, {line:?})"
        )),
    }
}

/// An unreadable unit is an error, never "not running": its checkout may be in use.
fn unit_running(
    units: Option<&dyn runtime::units::Units>,
    task: &str,
    key: &str,
) -> Result<bool, String> {
    use runtime::units::{UnitFacts, UnitHandle, UnitState};
    let units = units.ok_or("no unit manager configured")?;
    let handle = UnitHandle::of(task, key).map_err(|e| e.0)?;
    let input = json(&handle)?;
    let facts = runtime::units::asked_again(|| {
        runtime::units::effect(units, runtime::units::UNIT_FACTS, &input)
    })?;
    let facts: UnitFacts =
        serde_json::from_str(&facts).map_err(|e| format!("unit facts of {key}: {e}"))?;
    Ok(matches!(
        facts.state,
        UnitState::Active | UnitState::Activating
    ))
}

pub fn image_tree(run: &Path, repo: &str, tag: &str) -> PathBuf {
    run.join("worktree").join(format!(".image-{repo}-{tag}"))
}

/// The tags of `repo`'s build checkouts under `run`.
pub fn image_trees(run: &Path, repo: &str) -> Vec<String> {
    let dir = run.join("worktree");
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(why) => {
            eprintln!(
                "{}: cannot list the image checkouts in {}: {why}",
                bl::NAME,
                dir.display()
            );
            return vec![];
        }
    };
    let prefix = format!(".image-{repo}-");
    let is_tag =
        |tag: &str| tag.len() == 12 && tag.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    let mut tags: Vec<String> = entries
        .filter_map(|e| {
            let name = e.ok()?.file_name().to_str()?.to_string();
            let rest = name.strip_prefix(&prefix)?;
            let tag = rest.strip_suffix(".log").unwrap_or(rest);
            is_tag(tag).then(|| tag.to_string())
        })
        .collect();
    tags.sort();
    tags.dedup();
    tags
}

/// The command that builds the checkout `tree`'s image, and whether it is the tree's own
/// `testenv`: a tree that names images differently gets the right tag from no other.
fn image_build_argv(testenv: String, tree: &Path, log: &Path) -> (Vec<String>, bool) {
    let in_tree = |p: &str| std::fs::read_to_string(tree.join(p)).ok();
    let own = tree.join(spira_config::recipe::CONTAINERFILE).is_file()
        && round_vm::recipe::changed_tag_function(&round_vm::recipe::TAG_FUNCTION, &in_tree)
            .is_some();
    let mut argv = if own {
        let manifest = tree.join("Cargo.toml").display().to_string();
        "cargo run -q --locked --release -p testenv --manifest-path"
            .split(' ')
            .map(String::from)
            .chain([manifest, "--".into()])
            .collect()
    } else {
        vec![testenv]
    };
    argv.extend([
        "container".into(),
        "image".into(),
        "--tree".into(),
        tree.display().to_string(),
        "--keep-log".into(),
        log.display().to_string(),
    ]);
    (argv, own)
}

/// Cuts the build's checkout and starts the build as its own unit, a scope so that what it
/// wrote comes back on its `unit.ran`. A build of the tag already running is left alone.
pub fn start_image_build(
    units: Option<&dyn runtime::units::Units>,
    repo: &batcher_cut::io::Repo,
    run: &Path,
    testenv: String,
    vars: Vec<(String, String)>,
    leg: &Leg,
) -> Result<String, String> {
    if unit_running(units, bl::NAME, &leg.unit)? {
        return Ok("{}".into());
    }
    let tree = image_tree(run, &leg.repo, &leg.image);
    let manager = units.ok_or("no unit manager configured")?;
    let live = || runtime::units::live_repo_round_units(manager, &repo.name);
    io::worktree_remove_with(repo, &tree, &live)?;
    io::worktree_reset_with(repo, &tree, &leg.head, &live)?;
    let log = run
        .join("worktree")
        .join(bl::image_log_name(&leg.repo, &leg.image));
    let mut vars = vars;
    let (argv, own) = image_build_argv(testenv, &tree, &log);
    if own {
        vars.extend(spira_config::build::cargo_home_env_from_process());
    }
    start_scope(units, bl::NAME, &leg.unit, argv, vars, own.then_some(tree))
}

pub fn image_build(p: &Ports, input: &str) -> Result<String, String> {
    let (env, leg) = ((p.env)()?, leg(bl::IMAGE_BUILD, input)?);
    start_image_build(
        p.units,
        &repo_of(p, &env, &leg)?,
        &env.run,
        spira_config::release_env::tool("testenv")?,
        home_vars(&env),
        &leg,
    )
}

pub fn remove_image_tree(
    units: Option<&dyn runtime::units::Units>,
    repo: &batcher_cut::io::Repo,
    run: &Path,
    leg: &Leg,
) -> Result<String, String> {
    if !unit_running(units, bl::NAME, &leg.unit)? {
        let units = units.ok_or("no unit manager configured")?;
        io::worktree_remove_with(repo, &image_tree(run, &leg.repo, &leg.image), &|| {
            runtime::units::live_repo_round_units(units, &repo.name)
        })?;
        if !leg.log.is_empty() {
            remove_log(&run.join("worktree").join(&leg.log))?;
        }
    }
    Ok("{}".into())
}

fn remove_log(log: &Path) -> Result<(), String> {
    match std::fs::remove_file(log) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(format!("{}: {e}", log.display()))
        }
        _ => Ok(()),
    }
}

/// What `image_rework` does to the world: the lifecycle, the bead's notes and the kept log.
pub trait ReworkIo {
    fn gate_red(&mut self, id: &str, tip: &str, step: &str, message: &str) -> Result<(), String>;
    fn send_back(&mut self, id: &str, tip: &str, text: &str) -> Result<(), String>;
    fn note(&mut self, id: &str, text: &str) -> Result<(), String>;
    fn read_log(&self) -> Option<String>;
    fn remove_log(&mut self) -> Result<(), String>;
}

struct LiveRework<'a> {
    env: &'a Env,
    log: PathBuf,
}

impl ReworkIo for LiveRework<'_> {
    fn gate_red(&mut self, id: &str, tip: &str, step: &str, message: &str) -> Result<(), String> {
        io::lc_gate_red_at(
            self.env,
            id,
            tip,
            lifecycle::reason::GateRedReason::ImageBuild.as_str(),
            step,
            message,
        )
    }
    fn send_back(&mut self, id: &str, tip: &str, text: &str) -> Result<(), String> {
        io::lc_send_back(self.env, id, tip, text, "batcher")
    }
    fn note(&mut self, id: &str, text: &str) -> Result<(), String> {
        io::bead_note(self.env, id, text)
    }
    fn read_log(&self) -> Option<String> {
        std::fs::read(&self.log)
            .ok()
            .map(|b| String::from_utf8_lossy(&b).into_owned())
    }
    fn remove_log(&mut self) -> Result<(), String> {
        remove_log(&self.log)
    }
}

pub fn image_rework(p: &Ports, input: &str) -> Result<String, String> {
    let (env, leg) = ((p.env)()?, leg(bl::IMAGE_REWORK, input)?);
    let log = env.run.join("worktree").join(&leg.log);
    rework_members(&mut LiveRework { env: &env, log }, &leg)
}

/// Sends each member of a failed image build back to REWORK at its tip, with the failing step
/// for its builder; a member that moved is skipped.
pub fn rework_members(io: &mut dyn ReworkIo, leg: &Leg) -> Result<String, String> {
    let log = io.read_log();
    let step = log.as_deref().map(testenv::container::failing_step);
    let header = step
        .and_then(|s| s.lines().next())
        .filter(|l| testenv::container::is_step_header(l))
        .unwrap_or("")
        .to_string();
    let hand = format!(
        "Build the image by hand from a checkout of {} with `{}`",
        leg.head,
        spira_config::recipe::HAND_BUILD
    );
    let evidence = match (leg.cause.as_str(), step) {
        ("exit", Some(step)) => step.to_string(),
        ("exit", None) => format!(
            "{}\n(the kept build log was absent; this is the build unit's captured output)",
            leg.why
        ),
        ("wall", _) => format!(
            "{}\n{}",
            leg.why,
            if header.is_empty() {
                "no STEP in the build log".to_string()
            } else {
                format!("furthest step: {header}")
            }
        ),
        _ => format!(
            "The build harness failed and the tree is not known red: {}",
            leg.why
        ),
    };
    let note = format!(
        "The testenv image {} did not build.\n{evidence}\n{hand}",
        leg.image
    );
    let summary = if header.is_empty() {
        leg.why.lines().next().unwrap_or("").to_string()
    } else {
        header
    };
    for (id, tip) in &leg.members {
        if let Err(why) = io.gate_red(id, tip, "image-build", &summary) {
            if !why.contains("moved since screening") {
                return Err(format!("{id}: {why}"));
            }
            eprintln!("{}: image rework of {id} skipped: {why}", bl::NAME);
            continue;
        }
        let sent = io
            .send_back(id, tip, &note)
            .and_then(|()| io.note(id, &note));
        if let Err(why) = sent {
            eprintln!(
                "{}: {id} sent back for image {} but its evidence was not written: {why}",
                bl::NAME,
                leg.image
            );
        }
    }
    io.remove_log()?;
    Ok("{}".into())
}

pub fn image_clean(p: &Ports, input: &str) -> Result<String, String> {
    let (env, leg) = ((p.env)()?, leg(bl::IMAGE_CLEAN, input)?);
    remove_image_tree(p.units, &repo_of(p, &env, &leg)?, &env.run, &leg)
}

/// The batches of `rc`'s leg-driven rounds that the queue no longer holds open and the
/// lifecycle reports LANDED or ABANDONED; a batch the store cannot say is not settled.
fn settled_batches(env: &Env, rc: &bl::RepoCarry, seen: &Repo) -> (Vec<String>, Vec<String>) {
    let settled: Vec<(String, bool)> = rc
        .rounds()
        .into_iter()
        .filter(|r| bl::lifecycle_driven(r.state))
        .filter_map(|r| r.batch)
        .filter(|b| !seen.open_rounds().any(|o| &o.id == b))
        .filter_map(
            |b| match io::handed(env).and_then(|h| h.round_state(&b)).as_deref() {
                Some("LANDED") => Some((b, true)),
                Some("ABANDONED") => Some((b, false)),
                _ => None,
            },
        )
        .collect();
    let landed = settled
        .iter()
        .filter(|(_, l)| *l)
        .map(|(b, _)| b.clone())
        .collect();
    (settled.into_iter().map(|(b, _)| b).collect(), landed)
}

/// The beads the registry's rows name that the lifecycle reports LANDED; empty, said on stderr, when either read fails.
fn registry_landed(env: &Env) -> Vec<String> {
    if env.test_registry_bin.is_none() {
        return vec![];
    }
    let ids = match batcher_cut::io::registry_row_beads(env) {
        Ok(ids) => ids,
        Err(why) => {
            eprintln!("{}: cannot read the registry's rows: {why}", bl::NAME);
            return vec![];
        }
    };
    match batcher_cut::io::lc_rows_of(env, &ids) {
        Ok(rows) => rows
            .iter()
            .filter(|r| r.get("state").and_then(|s| s.as_str()) == Some("LANDED"))
            .filter_map(|r| r.get("id").and_then(|i| i.as_str()))
            .map(String::from)
            .collect(),
        Err(why) => {
            eprintln!(
                "{}: cannot read the lifecycle state of the registry's beads: {why}",
                bl::NAME
            );
            vec![]
        }
    }
}

/// The keys of this task's leg units the manager lists as running; `None` when it cannot say.
fn live_legs(units: Option<&dyn runtime::units::Units>) -> Option<Vec<String>> {
    let units = units?;
    let listed = runtime::units::effect(
        units,
        runtime::units::UNIT_LIST,
        &json(&runtime::units::task_glob(bl::NAME)).ok()?,
    )
    .ok()?;
    let all: Vec<runtime::units::UnitDetail> = serde_json::from_str(&listed).ok()?;
    Some(bl::running_legs(&all))
}

/// Of the carried batches, those with a pass running; `None` when the manager cannot say.
/// A scope whose pass has exited is stopped here, said on stderr, so a daemon left in it
/// cannot hold the round's certify.
pub fn scoped_batches_in(
    units: &dyn runtime::units::Units,
    repo: &str,
    carried: &bl::Carry,
) -> Option<Vec<String>> {
    let mut live = vec![];
    for batch in carried
        .repos
        .get(repo)?
        .rounds()
        .into_iter()
        .filter_map(|r| r.batch)
    {
        match runtime::units::stop_ended_pass_scopes(units, repo, &batch) {
            Ok(lines) => lines
                .iter()
                .for_each(|l| eprintln!("batcher.local: {repo} {batch}: {l}")),
            Err(why) => {
                eprintln!("batcher.local: {repo} {batch}: cannot stop an ended pass scope: {why}")
            }
        }
        if runtime::units::round_scope_live(units, repo, &batch).ok()? {
            live.push(batch);
        }
    }
    Some(live)
}

/// Whether the manager runs round-recert's driver unit for `batch`, bare or under a lease token,
/// and when the latest of them started (seconds); `Err` when the manager cannot say.
pub fn recert_driver(
    units: Option<&dyn runtime::units::Units>,
    batch: &str,
) -> Result<(bool, Option<u64>), String> {
    let Some(units) = units else {
        return Ok((false, None));
    };
    let bare = release::round_recert::unit_for(batch);
    let (mut live, mut started) = (false, None);
    for glob in [format!("{bare}.service"), format!("{bare}-*.service")] {
        let listed = units.list(&glob).map_err(|e| e.0)?;
        live |= bl::recert_live(&listed);
        started = started.max(listed.iter().filter_map(|d| d.exec_main_start_ms).max());
    }
    Ok((live, started.map(|ms| ms / 1000)))
}

/// Whether the manager runs round-recert's driver unit for `batch`.
/// A manager that errs reads as driven: no land is started on a guess; with none, undriven.
pub fn recert_driven(units: Option<&dyn runtime::units::Units>, batch: &str) -> bool {
    recert_driver(units, batch).map_or(true, |(live, _)| live)
}

/// Whether a certify or a recert is driving the round, given whether its certify lock is held.
pub fn round_driven(
    certify_held: bool,
    units: Option<&dyn runtime::units::Units>,
    batch: &str,
) -> bool {
    certify_held || recert_driven(units, batch)
}

/// One open round's drive: when it opened, whether a driver runs it and when the latest driver
/// started (seconds).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RoundDrive {
    pub opened: u64,
    pub driven: bool,
    pub driver_started: Option<u64>,
}

/// Since when the repo's open rounds have gone undriven: the earliest, over its undriven rounds, of
/// the later of its open time and its latest driver's start; `now` when none is open, all are
/// driven or a pause stands.
pub fn undriven_since(now: u64, paused: bool, rounds: &[RoundDrive]) -> u64 {
    if paused {
        return now;
    }
    rounds
        .iter()
        .filter(|r| !r.driven)
        .map(|r| r.opened.max(r.driver_started.unwrap_or(0)))
        .min()
        .unwrap_or(now)
}

/// The queue's open round as the task sees it, with what only the host can say about it.
pub fn round_of(
    r: io::OpenRound,
    driven: bool,
    unfit: Option<String>,
    gate_red: Vec<(String, String, String)>,
    red_record: Option<RedRecord>,
    evidence_stale: Option<String>,
) -> Round {
    Round {
        id: r.id,
        members: r.members,
        tips: r.tips,
        head: r.head,
        base: r.base,
        worktree: r.worktree,
        driven,
        red: r.red,
        red_suites: r.red_suites,
        ejected: r.ejected,
        ejected_by: r.ejected_by,
        age_secs: r.age_secs,
        unfit,
        phase: r.phase,
        gate_red,
        red_record,
        evidence_stale,
    }
}

/// What a red round's kept results and its members' diffs tie to a member. None until the round
/// is red, and when its results cannot be read.
pub fn red_record_of(
    env: &Env,
    repo: &batcher_cut::io::Repo,
    r: &io::OpenRound,
) -> Option<RedRecord> {
    if !r.red || r.phase != "attributing" || r.red_suites.is_empty() {
        return None;
    }
    let evidence = io::red_named(&env.run, &r.id, &r.red_suites);
    let mut build = Vec::new();
    if r.red_suites
        .iter()
        .any(|s| s == batcher::drive::WORKSPACE_BUILD)
        && r.members.len() > 1
    {
        let diffs: Option<Vec<(String, String)>> = r
            .members
            .iter()
            .zip(&r.tips)
            .map(|(id, tip)| Some((id.clone(), io::member_diff(&repo.path, &r.base, tip)?)))
            .collect();
        if let (Some(out), Some(diffs)) = (io::workspace_build_output(&env.run, &r.id), diffs) {
            for e in batcher::buildattr::compile_errors(&out) {
                build.push(BuildTie {
                    error: format!("{}: {} at {}:{}", e.head, e.message, e.file, e.line),
                    note: e
                        .defined
                        .as_ref()
                        .map_or(String::new(), |d| format!("{}:{}", d.file, d.line)),
                    tied: batcher::buildattr::definition_ties(&e, &diffs),
                });
            }
        }
    }
    let reruns = io::probe_reruns(&env.run, &r.id)
        .into_iter()
        .map(|(asked, answer)| Rerun {
            suite: asked.suite,
            without: asked.without,
            answer: match answer {
                ProbeAnswer::Green { .. } => RerunAnswer::Green,
                ProbeAnswer::Red { failed, .. } => RerunAnswer::Red { failed },
                ProbeAnswer::NoVerdict { .. } => RerunAnswer::NoVerdict,
            },
        })
        .collect();
    Some(RedRecord {
        evidence,
        suites: r.red_suites.clone(),
        build,
        reruns,
    })
}

/// Each owing member's branch tip as `tips` has it, `None` for a branch that is gone.
fn marked_tips(
    owing: &[bl::Owing],
    tips: &BTreeMap<String, String>,
) -> BTreeMap<String, Option<String>> {
    owing
        .iter()
        .map(|o| (o.id.clone(), tips.get(&o.id).cloned()))
        .collect()
}

fn observe_repo(
    env: &Env,
    repo: &batcher_cut::io::Repo,
    units: Option<&dyn runtime::units::Units>,
) -> Result<Repo, String> {
    let sifted = io::sifted_tips(env)?;
    let (certified, left_out) = io::certified_pool_left_out(env, repo)?;
    let pool: Vec<Member> = certified
        .into_iter()
        .map(|m| {
            let sifted = sifted.get(&m.id).cloned();
            Member::read(m, sifted)
        })
        .collect();
    let blockers = pool.iter().flat_map(|m| m.deps.clone()).collect();
    let branch_tips = pool.iter().map(|m| (m.id.clone(), m.tip.clone())).collect();
    let mut open = io::open_rounds(env, repo)?.into_iter().map(|r| {
        let driven = round_driven(io::certify_driven(env, &repo.name, &r.id), units, &r.id);
        let unfit = io::round_certifiable(env, repo, &r.id).err();
        let queue = landing_pass::gateq::GateQueue::new(&env.run);
        let gate_red = with_failing(io::gate_red_rows(env, &r.members), |id, tip| {
            queue.failing_at(&repo.name, &format!("spira/{id}"), tip)
        });
        let red_record = red_record_of(env, repo, &r);
        let evidence_stale = io::round_evidence_stale(env, repo, &r);
        round_of(r, driven, unfit, gate_red, red_record, evidence_stale)
    });
    let open_round = open.next();
    let open_above: Vec<Round> = open.collect();
    let Holds {
        stopped,
        stop_why,
        paused,
        paused_since,
        unread: holds_unread,
        persons_stop,
    } = holds(&env.run, &repo.name);
    let pause_evidence = paused
        .as_deref()
        .filter(|p| !p.starts_with("hold:"))
        .and_then(|_| io::red_test_line(&env.run));
    let cut_hold = cut_hold_in_force(&env.queue_dir, &repo.name);
    let cut_hold_until = cut_hold_until(&env.queue_dir, &repo.name);
    let unfit = open_round.as_ref().and_then(|r| r.unfit.clone());
    let base_sha = if open_round.is_some() {
        io::resolve_base_sha(repo).unwrap_or_default()
    } else {
        io::resolve_base_sha(repo)?
    };
    Ok(Repo {
        pool,
        blockers,
        branch_tips,
        open_round,
        open_above,
        base_sha,
        stopped,
        stop_why,
        cut_hold,
        cut_hold_until,
        paused,
        paused_since,
        pause_evidence,
        holds_unread,
        persons_stop,
        unfit,
        left_out,
        conditions_over: io::conditions_over(env, repo),
        ..Repo::default()
    })
}

pub fn refuse_if_cut_held(queue_dir: &std::path::Path, repo: &str) -> Result<(), String> {
    match cut_hold_in_force(queue_dir, repo) {
        Some(h) => Err(format!(
            "{repo}: cut held by {h} — no cut until it lifts or its holder ends"
        )),
        None => Ok(()),
    }
}

pub fn cut_hold_until(queue_dir: &std::path::Path, repo: &str) -> Option<u64> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    spira_config::cut_hold::held(queue_dir, repo, now).map(|h| h.until)
}

pub fn cut_hold_in_force(queue_dir: &std::path::Path, repo: &str) -> Option<String> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    spira_config::cut_hold::held(queue_dir, repo, now)
        .map(|h| format!("{} ({}) until {}", h.owner, h.reason, h.until))
}

pub struct Holds {
    pub stopped: bool,
    pub stop_why: Option<String>,
    pub paused: Option<String>,
    pub paused_since: Option<u64>,
    pub unread: bool,
    pub persons_stop: bool,
}

/// The repo's holds: the scoped stop of its `rounds` lane (and its reason), and the pace's
/// pause file's text — each told apart, so the hold the pass names is the one that stands.
pub fn holds(run: &Path, repo: &str) -> Holds {
    let files = batcher_cut::pace::Files::new(run, repo);
    let record = spira_config::scoped_stop::stop_for(run, repo, "rounds");
    let persons_stop = record
        .as_ref()
        .is_some_and(|s| s.owner != batcher_cut::pace::PACE_OWNER);
    let stop = record.map(|s| format!("{}: {} (until: {})", s.owner, s.reason, s.until));
    let read = std::fs::read_to_string(files.pause_file());
    let pause_unread = read
        .as_ref()
        .is_err_and(|e| e.kind() != std::io::ErrorKind::NotFound);
    let paused = files
        .pause_file()
        .exists()
        .then(|| read.unwrap_or_default());
    // `repo_stops_strict` reads a directory it cannot list as empty.
    let unlisted = std::fs::read_dir(spira_config::scoped_stop::dir(run))
        .is_err_and(|e| e.kind() != std::io::ErrorKind::NotFound);
    let unread =
        pause_unread || unlisted || spira_config::scoped_stop::repo_stops_strict(run).is_err();
    Holds {
        stopped: stop.is_some(),
        stop_why: stop,
        paused,
        paused_since: files.pause_since(),
        unread,
        persons_stop,
    }
}

pub fn repo_of(p: &Ports, env: &Env, leg: &Leg) -> Result<batcher_cut::io::Repo, String> {
    (p.repo)(env, &leg.repo)
}

pub fn fetch(p: &Ports, input: &str) -> Result<String, String> {
    let (env, leg) = ((p.env)()?, leg(bl::FETCH, input)?);
    let repo = repo_of(p, &env, &leg)?;
    p.refs
        .fetching(&repo.name, &repo.path, &repo.base, || io::fetch_base(&repo))?;
    Ok("{}".into())
}

/// The cut's git half (`cut_new_round_inner` up to the open): the round tree reset to the
/// base, each member merged in topological order, the core's `combine` over the merges.
pub fn assemble(p: &Ports, input: &str) -> Result<String, String> {
    let (env, leg) = ((p.env)()?, leg(bl::ASSEMBLE, input)?);
    json(&assemble_on(&env, &repo_of(p, &env, &leg)?, &leg)?)
}

/// The ids of `ahead` that touched one of `files`; every one of them when git ties none to it.
fn touching(
    repo: &batcher_cut::io::Repo,
    base: &str,
    files: &[String],
    ahead: &[(String, String)],
) -> Vec<String> {
    let ids = |m: &[(String, String)]| m.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>();
    let touched: Vec<(String, String)> = ahead
        .iter()
        .filter(|m| io::sibling_conflict(repo, base, files, std::slice::from_ref(*m)).is_some())
        .cloned()
        .collect();
    if touched.is_empty() {
        ids(ahead)
    } else {
        ids(&touched)
    }
}

/// [`assemble`] on a resolved repo.
pub fn assemble_on(
    env: &Env,
    repo: &batcher_cut::io::Repo,
    leg: &Leg,
) -> Result<Assembled, String> {
    let Some(_lock) = io::try_lock(env, &repo.name)? else {
        return Err(format!("{}: another operation holds the lock", repo.name));
    };
    refuse_if_cut_held(&env.queue_dir, &repo.name)?;
    let base = io::resolve_base_sha(repo)?;
    let sorted = batcher::core::topo_order(&core_members(&leg.members));
    let sequenced = batcher::core::stack_sequencing(&sorted);
    let (wt, at) = if leg.onto.is_empty() {
        (
            env.run
                .join("worktree")
                .join(format!(".batcher-{}", repo.name)),
            base.clone(),
        )
    } else {
        (
            env.run.join("worktree").join(format!(
                ".batcher-{}-{}",
                repo.name,
                &bl::digest(&leg.round_key)[..12]
            )),
            leg.onto.clone(),
        )
    };
    let cleared = io::worktree_reset(repo, &wt, &at)?;
    let named: Vec<&str> = sorted.iter().map(|m| m.id.as_str()).collect();
    let round = format!("{} of {}", leg.key, named.join(" "));
    let mut merges = BTreeMap::new();
    let mut conflicts = Vec::new();
    let mut base_conflicts = Vec::new();
    let mut details = BTreeMap::new();
    let mut ahead = leg.below.clone();
    for m in &sorted {
        let merged = io::merge_member(env, &wt, &m.id, &m.tip);
        match merged {
            batcher::core::MergeResult::Ok => ahead.push((m.id.clone(), m.tip.clone())),
            batcher::core::MergeResult::Conflict => {
                let with_base = io::base_conflict(repo, &base, &m.tip);
                if with_base.is_some() {
                    base_conflicts.push(m.id.clone());
                }
                conflicts.push((m.id.clone(), m.tip.clone()));
                let round_files = io::conflict_files(&wt, "HEAD", &m.tip).unwrap_or_default();
                let ahead = touching(repo, &base, &round_files, &ahead);
                details.insert(
                    m.id.clone(),
                    io::MergeConflict {
                        tip: m.tip.clone(),
                        base: base.clone(),
                        landing_ref: repo.base.clone(),
                        round: round.clone(),
                        base_files: with_base.unwrap_or_default(),
                        round_files,
                        ahead,
                    },
                );
            }
            _ => {}
        }
        merges.insert(m.id.clone(), merged);
    }
    let combined = batcher::core::combine(&batcher::core::CombineInput {
        pool: &sorted,
        merges: &merges,
        deleted_suites: &BTreeMap::new(),
        sequenced: &sequenced,
        siblings: &BTreeMap::new(),
    });
    let mut unchanged = Vec::new();
    for aside in &combined.set_aside {
        let Some(m) = sorted.iter().find(|m| m.id == aside.id) else {
            continue;
        };
        if aside.reason == batcher::core::SetAsideReason::Empty && io::head_on_base(repo, &m.tip) {
            unchanged.push(bl::Unchanged {
                id: m.id.clone(),
                tip: m.tip.clone(),
                landed: io::commit_naming(repo, &base, &m.id)?,
            });
        }
    }
    Ok(Assembled {
        merged: combined
            .merged
            .iter()
            .map(|m| (m.id.clone(), m.tip.clone()))
            .collect(),
        own_testenv: batcher_cut::declares_own_testenv(&wt),
        wt: wt.display().to_string(),
        base,
        conflicts,
        base_conflicts,
        details,
        cleared,
        unchanged,
    })
}

/// What the machine is told of an opened round; one an override allowed says so on record.
pub(super) fn opened_on(run: &Path, leg: &Leg, batch: String) -> Opened {
    if !leg.recut.is_empty() {
        pace::Files::new(run, &leg.repo).record_recut_use(
            "cut",
            &batch,
            &leg.recut,
            spira_config::vtime::now_epoch(),
        );
    }
    Opened {
        batch,
        ..Opened::default()
    }
}

pub fn round_open(p: &Ports, input: &str) -> Result<String, String> {
    let (env, leg) = ((p.env)()?, leg(bl::ROUND_OPEN, input)?);
    let repo = repo_of(p, &env, &leg)?;
    let Some(_lock) = io::try_lock(&env, &repo.name)? else {
        return Err(format!("{}: another operation holds the lock", repo.name));
    };
    io::reap_attribution_branches(bl::NAME, &repo);
    match io::round_open_or_refused(
        &env,
        &repo,
        std::path::Path::new(&leg.wt),
        &core_members(&leg.members),
    )? {
        io::OpenOutcome::Opened(batch) => json(&opened_on(&env.run, &leg, batch)),
        io::OpenOutcome::Refused(refused, line) => {
            for r in &refused {
                eprintln!(
                    "{} {}: queue round open refused {} ({}): {} — cutting without it",
                    bl::NAME,
                    repo.name,
                    r.id,
                    r.kind,
                    r.why
                );
            }
            eprintln!("{} {}: {line}", bl::NAME, repo.name);
            json(&opened_refusing(refused))
        }
    }
}

/// What the machine is told of a refused open.
pub fn opened_refusing(refused: Vec<io::Refused>) -> Opened {
    let images = refused
        .iter()
        .filter_map(|r| Some((r.id.clone(), r.image.clone()?)))
        .collect();
    let built = refused
        .iter()
        .filter_map(|r| {
            let image = bl::ImageOf {
                rev: r.rev.clone()?,
                of: r.of.clone(),
            };
            Some((r.image.clone()?, image))
        })
        .collect();
    let executors = refused
        .iter()
        .filter_map(|r| Some((r.id.clone(), r.executor.clone()?)))
        .collect();
    let again = refused
        .iter()
        .filter(|r| r.again)
        .map(|r| r.id.clone())
        .collect();
    Opened {
        again,
        refused: refused.into_iter().map(|r| (r.id, r.kind, r.why)).collect(),
        images,
        built,
        executors,
        ..Opened::default()
    }
}

/// The corpus leg: `round-vm run` on the round tree, as a unit; it ends on its `unit.ran`.
pub fn corpus(p: &Ports, input: &str) -> Result<String, String> {
    let (env, leg) = ((p.env)()?, leg(bl::CORPUS, input)?);
    if leg.why == bl::ATTRIBUTE {
        return attribute_for(bl::NAME, p.units, &env, &leg);
    }
    let repo = repo_of(p, &env, &leg)?;
    if !leg.batch.is_empty() {
        io::try_round_pass_start(&env, &repo, &leg.batch)?;
    }
    let wt = PathBuf::from(&leg.wt);
    let results = bl::round_results(&leg.wt, &leg.unit);
    let argv = corpus_argv(
        &env.round_vm,
        [env.wall_secs.to_string(), env.maxpar.to_string()],
        &wt,
        &results,
        &repo.base,
        &leg.batch,
    );
    let started = start_unit(p.units, bl::NAME, &leg.unit, argv, home_vars(&env), None)?;
    start_seeds(p, &env, &leg)?;
    Ok(started)
}

/// The round's seeded runs play in a unit of their own beside its suites; [`seeds_gated`] holds
/// the certify leg for the verdict file the unit writes.
fn start_seeds(p: &Ports, env: &Env, leg: &Leg) -> Result<(), String> {
    if leg.batch.is_empty() || leg.wt.is_empty() || leg.base.is_empty() {
        return Ok(());
    }
    let file = seeds::verdict_file(&env.run, &leg.batch);
    let head = io::head_of(Path::new(&leg.wt))?;
    let said = std::fs::read_to_string(&file).unwrap_or_default();
    if said
        .lines()
        .next()
        .is_some_and(|l| l.ends_with(&format!(" {head}")))
    {
        return Ok(());
    }
    std::fs::create_dir_all(file.parent().unwrap_or(&file))
        .and_then(|()| std::fs::write(&file, format!("playing {head}\n")))
        .map_err(|e| format!("{}: {e}", file.display()))?;
    let batcher = spira_config::release_env::tool("batcher")?;
    let argv = vec![
        batcher,
        "seeds".into(),
        leg.repo.clone(),
        "--wt".into(),
        leg.wt.clone(),
        "--base".into(),
        leg.base.clone(),
        "--batch".into(),
        leg.batch.clone(),
        "--round-vm".into(),
        env.round_vm.display().to_string(),
    ];
    let key = format!("{}.seeds", leg.unit);
    start_scope(p.units, bl::NAME, &key, argv, home_vars(env), None).map(drop)
}

/// `argv`, held behind the seeds' verdict for this tree: the wait happens in the unit, never in
/// the effect that starts it.
fn seeds_gated(env: &Env, leg: &Leg, argv: Vec<String>) -> Result<Vec<String>, String> {
    if leg.batch.is_empty() || leg.wt.is_empty() || leg.base.is_empty() {
        return Ok(argv);
    }
    let head = io::head_of(Path::new(&leg.wt))?;
    let wall = seeds::Plan::from_config().map_or(0, |p| p.wall.as_secs()) + 60;
    Ok([
        spira_config::release_env::tool("batcher")?,
        "seeds-gate".into(),
        seeds::verdict_file(&env.run, &leg.batch)
            .display()
            .to_string(),
        head,
        wall.to_string(),
    ]
    .into_iter()
    .chain(argv)
    .collect())
}

fn corpus_argv(
    round_vm: &Path,
    [wall_secs, maxpar]: [String; 2],
    wt: &Path,
    results: &Path,
    base: &str,
    batch: &str,
) -> Vec<String> {
    ["timeout", "-k", "10", &wall_secs]
        .iter()
        .map(|s| s.to_string())
        .chain([
            round_vm.display().to_string(),
            "run".into(),
            wt.display().to_string(),
            "--maxpar".into(),
            maxpar,
            "--results-dir".into(),
            results.display().to_string(),
            "--base".into(),
            base.to_string(),
        ])
        .chain(
            (!batch.is_empty())
                .then(|| ["--lint-batch", batch, "--progress-batch", batch].map(str::to_string))
                .into_iter()
                .flatten(),
        )
        .collect()
}

/// A round staged behind the open one: `queue round stage`, as a unit.
pub fn stage(p: &Ports, input: &str) -> Result<String, String> {
    let (env, leg) = ((p.env)()?, leg(bl::STAGE, input)?);
    let file = env.run.join(format!("round-stage-{}.members", leg.unit));
    std::fs::write(
        &file,
        leg.members
            .iter()
            .map(|(i, t)| format!("{i}:{t}\n"))
            .collect::<String>(),
    )
    .map_err(|e| format!("{}: {e}", file.display()))?;
    let argv = vec![
        env.queue_bin.display().to_string(),
        "round".into(),
        "stage".into(),
        leg.repo.clone(),
        "--members-file".into(),
        file.display().to_string(),
        "--worktree".into(),
        leg.wt.clone(),
        "--by".into(),
        "batcher".into(),
    ];
    start_unit(p.units, bl::NAME, &leg.unit, argv, home_vars(&env), None)
}

/// The staged round's own pass: `queue round stage-test`, as a unit.
pub fn stage_test(p: &Ports, input: &str) -> Result<String, String> {
    let (env, leg) = ((p.env)()?, leg(bl::STAGE_TEST, input)?);
    let argv = vec![
        env.queue_bin.display().to_string(),
        "round".into(),
        "stage-test".into(),
        leg.repo.clone(),
        "--by".into(),
        "batcher".into(),
    ];
    start_unit(p.units, bl::NAME, &leg.unit, argv, home_vars(&env), None)
}

/// Records the red tip, then ejects: a refused eject still keeps the tip out of the next cut.
pub fn record_then_eject(
    run: &Path,
    repo: &str,
    id: &str,
    tip: &str,
    eject: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    batcher_cut::redtip::record(run, repo, id, tip);
    eject()
}

pub fn eject(p: &Ports, input: &str) -> Result<String, String> {
    let (env, leg) = ((p.env)()?, leg(bl::EJECT, input)?);
    if leg.key.ends_with(bl::RELEASE_KEY) {
        io::round_eject_release_refused(
            &env,
            &repo_of(p, &env, &leg)?,
            &leg.batch,
            &leg.bead,
            &leg.why,
        )?;
        return Ok("{}".into());
    }
    if let Some(held) = &leg.held {
        io::round_eject_held(&env, &repo_of(p, &env, &leg)?, &leg.batch, held)?;
        return Ok("{}".into());
    }
    Err(format!(
        "eject {}: it is neither a refused release nor a held eject",
        leg.key
    ))
}

pub fn eject_gate_red(p: &Ports, input: &str) -> Result<String, String> {
    let (env, leg) = ((p.env)()?, leg(bl::EJECT_GATE_RED, input)?);
    let repo = repo_of(p, &env, &leg)?;
    for (i, id) in leg.bead.split(',').filter(|s| !s.is_empty()).enumerate() {
        io::round_eject_gate_red(
            &env,
            &repo,
            &leg.batch,
            id,
            leg.reds.get(i).map_or("", String::as_str),
        )?;
    }
    Ok("{}".into())
}

pub fn withdraw(p: &Ports, input: &str) -> Result<String, String> {
    let (env, leg) = ((p.env)()?, leg(bl::WITHDRAW, input)?);
    withdraw_on(&env, &leg)?;
    Ok("{}".into())
}

/// [`withdraw`] in a resolved environment.
pub fn withdraw_on(env: &Env, leg: &Leg) -> Result<(), String> {
    io::lc_withdraw_conflict(env, &leg.bead, &leg.conflict, &leg.why)
        .map_err(|e| format!("{} not returned to REWORK: {e}", leg.bead))
}

/// Ends a member whose tip the base already holds, when a commit there names it; else sends it
/// back to its builder, saying so.
pub fn settle_unchanged(p: &Ports, input: &str) -> Result<String, String> {
    let (env, leg) = ((p.env)()?, leg(bl::SETTLE_UNCHANGED, input)?);
    if leg.why.is_empty() {
        let base = repo_of(p, &env, &leg)?.base;
        let text = io::unchanged_text(&base, &leg.bead, &leg.head);
        io::lc_withdraw_carrier(&env, &leg.bead, &leg.head, &text)?;
    } else {
        io::lc_land_unchanged(&env, &leg.bead, &leg.head, &leg.why)?;
    }
    Ok("{}".into())
}

/// `rebase-stale <bead> <repo>`, as a unit.
pub fn rebase_stale(p: &Ports, input: &str) -> Result<String, String> {
    let (env, leg) = ((p.env)()?, leg(bl::REBASE_STALE, input)?);
    let argv = vec![
        env.rebase_stale_bin.display().to_string(),
        leg.bead.clone(),
        leg.repo.clone(),
    ];
    start_unit(p.units, bl::NAME, &leg.unit, argv, home_vars(&env), None)
}

/// `queue round certify <batch> <repo>`, as a unit: the repo's own testenv or the gate.
pub fn certify(p: &Ports, input: &str) -> Result<String, String> {
    let (env, leg) = ((p.env)()?, leg(bl::CERTIFY, input)?);
    start_seeds(p, &env, &leg)?;
    let argv = seeds_gated(
        &env,
        &leg,
        bl::certify_argv(&env.queue_bin.display().to_string(), &leg),
    )?;
    start_scope(p.units, bl::NAME, &leg.unit, argv, home_vars(&env), None)
}

pub fn lc_certify(p: &Ports, input: &str) -> Result<String, String> {
    let (env, leg) = ((p.env)()?, leg(bl::LC_CERTIFY, input)?);
    io::lc_certify_round(&env, &leg.members, &leg.round_key);
    Ok("{}".into())
}

/// The base `batch`'s record names, which a base-moved refusal rebuilt the round on.
pub fn rebuilt_base(rounds: &[io::OpenRound], batch: &str) -> Result<String, String> {
    rounds
        .iter()
        .find(|r| r.id == batch)
        .map(|r| r.base.clone())
        .filter(|b| !b.is_empty())
        .ok_or_else(|| no_rebuilt_base(batch))
}

fn no_rebuilt_base(batch: &str) -> String {
    format!("round {batch} was refused base-moved and its record carries no base")
}

/// What [`land`] answers to a base-moved refusal: [`rebuilt_base`] of the records read now.
/// They are read afresh because a watched projection may not yet hold what `round land` has
/// just written, and would not refuse.
pub fn base_moved_landed(
    rounds: Result<Vec<io::OpenRound>, String>,
    batch: &str,
) -> Result<Landed, String> {
    let rounds = rounds.map_err(|e| format!("{}: {e}", no_rebuilt_base(batch)))?;
    Ok(Landed {
        base_moved: Some(rebuilt_base(&rounds, batch)?),
        ..Landed::default()
    })
}

/// `queue round land`, retried while another operation holds the lock; a refusal is an `Err`.
pub fn land(p: &Ports, input: &str) -> Result<String, String> {
    let (env, leg) = ((p.env)()?, leg(bl::LAND, input)?);
    let repo = repo_of(p, &env, &leg)?;
    let run = (p.land)(&env, &repo, &leg.batch)?;
    if io::land_base_moved(run.code) {
        eprintln!(
            "{} {}: queue round land refused base-moved for {} ({}) — certifying it again",
            bl::NAME,
            repo.name,
            leg.batch,
            run.refusal
        );
        return json(&base_moved_landed((p.rounds)(&repo.name), &leg.batch)?);
    }
    if io::land_release_unanswered(run.code) {
        eprintln!(
            "{} {}: queue round land got no verdict on the release of {} ({})",
            bl::NAME,
            repo.name,
            leg.batch,
            run.refusal
        );
        return json(&Landed {
            release_refused: Some(bl::ReleaseRefused {
                line: run.refusal,
                unanswered: true,
                ..Default::default()
            }),
            ..Landed::default()
        });
    }
    if io::land_release_refused(run.code) {
        eprintln!(
            "{} {}: queue round land refused the release of {} ({})",
            bl::NAME,
            repo.name,
            leg.batch,
            run.refusal
        );
        let changed: Vec<(String, Vec<String>)> = leg
            .members
            .iter()
            .map(|(id, tip)| (id.clone(), io::changed_paths(&repo, &leg.base, tip)))
            .collect();
        let implicated = io::implicated(&run.refusal, &changed);
        return json(&Landed {
            release_refused: Some(bl::ReleaseRefused {
                line: run.refusal,
                implicated,
                unanswered: false,
            }),
            ..Landed::default()
        });
    }
    match run.outcome {
        io::LandOutcome::Refused => Err(run.refusal),
        io::LandOutcome::Landed | io::LandOutcome::DeployFault => json(&Landed::default()),
    }
}

pub fn abandon(p: &Ports, input: &str) -> Result<String, String> {
    let (env, leg) = ((p.env)()?, leg(bl::ABANDON, input)?);
    if leg.bead == bl::NO_DRIVER {
        eprintln!(
            "batcher.local {}: abandoning round {}: {}",
            leg.repo, leg.batch, leg.why
        );
        let gone = io::round_abandon(
            &env,
            &repo_of(p, &env, &leg)?,
            &leg.batch,
            &leg.why,
            bl::NO_DRIVER,
        );
        return abandoned(gone, &leg.batch);
    }
    if leg.bead == bl::ROUND_UNJUDGED {
        eprintln!(
            "batcher.local {}: abandoning round {}: {}",
            leg.repo, leg.batch, leg.why
        );
        let gone = io::round_release_unjudged(&env, &repo_of(p, &env, &leg)?, &leg.batch, &leg.why);
        return abandoned(gone, &leg.batch);
    }
    if leg.bead == bl::ROUND_FLIP_LIMIT {
        eprintln!(
            "batcher.local {}: abandoning round {}: {}",
            leg.repo, leg.batch, leg.why
        );
        let gone = io::round_abandon_considered(
            &env,
            &repo_of(p, &env, &leg)?,
            &leg.batch,
            &leg.why,
            bl::ROUND_FLIP_LIMIT,
            &leg.why,
        );
        return abandoned(gone, &leg.batch);
    }
    let why = io::keep_red_evidence(
        &env.run,
        &leg.batch,
        &leg.why,
        &leg.reds,
        spira_config::process::cfg_parse::<u32>("SPIRA_SENDBACK_KEEP_DAYS"),
    );
    let gone = io::round_abandon_ejecting(
        &env,
        &repo_of(p, &env, &leg)?,
        &leg.batch,
        &why,
        "red",
        leg.ejected,
    );
    io::write_local_verdict(&env, &leg.repo, "red", &why);
    abandoned(gone, &leg.batch)
}

fn abandoned(gone: bool, batch: &str) -> Result<String, String> {
    gone.then(|| "{}".into())
        .ok_or_else(|| format!("round {batch} is still open: queue round abandon did not end it"))
}

pub fn promote(p: &Ports, input: &str) -> Result<String, String> {
    let (env, leg) = ((p.env)()?, leg(bl::PROMOTE, input)?);
    let p = io::round_promote(&env, &repo_of(p, &env, &leg)?)
        .ok_or("queue round promote named no round")?;
    json(&Promoted {
        batch: p.batch,
        members: p.members,
        attested: p.attested,
    })
}

/// `round-recert`: it starts the round's driver in its own unit and returns.
pub fn redrive(p: &Ports, input: &str) -> Result<String, String> {
    let (env, leg) = ((p.env)()?, leg(bl::REDRIVE, input)?);
    io::redrive_round(&repo_of(p, &env, &leg)?, &leg.batch)?;
    Ok("{}".into())
}

/// The incident for a round left open with no driver, keyed by the round.
pub fn file(p: &Ports, input: &str) -> Result<String, String> {
    let (env, leg) = ((p.env)()?, leg(bl::FILE, input)?);
    io::file_orphan_round_incident(&env, &repo_of(p, &env, &leg)?, &leg.batch, &leg.why)
}

/// A round landed: the repo's open local-red incidents are over, and the landed head names the close.
pub fn supersede_reds(p: &Ports, input: &str) -> Result<String, String> {
    let (env, leg) = ((p.env)()?, leg(bl::SUPERSEDE_REDS, input)?);
    let repo = repo_of(p, &env, &leg)?;
    let head = io::resolve_base_sha(&repo)?;
    batcher_cut::io::close_superseded_reds(&repo, &leg.batch, &head);
    Ok("{}".into())
}

/// Clears the registry rows of beads the lifecycle reports LANDED; a failure leaves the rows for the next tick.
pub fn clear_landed(p: &Ports, input: &str) -> Result<String, String> {
    let (env, leg) = ((p.env)()?, leg(bl::CLEAR_LANDED, input)?);
    let ids: Vec<String> = leg.members.iter().map(|(id, _)| id.clone()).collect();
    let cleared = batcher_cut::io::clear_landed_rows(&env, &ids)?;
    if !cleared.is_empty() {
        println!(
            "{}: re-drove the registry clearing for {}: cleared {}",
            bl::NAME,
            ids.join(" "),
            cleared.join(" ")
        );
    }
    Ok("{}".into())
}

/// Notes each bead the cut left out, once per (cause, tip), as the legacy cut does.
pub fn note_left_out(p: &Ports, input: &str) -> Result<String, String> {
    let (env, leg) = ((p.env)()?, leg(bl::NOTE_LEFT_OUT, input)?);
    let left: Vec<batcher_cut::io::LeftOut> = serde_json::from_str(&leg.why)
        .map_err(|e| format!("{}: bad list: {e}", bl::NOTE_LEFT_OUT))?;
    let repo = repo_of(p, &env, &leg)?;
    let failed = if leg.append {
        batcher_cut::io::announce_conflicts(&env, &repo, &left)
    } else {
        batcher_cut::io::announce_left_out(&env, &repo, &left)
    };
    match failed {
        0 => Ok("{}".into()),
        n => Err(format!("{n} left-out note(s) failed; they are tried again")),
    }
}

/// Ends every live `round-vm` scope of the leg's round, which the stopped leg's own unit does not hold.
pub fn stop_scopes(p: &Ports, input: &str) -> Result<String, String> {
    let leg = leg(bl::STOP_SCOPES, input)?;
    if leg.batch.is_empty() {
        return Err(
            "the stopped leg names no round, so no scope of it can be told from another's".into(),
        );
    }
    let units = p.units.ok_or("no unit manager configured")?;
    runtime::units::stop_pass_scopes(units, &leg.repo, &leg.batch)?;
    Ok("{}".into())
}

/// Keeps a certify leg's full output where `leg.key` (relative to the run dir's parent) names it.
pub fn keep_certify_output(p: &Ports, input: &str) -> Result<String, String> {
    let leg = leg(bl::KEEP_CERTIFY_OUTPUT, input)?;
    let name = std::path::Path::new(&leg.key)
        .file_name()
        .ok_or("no file name to keep the output under")?;
    let dir = p.run.join("rounds");
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let path = dir.join(name);
    std::fs::write(&path, &leg.why).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok("{}".into())
}

/// Files the unattended-pause ask through the alarms delivery path, as the floor ask is filed.
pub fn pause_ask(p: &Ports, input: &str) -> Result<String, String> {
    (p.send_ask)(input)
}

/// The pace's hold: the pause file on a red, the scoped stop on repeated infra faults.
pub fn pause(p: &Ports, input: &str) -> Result<String, String> {
    let leg = leg(bl::PAUSE, input)?;
    apply_pause(p.run, &leg, spira_config::vtime::now_epoch())?;
    Ok("{}".into())
}

fn apply_pause(run: &Path, leg: &Leg, now: u64) -> Result<(), String> {
    let files = batcher_cut::pace::Files::new(run, &leg.repo);
    if leg.bead == "stop" {
        files.stop_rounds(&leg.why, now)?;
    } else if leg.bead == "lift" {
        // A landing past the base the red round's pause was seen on: the pause is the loop's
        // own and ends here; a person's `hold:` is left as it stands.
        match std::fs::read_to_string(files.pause_file()) {
            Ok(text) if !text.starts_with("hold:") => {
                files.lift_pause("batcher", &leg.why, now)?;
                eprintln!("{} {}: {}", bl::NAME, leg.repo, leg.why);
            }
            _ => {}
        }
    } else {
        files.set_pause(&leg.why, "batcher", &leg.why, now)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{bl, marked_tips, undriven_since, RoundDrive};
    use spira_test_id::test_id;

    #[test_id(tna4n1f)]
    #[test]
    fn several_open_rounds_are_judged_by_the_earliest_undriven_one_and_a_pause_or_a_driver_clears_it(
    ) {
        let round = |opened, driven, driver_started| RoundDrive {
            opened,
            driven,
            driver_started,
        };
        let rounds = [
            round(500, false, Some(900)),
            round(700, false, None),
            round(100, true, None),
        ];
        assert_eq!(undriven_since(2000, false, &rounds), 700);
        assert_eq!(undriven_since(2000, true, &rounds), 2000);
        assert_eq!(undriven_since(2000, false, &[round(100, true, None)]), 2000);
        assert_eq!(undriven_since(2000, false, &[]), 2000);
    }

    #[test_id(tmubw02)]
    #[test]
    fn a_tree_that_names_its_image_differently_is_built_by_its_own_testenv() {
        let tree = testkit::TempDir::new("image-argv");
        let write = |path: &str, text: &str| {
            let full = tree.path().join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, text).unwrap();
        };
        write(spira_config::recipe::CONTAINERFILE, "FROM a\n");
        for (path, text) in round_vm::recipe::TAG_FUNCTION {
            write(path, text);
        }
        let log = tree.path().join("log");
        let argv = |tree: &std::path::Path| {
            crate::batcher_local::image_build_argv("installed".into(), tree, &log)
        };
        let (same, own) = argv(tree.path());
        assert_eq!((same[0].as_str(), own), ("installed", false));

        write("spira-config/src/recipe.rs", "// renamed\n");
        let (changed, own) = argv(tree.path());
        assert!(own);
        assert_eq!(changed[0], "cargo");
        let tail = changed.iter().position(|a| a == "--").unwrap() + 1;
        assert_eq!(changed[tail..], same[1..]);
    }

    #[test_id(th37ukw)]
    #[test]
    fn the_batchers_image_check_asks_the_declared_docker_daemon_and_calls_no_podman() {
        use round_vm::host::{reply, Client, Runner};
        use spira_config::container_backend::Backend;
        let endpoint = "unix:///run/user/1/docker.sock";
        let held = "localhost/spira-testenv:held";
        let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::<Vec<String>>::new()));
        let log = calls.clone();
        let runner: Runner = std::sync::Arc::new(move |argv: &[String]| {
            log.lock().unwrap().push(argv.to_vec());
            Ok(match argv.get(3).map(String::as_str) {
                Some("info") => reply(0, "[name=rootless]", ""),
                _ if argv.last().map(String::as_str) == Some(held) => reply(0, "sha256:id", ""),
                _ => reply(1, "", "No such image"),
            })
        });
        let client = Client::scripted(
            &Backend::Docker {
                endpoint: endpoint.into(),
            },
            runner,
        );
        assert_eq!(round_vm::host::image_present_on(&client, "held"), Ok(true));
        assert_eq!(
            round_vm::host::image_present_on(&client, "other"),
            Ok(false)
        );
        assert!(calls
            .lock()
            .unwrap()
            .iter()
            .all(|a| a[..3] == ["docker", "-H", endpoint]));
    }

    #[test_id(t1hmqnn)]
    #[test]
    fn a_marked_member_reads_its_branch_tip_and_a_gone_branch_reads_as_none() {
        let owing = ["moved", "gone"].map(|id| bl::Owing {
            id: id.into(),
            tip: "tip-1".into(),
            round: "B1".into(),
            since_ms: 0,
        });
        let tips = [("moved", "tip-2"), ("other", "tip-3")]
            .map(|(id, tip)| (id.to_string(), tip.to_string()))
            .into();
        assert_eq!(
            marked_tips(&owing, &tips),
            [
                ("gone".to_string(), None),
                ("moved".to_string(), Some("tip-2".to_string()))
            ]
            .into()
        );
    }
}
