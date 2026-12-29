//! New seeds of the simulator's failing worlds, played before a local round lands. A run that
//! fails is played again with its seed on the base without the round's members: passing there
//! means the members caused it and the round is red; failing there too means the mistake is older,
//! and the round goes on while one job is filed for it.

use spira_config::scratch_tree;
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use crate::io::{self, Env, Repo};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Tree {
    Round,
    Base,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Played {
    Passed,
    Failed(String),
    Unplayed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mistake {
    pub scenario: String,
    pub seed: u64,
    pub promise: String,
    pub detail: String,
}

impl Mistake {
    /// What makes two failures one mistake: the world and the promise broken in it.
    pub fn key(&self) -> String {
        format!("{}:{}", self.scenario, self.promise)
    }

    pub fn from_line(scenario: &str, seed: u64, line: &str) -> Mistake {
        let said = line
            .split_once(&format!("seed {seed}: "))
            .map_or(line, |(_, rest)| rest)
            .trim();
        let (promise, detail) = match said.strip_prefix("promise broken: ") {
            Some(rest) => rest.split_once(": ").unwrap_or((rest, "")),
            None => ("run failed", said),
        };
        Mistake {
            scenario: scenario.to_string(),
            seed,
            promise: promise.trim().to_string(),
            detail: detail.trim().to_string(),
        }
    }

    fn named(&self) -> String {
        format!("{} seed {}: {}", self.scenario, self.seed, self.promise)
    }
}

const FAILING: &str = "failing run: ";

/// A seeded-run red standing against a round tree: the run to play again, and its words.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SeedRed {
    pub scenario: String,
    pub seed: u64,
    pub said: String,
}

/// The red `file` holds for the tree at `head`.
pub fn seed_red(file: &Path, head: &str) -> Option<SeedRed> {
    let text = fs::read_to_string(file).ok()?;
    let rest = text.strip_prefix(&format!("red {head}\n{FAILING}"))?;
    let (run, said) = rest.split_once('\n')?;
    let (scenario, seed) = run.split_once(' ')?;
    Some(SeedRed {
        scenario: scenario.to_string(),
        seed: seed.parse().ok()?,
        said: said.trim_end().to_string(),
    })
}

/// The seed red this attribution of `batch` at `head` is for, and the pass it follows. The certify
/// leg names the round's own results, where no pass of a red head ever ran; a pass kept elsewhere
/// ran its suites, and its reds are attributed first.
pub fn standing(
    run: &Path,
    batch: &str,
    head: &str,
    after_pass: Option<&Path>,
) -> (Option<SeedRed>, Option<PathBuf>) {
    let certified = after_pass.is_none_or(|p| p == io::round_results_dir(run, batch));
    match seed_red(&verdict_file(run, batch), head).filter(|_| certified) {
        Some(red) => (Some(red), None),
        None => (None, after_pass.map(Path::to_path_buf)),
    }
}

/// The index of the commit of `chain` that turns the run red. The commit before the chain passes
/// and its last one fails; anything a probe cannot play leaves it untold.
pub fn first_failing(
    chain: &[String],
    mut play: impl FnMut(&str) -> Played,
) -> Result<usize, String> {
    let (mut from, mut to) = (
        0,
        chain
            .len()
            .checked_sub(1)
            .ok_or("the round has no commit")?,
    );
    while from < to {
        let mid = from + (to - from) / 2;
        match play(&chain[mid]) {
            Played::Passed => from = mid + 1,
            Played::Failed(_) => to = mid,
            Played::Unplayed(why) => return Err(format!("{} not played: {why}", chain[mid])),
        }
    }
    Ok(to)
}

/// The member of `members` (id, tip) whose merge into the round tree turns `red` red.
pub fn culprit(
    env: &Env,
    repo: &Repo,
    round: &Path,
    base: &str,
    red: &SeedRed,
    members: &[(String, String)],
) -> Result<Option<String>, String> {
    let listed = crate::gitport::output(
        Command::new("git")
            .arg("-C")
            .arg(round)
            .args(["rev-list", "--first-parent", "--reverse", "--parents"])
            .arg(format!("{base}..HEAD")),
    )
    .map_err(|e| format!("git rev-list: {e}"))?;
    if !listed.status.success() {
        return Err(format!(
            "git rev-list: {}",
            String::from_utf8_lossy(&listed.stderr).trim()
        ));
    }
    let wall = Plan::from_config()?.wall;
    merger_of(
        &String::from_utf8_lossy(&listed.stdout),
        members,
        |commit| {
            let mut live = Live::new(env, repo, round, commit, wall);
            match live.tree(Tree::Base) {
                Ok(dir) if !scenario_file(&dir, &red.scenario).is_file() => Played::Passed,
                _ => live.play(Tree::Base, &red.scenario, red.seed),
            }
        },
    )
}

/// The member whose merge is the first commit `play` fails in `listed` (`rev-list --parents`,
/// oldest first); `None` when the last one passes.
fn merger_of(
    listed: &str,
    members: &[(String, String)],
    mut play: impl FnMut(&str) -> Played,
) -> Result<Option<String>, String> {
    let commits: Vec<Vec<&str>> = listed.lines().map(|l| l.split(' ').collect()).collect();
    let chain: Vec<String> = commits.iter().map(|c| c[0].to_string()).collect();
    match chain.last().map(|head| play(head)) {
        Some(Played::Passed) => return Ok(None),
        Some(Played::Unplayed(why)) => return Err(format!("the round tree not played: {why}")),
        _ => {}
    }
    let at = first_failing(&chain, play)?;
    let merged = commits[at].get(2).copied().unwrap_or_default();
    members
        .iter()
        .find(|(_, tip)| tip == merged)
        .map(|(id, _)| Some(id.clone()))
        .ok_or_else(|| format!("the run first fails at {}, no member's merge", chain[at]))
}

/// The whole message of a failed run, from the line that names its seed to the end.
fn failure_of(said: &str, seed: u64) -> Option<String> {
    let at = said.find(&format!("seed {seed}: "))?;
    let from = said[..at].rfind('\n').map_or(0, |n| n + 1);
    Some(said[from..].trim_end().to_string())
}

pub struct Plan {
    pub scenarios: Vec<String>,
    pub per_scenario: u64,
    pub first: u64,
    pub file_max: usize,
    pub wall: Duration,
}

impl Plan {
    pub fn from_config() -> Result<Plan, String> {
        use spira_config::process::{cfg, cfg_parse};
        Ok(Plan {
            scenarios: cfg("SPIRA_SIM_SCENARIOS")?
                .split_whitespace()
                .map(str::to_string)
                .collect(),
            per_scenario: cfg_parse("SPIRA_SIM_SEEDS")?,
            first: cfg_parse("SPIRA_SIM_SEED_FIRST")?,
            file_max: cfg_parse("SPIRA_SIM_FILE_MAX")?,
            wall: Duration::from_secs(cfg_parse("SPIRA_SIM_WALL_SECS")?),
        })
    }
}

pub trait World {
    fn present(&self, scenario: &str) -> bool;
    fn play(&mut self, tree: Tree, scenario: &str, seed: u64) -> Played;
    /// The id of the item the seeds are now on.
    fn file(&mut self, seeds: &[Mistake]) -> Result<String, String>;
    fn out_of_time(&self) -> bool;
}

/// The next seed of each scenario no round has played.
pub struct Ledger<'a>(pub &'a Path);

impl Ledger<'_> {
    pub fn next(&self, scenario: &str, first: u64) -> u64 {
        fs::read_to_string(self.0.join(scenario))
            .ok()
            .and_then(|t| t.trim().parse().ok())
            .map_or(first, |n: u64| n.max(first))
    }

    pub fn set(&self, scenario: &str, next: u64) -> Result<(), String> {
        fs::create_dir_all(self.0)
            .and_then(|()| fs::write(self.0.join(scenario), format!("{next}\n")))
            .map_err(|e| format!("{}: {e}", self.0.display()))
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Outcome {
    pub played: Vec<(String, u64)>,
    pub caused: Vec<Mistake>,
    pub older: Vec<Mistake>,
    pub filed: Vec<String>,
    pub held_back: Vec<Mistake>,
    pub unplayed: Vec<String>,
    pub undecided: Vec<String>,
    pub notes: Vec<String>,
}

impl Outcome {
    /// The red as the verdict file carries it: [`FAILING`]'s line, then the words.
    pub fn red(&self) -> Option<String> {
        (!self.caused.is_empty()).then(|| {
            let named: Vec<String> = self.caused.iter().map(Mistake::named).collect();
            let first = &self.caused[0];
            format!(
                "{FAILING}{} {}\nseeded runs found what the round's members broke, and the base without them keeps: {} ({})",
                first.scenario,
                first.seed,
                named.join("; "),
                first.detail
            )
        })
    }

    pub fn fields(&self) -> Vec<(&'static str, String)> {
        let list = |ms: &[Mistake]| ms.iter().map(Mistake::named).collect::<Vec<_>>().join("; ");
        vec![
            (
                "sim_seeds",
                self.played
                    .iter()
                    .map(|(s, n)| format!("{s}:{n}"))
                    .collect::<Vec<_>>()
                    .join(" "),
            ),
            ("sim_caused", list(&self.caused)),
            ("sim_older", list(&self.older)),
            ("sim_filed", self.filed.join("; ")),
            ("sim_held_back", list(&self.held_back)),
            ("sim_unplayed", self.unplayed.join("; ")),
            ("sim_undecided", self.undecided.join("; ")),
            ("sim_notes", self.notes.join("; ")),
        ]
    }
}

pub fn step(plan: &Plan, ledger: &Ledger, world: &mut dyn World) -> Outcome {
    let mut out = Outcome::default();
    let mut failed = vec![];
    let present: Vec<&String> = plan.scenarios.iter().filter(|s| world.present(s)).collect();
    for scenario in present {
        let from = ledger.next(scenario, plan.first);
        let mut next = from;
        for seed in from..from.saturating_add(plan.per_scenario) {
            if world.out_of_time() {
                out.unplayed
                    .push(format!("{scenario} seed {seed}: out of time"));
                continue;
            }
            next = seed + 1;
            out.played.push((scenario.clone(), seed));
            match world.play(Tree::Round, scenario, seed) {
                Played::Passed => {}
                Played::Unplayed(why) => {
                    out.played.pop();
                    next = seed;
                    out.unplayed.push(format!("{scenario} seed {seed}: {why}"));
                    break;
                }
                Played::Failed(line) => failed.push(Mistake::from_line(scenario, seed, &line)),
            }
        }
        if let Err(e) = ledger.set(scenario, next) {
            out.notes
                .push(format!("the seeds played are not kept: {e}"));
        }
    }
    for m in failed {
        match world.play(Tree::Base, &m.scenario, m.seed) {
            Played::Failed(_) => out.older.push(m),
            Played::Passed => out.caused.push(m),
            Played::Unplayed(why) => out
                .undecided
                .push(format!("{} not played on the base: {why}", m.named())),
        }
    }
    if out.caused.is_empty() {
        file(plan, world, &mut out);
    }
    out
}

fn file(plan: &Plan, world: &mut dyn World, out: &mut Outcome) {
    let mut by_key: BTreeMap<String, Vec<Mistake>> = BTreeMap::new();
    for m in &out.older {
        by_key.entry(m.key()).or_default().push(m.clone());
    }
    for (n, (key, seeds)) in by_key.into_iter().enumerate() {
        if n >= plan.file_max {
            out.held_back.extend(seeds);
            continue;
        }
        match world.file(&seeds) {
            Ok(id) => out.filed.push(format!("{id} {key}")),
            Err(e) => out.notes.push(format!("{key} not filed: {e}")),
        }
    }
}

pub struct Live<'a> {
    env: &'a Env,
    repo: &'a Repo,
    round: &'a Path,
    base: &'a str,
    base_tree: Option<PathBuf>,
    bins: BTreeMap<Tree, Result<PathBuf, String>>,
    started: Instant,
    wall: Duration,
}

impl<'a> Live<'a> {
    pub fn new(
        env: &'a Env,
        repo: &'a Repo,
        round: &'a Path,
        base: &'a str,
        wall: Duration,
    ) -> Self {
        Live {
            env,
            repo,
            round,
            base,
            base_tree: None,
            bins: BTreeMap::new(),
            started: Instant::now(),
            wall,
        }
    }

    fn left(&self) -> String {
        self.wall
            .saturating_sub(self.started.elapsed())
            .as_secs()
            .max(1)
            .to_string()
    }

    fn tree(&mut self, tree: Tree) -> Result<PathBuf, String> {
        if tree == Tree::Round {
            return Ok(self.round.to_path_buf());
        }
        if let Some(dir) = &self.base_tree {
            return Ok(dir.clone());
        }
        let dir = self.env.run.join("sim-base").join(&self.repo.name);
        let mut git = |args: &[&OsStr]| {
            scratch_tree::answer(crate::gitport::output(
                Command::new("git")
                    .arg("-C")
                    .arg(&self.repo.path)
                    .args(args),
            ))
        };
        let _ = git(&["worktree", "prune"].map(OsStr::new));
        if scratch_tree::half_made(&dir) {
            scratch_tree::clear_broken(&mut git, &dir)?;
        }
        if dir.join(".git").exists() {
            scratch_tree::answer(crate::gitport::output(
                Command::new("git")
                    .arg("-C")
                    .arg(&dir)
                    .args(["checkout", "--detach", "--force", self.base]),
            ))
            .map(drop)
        } else {
            scratch_tree::add(&mut git, &["--detach"], &dir, self.base)
        }
        .map_err(|why| format!("no tree at the base: {why}"))?;
        self.base_tree = Some(dir.clone());
        Ok(dir)
    }

    fn bin(&mut self, tree: Tree) -> Result<PathBuf, String> {
        if let Some(done) = self.bins.get(&tree) {
            return done.clone();
        }
        let built = self.tree(tree).and_then(|dir| {
            let out = crate::gitport::output(
                spira_config::bounded::bounded_for("cargo", &self.left())
                    .current_dir(&dir)
                    .args(["build", "-p", "spira-sim", "--bin", "sim"]),
            )
            .map_err(|e| format!("cargo build: {e}"))?;
            if out.status.success() {
                Ok(dir.join("target/debug/sim"))
            } else {
                Err(format!(
                    "the simulator did not build: {}",
                    spira_config::bounded::failure_words(
                        out.status.code(),
                        &out.stderr[out.stderr.len().saturating_sub(400)..],
                        &self.left()
                    )
                ))
            }
        });
        self.bins.insert(tree, built.clone());
        built
    }
}

impl World for Live<'_> {
    fn present(&self, scenario: &str) -> bool {
        scenario_file(self.round, scenario).is_file()
    }

    fn play(&mut self, tree: Tree, scenario: &str, seed: u64) -> Played {
        let (bin, dir) = match self.bin(tree).and_then(|b| Ok((b, self.tree(tree)?))) {
            Ok(both) => both,
            Err(why) => return Played::Unplayed(why),
        };
        let scratch = self
            .env
            .run
            .join("tmp")
            .join(format!("sim-{}", std::process::id()));
        let _ = fs::create_dir_all(&scratch);
        let mut cmd = spira_config::bounded::bounded_for(&bin, &self.left());
        cmd.arg("run")
            .arg(scenario_file(&dir, scenario))
            .args(["--seed", &seed.to_string()])
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("TMPDIR", &scratch);
        let ran = crate::gitport::output(&mut cmd);
        let _ = fs::remove_dir_all(&scratch);
        match ran {
            Err(e) => Played::Unplayed(e.to_string()),
            Ok(o) if o.status.success() => Played::Passed,
            Ok(o) if o.status.code() == Some(1) => {
                match failure_of(&String::from_utf8_lossy(&o.stderr), seed)
                    .or_else(|| failure_of(&String::from_utf8_lossy(&o.stdout), seed))
                {
                    Some(said) => Played::Failed(said),
                    None => Played::Unplayed("it failed and named no seed".to_string()),
                }
            }
            Ok(o) => Played::Unplayed(spira_config::bounded::failure_words(
                o.status.code(),
                &o.stderr,
                &self.left(),
            )),
        }
    }

    fn file(&mut self, seeds: &[Mistake]) -> Result<String, String> {
        io::file_sim_mistake(self.env, self.repo, seeds)
    }

    fn out_of_time(&self) -> bool {
        self.started.elapsed() >= self.wall
    }
}

pub fn scenario_file(tree: &Path, scenario: &str) -> PathBuf {
    tree.join("spira/sim/scenarios")
        .join(format!("{scenario}.toml"))
}

pub fn verdict_file(run: &Path, batch: &str) -> PathBuf {
    run.join("rounds").join(format!("{batch}.seeds"))
}

fn verdict_watch(dir: &Path) -> Result<file_watch::Inotify, String> {
    let ino = file_watch::Inotify::init().map_err(|e| file_watch::explain(&e))?;
    ino.watches()
        .add(
            dir,
            file_watch::WatchMask::MOVED_TO | file_watch::WatchMask::CLOSE_WRITE,
        )
        .map_err(|e| file_watch::explain(&e))?;
    Ok(ino)
}

/// The first line of the verdict file, once it no longer says the seeds are playing `head`: woken
/// by the file's directory, not by a clock; `None` when `within` ends first.
pub fn await_verdict(file: &Path, head: &str, within: std::time::Duration) -> Option<String> {
    use std::os::fd::AsRawFd;
    let playing = format!("playing {head}");
    let first = || {
        std::fs::read_to_string(file)
            .ok()
            .and_then(|t| t.lines().next().map(str::to_string))
    };
    let dir = file.parent().unwrap_or(file);
    let mut ino = verdict_watch(dir)
        .map_err(|why| eprintln!("batcher: seeds-gate: cannot watch {}: {why}", dir.display()))
        .ok()?;
    let deadline = std::time::Instant::now() + within;
    let mut buf = [0u8; 4096];
    loop {
        let said = first();
        if said.as_deref() != Some(playing.as_str()) {
            return said.or(Some(String::new()));
        }
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            return None;
        }
        let mut p = libc::pollfd {
            fd: ino.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let ms = left.as_millis().min(i32::MAX as u128) as i32 + 1;
        // SAFETY: `p` is one initialised pollfd.
        unsafe { libc::poll(&mut p, 1, ms) };
        if p.revents != 0 {
            let _ = ino.read_events(&mut buf);
        }
    }
}

/// Plays the round's seeds. `Err` is the round's red; anything else lets it land.
pub fn before_landing(
    env: &Env,
    repo: &Repo,
    round: &Path,
    base: &str,
    batch: &str,
) -> Result<(), String> {
    let plan = match Plan::from_config() {
        Ok(p) if p.per_scenario > 0 => p,
        Ok(_) => return Ok(()),
        Err(e) => {
            eprintln!(
                "batcher.local {}: no seeded runs, the settings are unread: {e}",
                repo.name
            );
            return Ok(());
        }
    };
    let mut live = Live::new(env, repo, round, base, plan.wall);
    if !plan.scenarios.iter().any(|s| live.present(s)) {
        return Ok(());
    }
    let out = step(&plan, &Ledger(&env.run.join("sim-seeds")), &mut live);
    drop(live);
    let mut fields = vec![("repo", repo.name.clone()), ("batch", batch.to_string())];
    fields.extend(out.fields());
    eprintln!(
        "batcher.local {}: round {batch} played {} seeded run(s): {} caused by the round, {} older, filed {}, held back {}",
        repo.name,
        out.played.len(),
        out.caused.len(),
        out.older.len(),
        out.filed.len(),
        out.held_back.len()
    );
    io::tsd_append(env, "sim-round", &fields);
    report(&repo.name, &out);
    out.red().map_or(Ok(()), Err)
}

fn report(repo: &str, out: &Outcome) {
    use spira_otel::metrics::Point;
    let sink = spira_otel::metrics::sink_for(
        spira_config::process::cfg("SPIRA_METRICS_ENDPOINT")
            .ok()
            .as_deref(),
        "batcher",
    );
    for scenario in out
        .played
        .iter()
        .map(|(s, _)| s)
        .collect::<std::collections::BTreeSet<_>>()
    {
        let of = |ms: &[Mistake]| ms.iter().filter(|m| &m.scenario == scenario).count() as u64;
        let runs = out.played.iter().filter(|(s, _)| s == scenario).count() as u64;
        let labels = |cause: &'static str| {
            [
                ("repo", repo),
                ("scenario", scenario.as_str()),
                ("cause", cause),
            ]
        };
        sink.push(
            &[Point::Count {
                name: "spira_sim_seeded_runs",
                value: runs,
            }],
            &[("repo", repo), ("scenario", scenario.as_str())],
        );
        for (cause, found) in [("round", of(&out.caused)), ("older", of(&out.older))] {
            sink.push(
                &[Point::Count {
                    name: "spira_sim_failed_runs",
                    value: found,
                }],
                &labels(cause),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use spira_test_id::test_id;
    use std::collections::{BTreeMap, BTreeSet};

    /// Which (tree, scenario, seed) fail, and with what; filings recorded; a filing may refuse.
    #[derive(Default)]
    struct Fake {
        fails: BTreeMap<(Tree, String, u64), String>,
        filed: Vec<Vec<Mistake>>,
        refuse_filing: bool,
        late_after: Option<usize>,
        plays: usize,
    }

    impl World for Fake {
        fn present(&self, _: &str) -> bool {
            true
        }
        fn play(&mut self, tree: Tree, scenario: &str, seed: u64) -> Played {
            self.plays += 1;
            match self.fails.get(&(tree, scenario.to_string(), seed)) {
                Some(line) if line.starts_with("unplayed") => Played::Unplayed(line.clone()),
                Some(line) => Played::Failed(line.clone()),
                None => Played::Passed,
            }
        }
        fn file(&mut self, seeds: &[Mistake]) -> Result<String, String> {
            if self.refuse_filing {
                return Err("the store did not answer".into());
            }
            self.filed.push(seeds.to_vec());
            Ok(format!("it-{}", self.filed.len()))
        }
        fn out_of_time(&self) -> bool {
            self.late_after.is_some_and(|n| self.plays >= n)
        }
    }

    fn plan(per: u64, file_max: usize) -> Plan {
        Plan {
            scenarios: vec!["world-a".into(), "world-b".into()],
            per_scenario: per,
            first: 40,
            file_max,
            wall: Duration::from_secs(1),
        }
    }

    fn broke(seed: u64, promise: &str) -> String {
        format!("seed {seed}: promise broken: {promise}: sp-x was told twice")
    }

    fn fail_on(f: &mut Fake, trees: &[Tree], scenario: &str, seed: u64, promise: &str) {
        for t in trees {
            f.fails
                .insert((*t, scenario.into(), seed), broke(seed, promise));
        }
    }

    fn dir(name: &str) -> testkit::TempDir {
        testkit::TempDir::new(name)
    }

    #[test_id(tsw5e7v)]
    #[test]
    fn the_wait_for_a_verdict_is_woken_by_the_file_and_ends_at_its_deadline() {
        let dir = testkit::TempDir::new("seeds-wait");
        let f = dir.path().join("r.seeds");
        std::fs::write(&f, "playing abc\n").unwrap();
        assert_eq!(await_verdict(&f, "abc", Duration::ZERO), None);
        let (g, tmp) = (f.clone(), dir.path().join("r.tmp"));
        let writer = std::thread::spawn(move || {
            std::fs::write(&tmp, "red abc\nscenario s\n").unwrap();
            std::fs::rename(&tmp, &g).unwrap();
        });
        let said = await_verdict(&f, "abc", Duration::from_secs(20));
        writer.join().unwrap();
        assert_eq!(said.as_deref(), Some("red abc"));
        assert_eq!(
            await_verdict(&f, "def", Duration::from_secs(20)).as_deref(),
            Some("red abc")
        );
    }

    #[test_id(t0mkbw2)]
    #[test]
    fn a_line_that_names_a_promise_gives_the_scenario_and_promise_that_make_one_mistake() {
        let m = Mistake::from_line(
            "world-a",
            7,
            "seed 7: promise broken: nothing lands twice: sp-a landed in r1 and r2",
        );
        assert_eq!(
            (m.key().as_str(), m.detail.as_str()),
            ("world-a:nothing lands twice", "sp-a landed in r1 and r2")
        );
        let other = Mistake::from_line("world-a", 9, "seed 9: the goal row is not in its state");
        assert_eq!(other.promise, "run failed");
        assert_ne!(other.key(), m.key());
    }

    #[test_id(tfqped2)]
    #[test]
    fn the_verdict_file_keeps_the_whole_message_of_the_first_failing_run() {
        let d = dir("whole");
        let message = "seed 41: a hosted program answered a request with no default of its own:\nbatcher asked w hel.new";
        let printed = format!("sim: {message}\n");
        let mut f = Fake::default();
        f.fails.insert(
            (Tree::Round, "world-a".into(), 41),
            failure_of(&printed, 41).expect("the run names its seed"),
        );
        let out = step(&plan(4, 3), &Ledger(d.path()), &mut f);
        let file = d.path().join("r.seeds");
        std::fs::write(&file, format!("red abc\n{}\n", out.red().unwrap())).unwrap();
        let red = seed_red(&file, "abc").expect("the file holds the red");
        assert_eq!((red.scenario.as_str(), red.seed), ("world-a", 41));
        assert!(red.said.contains("batcher asked w hel.new"), "{}", red.said);
        assert_eq!(seed_red(&file, "def"), None);
    }

    #[test_id(t3t4ccs)]
    #[test]
    fn the_commit_that_turned_a_run_red_is_found_and_an_unplayable_one_ties_nothing() {
        let chain: Vec<String> = (0..15).map(|n| format!("c{n}")).collect();
        for guilty in 0..15 {
            let at = first_failing(&chain, |c| {
                if c[1..].parse::<usize>().unwrap() < guilty {
                    Played::Passed
                } else {
                    Played::Failed("seed 1: x".into())
                }
            });
            assert_eq!(at, Ok(guilty));
        }
        assert!(first_failing(&chain, |_| Played::Unplayed("no build".into())).is_err());
    }

    #[test_id(tsmootl)]
    #[test]
    fn the_member_named_is_the_one_whose_merge_first_fails_and_the_rounds_own_commit_names_none() {
        let listed = "m1 base t1\nm2 m1 t2\nfold m2\n";
        let members = [("sp-a", "t1"), ("sp-b", "t2")].map(|(i, t)| (i.into(), t.into()));
        let failing_from = |first: &'static str| {
            let order = ["m1", "m2", "fold"];
            merger_of(listed, &members, move |c| {
                let at = |x| order.iter().position(|o| *o == x).unwrap();
                if at(c) < at(first) {
                    Played::Passed
                } else {
                    Played::Failed("seed 1: x".into())
                }
            })
        };
        assert_eq!(failing_from("m2"), Ok(Some("sp-b".into())));
        assert_eq!(failing_from("m1"), Ok(Some("sp-a".into())));
        assert!(failing_from("fold").is_err());
        assert_eq!(merger_of(listed, &members, |_| Played::Passed), Ok(None));
    }

    #[test_id(tlk41jp)]
    #[test]
    fn a_seed_red_stands_for_the_certify_leg_and_leaves_a_corpus_passs_reds_to_that_pass() {
        let d = dir("standing");
        std::fs::create_dir_all(d.path().join("rounds")).unwrap();
        std::fs::write(
            verdict_file(d.path(), "b"),
            "red abc\nfailing run: world-a 41\nrun failed\n",
        )
        .unwrap();
        let certify = io::round_results_dir(d.path(), "b");
        let (red, pass) = standing(d.path(), "b", "abc", Some(&certify));
        assert_eq!((red.map(|r| r.seed), pass), (Some(41), None));
        let corpus = d.path().join("corpus-results");
        let followed = standing(d.path(), "b", "abc", Some(&corpus));
        assert_eq!(followed, (None, Some(corpus.clone())));
        assert_eq!(standing(d.path(), "b", "def", Some(&certify)).0, None);
    }

    #[test_id(tfcppwm)]
    #[test]
    fn each_round_plays_seeds_no_earlier_round_played() {
        let d = dir("fresh");
        let ledger = Ledger(d.path());
        let mut seen = BTreeSet::new();
        for _ in 0..3 {
            let out = step(&plan(4, 3), &ledger, &mut Fake::default());
            assert_eq!(out.played.len(), 8);
            for p in out.played {
                assert!(seen.insert(p.clone()), "{p:?} was played twice");
            }
        }
        assert_eq!(ledger.next("world-a", 40), 52);
    }

    #[test_id(t7efsva)]
    #[test]
    fn a_failure_the_base_passes_makes_the_round_red_naming_promise_and_seed_and_files_nothing() {
        let d = dir("caused");
        let mut f = Fake::default();
        fail_on(&mut f, &[Tree::Round], "world-b", 42, "nothing lands twice");
        let out = step(&plan(4, 3), &Ledger(d.path()), &mut f);
        let red = out.red().expect("the round is red");
        assert!(
            red.contains("world-b seed 42: nothing lands twice"),
            "{red}"
        );
        assert!(f.filed.is_empty() && out.filed.is_empty());
    }

    #[test_id(ttehv6y)]
    #[test]
    fn a_failure_the_base_has_too_goes_on_and_is_filed_with_its_seed() {
        let d = dir("older");
        let mut f = Fake::default();
        fail_on(
            &mut f,
            &[Tree::Round, Tree::Base],
            "world-a",
            41,
            "nothing lands twice",
        );
        let out = step(&plan(4, 3), &Ledger(d.path()), &mut f);
        assert_eq!(out.red(), None);
        assert_eq!(f.filed.len(), 1);
        assert_eq!(
            (f.filed[0][0].seed, f.filed[0][0].scenario.as_str()),
            (41, "world-a")
        );
    }

    #[test_id(t4ri0ih)]
    #[test]
    fn a_second_seed_of_the_same_promise_in_the_same_world_is_one_filing_naming_both_seeds() {
        let d = dir("same");
        let mut f = Fake::default();
        for seed in [41, 43] {
            fail_on(
                &mut f,
                &[Tree::Round, Tree::Base],
                "world-a",
                seed,
                "nothing lands twice",
            );
        }
        let out = step(&plan(4, 3), &Ledger(d.path()), &mut f);
        assert_eq!(
            out.filed,
            vec!["it-1 world-a:nothing lands twice".to_string()]
        );
        assert_eq!(
            f.filed[0].iter().map(|m| m.seed).collect::<Vec<_>>(),
            vec![41, 43]
        );
    }

    #[test_id(tf58pzl)]
    #[test]
    fn no_round_files_more_than_the_bound_and_the_rest_are_named() {
        let d = dir("bound");
        let mut f = Fake::default();
        for (i, promise) in ["p1", "p2", "p3", "p4"].iter().enumerate() {
            fail_on(
                &mut f,
                &[Tree::Round, Tree::Base],
                "world-a",
                41 + i as u64,
                promise,
            );
        }
        let out = step(&plan(6, 2), &Ledger(d.path()), &mut f);
        assert_eq!(out.filed.len(), 2);
        assert_eq!(f.filed.len(), 2);
        assert_eq!(out.held_back.len(), 2);
        assert!(out
            .fields()
            .iter()
            .any(|(k, v)| *k == "sim_held_back" && v.contains("seed 43: p3")));
    }

    #[test_id(t713ozc)]
    #[test]
    fn a_filing_that_fails_does_not_change_the_verdict() {
        let d = dir("refused");
        let mut f = Fake {
            refuse_filing: true,
            ..Fake::default()
        };
        fail_on(
            &mut f,
            &[Tree::Round, Tree::Base],
            "world-a",
            41,
            "nothing lands twice",
        );
        let out = step(&plan(4, 3), &Ledger(d.path()), &mut f);
        assert_eq!(out.red(), None);
        assert!(
            out.notes.iter().any(|n| n.contains("not filed")),
            "{:?}",
            out.notes
        );
    }

    #[test_id(tad6dzt)]
    #[test]
    fn a_run_that_cannot_be_played_on_the_base_is_neither_red_nor_filed_and_is_named() {
        let d = dir("unplayed-base");
        let mut f = Fake::default();
        fail_on(&mut f, &[Tree::Round], "world-a", 41, "nothing lands twice");
        f.fails.insert(
            (Tree::Base, "world-a".into(), 41),
            "unplayed: no tree".into(),
        );
        let out = step(&plan(4, 3), &Ledger(d.path()), &mut f);
        assert!(out.red().is_none() && f.filed.is_empty());
        assert_eq!(out.undecided.len(), 1);
    }

    #[test_id(tyzamhq)]
    #[test]
    fn seeds_left_unplayed_for_time_are_named_and_played_by_a_later_round() {
        let d = dir("late");
        let ledger = Ledger(d.path());
        let mut f = Fake {
            late_after: Some(3),
            ..Fake::default()
        };
        let out = step(&plan(4, 3), &ledger, &mut f);
        assert_eq!(out.played.len(), 3);
        assert!(!out.unplayed.is_empty());
        assert_eq!(ledger.next("world-a", 40), 43);
    }

    #[test_id(tjd7zkt)]
    #[test]
    fn a_seed_that_could_not_be_played_is_not_counted_as_played() {
        let d = dir("not-built");
        let ledger = Ledger(d.path());
        let mut f = Fake::default();
        f.fails.insert(
            (Tree::Round, "world-a".into(), 40),
            "unplayed: the simulator did not build".into(),
        );
        let out = step(&plan(4, 3), &ledger, &mut f);
        assert!(
            out.played.iter().all(|(s, _)| s == "world-b"),
            "{:?}",
            out.played
        );
        assert_eq!(ledger.next("world-a", 40), 40);
        assert_eq!(out.unplayed.len(), 1);
    }
}
