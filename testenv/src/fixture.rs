//! The container tier: one batch container, its install, the shared test-DB baseline and
//! the per-suite exec environment (DESIGN.md §4.2). Everything goes through
//! [`ContainerRuntime`], so the orchestration is tested against a fake.

use crate::container::RC_QUEUE;
use crate::plan;
use crate::record::Mode;
use crate::runtime::{ContainerRuntime, ExecOutcome, ExecRequest, RC_DEADLINE};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

// Baked into the image; must agree with the Containerfile (and container.rs).
/// Units suspended (ctrl.sh) before install, each with the reason it cannot run in the
/// container. Loom and the cockpit collector need a live Dolt data directory, and the
/// container is configured with none (`CONFIGURE_DOLT_DATA=`); the image's rustc is not the
/// reason.
pub const SUSPENDED_UNITS: [(&str, &str); 2] = [
    (
        "spira-loom",
        "container is configured without a Dolt data directory, so it has no backing store",
    ),
    (
        "spira-call",
        "polls bd ready every 15s, which a batch's bd-meter must not count",
    ),
];

/// How much of the instance a batch's setup provisions ([`Session::setup_steps`]). Ordered:
/// each level is the one before it plus more.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Provision {
    /// Stage the release only: `SPIRA_BATCH_SKIP_INSTALL`, or a filtered unit run that
    /// stages no binary.
    Stage,
    /// Stage and configure, so every suite's `SPIRA_TOML` exists; nothing installed. A batch
    /// none of whose suites declares `# requires: testenv` needs no more (sp-vkmgmx): only
    /// those suites use the instance's systemd user units, and the guard bails any of them
    /// run outside testenv.
    Configure,
    /// Stage, configure, suspend [`SUSPENDED_UNITS`] and install the instance's units.
    Install,
}

impl Provision {
    /// The level for a batch: `Stage` when `provisioning` is off, else `Install` when a
    /// selected suite needs the installed instance, else `Configure`.
    pub fn for_batch(provisioning: bool, needs_install: bool) -> Self {
        match (provisioning, needs_install) {
            (false, _) => Provision::Stage,
            (true, true) => Provision::Install,
            (true, false) => Provision::Configure,
        }
    }

    /// What the run's log says this session's setup does.
    pub fn describe(self) -> &'static str {
        match self {
            Provision::Stage => "stages only (no configure, no install)",
            Provision::Configure => {
                "stages and configures, no install: no selected suite declares `# requires: testenv`"
            }
            Provision::Install => {
                "stages, configures and installs: a selected suite needs the installed instance"
            }
        }
    }
}

pub const SPIRA_USER: &str = "spirauser";
pub const USER_RUNTIME: &str = system_paths::guest::RUN_USER_1001;
pub const CONTAINER_CARGO: &str = system_paths::guest::VAR_SPIRA_CARGO;
pub const CONTAINER_CARGO_TARGET: &str = system_paths::guest::VAR_SPIRA_CARGO_TARGET;
pub const WORKSPACE: &str = system_paths::guest::WORKSPACE;
/// Where every test database lives inside the container (sp-t26yx): the container's `/tmp`
/// is a tmpfs (`podman run --systemd=true`), so a throwaway database's fsyncs never reach the
/// host disk. On the overlay (`/var/tmp`) a `bd init`'s CREATE DATABASE queued behind the
/// host's page flushing and overran bd's 10 s read timeout (`[mysql] i/o timeout`).
pub const CONTAINER_TESTDB_ROOT: &str = system_paths::guest::TMP_SPIRA_TESTDB;
/// Where the host's template cache is bound, read-only, inside the container: the template
/// step copies a cached template from it instead of building one ([`Session::keep_template`]).
pub const CONTAINER_TESTDB_CACHE: &str = system_paths::guest::VAR_CACHE_SPIRA_TESTDB_TEMPLATES;
/// The longest a built template's copy out to the host cache may take; past it the batch
/// goes on and the next batch builds again.
// batch-job: a podman cp of a template out of a batch container, a step of the batch's setup
const TEMPLATE_STORE_TIMEOUT: Duration = Duration::from_secs(60);
/// The variable that hands the template step [`CONTAINER_TESTDB_CACHE`] (`testdb template
/// --cache` in the environment).
pub const TESTDB_TEMPLATE_CACHE_ENV: &str = "TESTDB_TEMPLATE_CACHE";

/// The host's template cache under the batch run directory, created if missing; None when it
/// cannot be, and every batch builds its template as before.
pub fn host_testdb_cache(run: &Path) -> Option<PathBuf> {
    let d = run.join("testdb-templates");
    fs::create_dir_all(&d).ok().map(|()| d)
}

/// Pure over the two cgroup files' contents (`pids.max` is a number or the word `max`).
pub fn pids_peak_line(peak: &str, max: &str) -> Option<String> {
    let peak: u64 = peak.trim().parse().ok()?;
    let max = max.trim();
    (max == "max" || max.parse::<u64>().is_ok()).then(|| format!("peak tasks {peak} of {max}"))
}

/// What the one setup exec established ([`Session::setup`]).
#[derive(Debug, Clone, PartialEq)]
pub struct Setup {
    /// Requirement tokens `command -v` did not find.
    pub unmet: BTreeSet<String>,
    /// The testdb template step's rc and output.
    pub template: ExecOutcome,
    pub template_ms: u64,
    /// Seconds each setup phase ran inside the container, in order.
    pub phase_secs: Vec<(&'static str, f64)>,
    /// The exec's wall on the host; the difference is podman's own cost.
    pub wall_secs: f64,
}

/// A setup that did not complete, with the VERDICT reason word it maps to (`stage`,
/// `install`, or `deadline` for [`Fault::Deadline`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupFault {
    pub fault: Fault,
    pub reason: &'static str,
}

/// The template and every server fixture live under [`CONTAINER_TESTDB_ROOT`], and
/// `testenv testdb` refuses a root that is not a tmpfs rather than silently fsync to disk.
pub fn testdb_root_env() -> Vec<(String, String)> {
    vec![
        kv("TESTDB_ROOT", CONTAINER_TESTDB_ROOT),
        kv("TESTDB_REQUIRE_TMPFS", "1"),
    ]
}

fn static_phase(p: &str) -> &'static str {
    match p {
        "requirements" => "requirements",
        "testdb" => "testdb",
        _ => "install",
    }
}

fn tail(s: &str, n: usize) -> String {
    let lines: Vec<&str> = s.lines().collect();
    lines[lines.len().saturating_sub(n)..].join("\n")
}

/// The image's own PATH (Containerfile: `PATH=/usr/local/cargo/bin:$PATH` over Debian's
/// default). A launched process's PATH is the staged release's `bin/` and `spira/`, then this
/// — set outright, never appended to (sp-isom7).
pub fn image_path() -> String {
    let tools: Vec<&str> = IMAGE_TOOL_PATH.split(':').collect();
    [
        tools[0],
        tools[1],
        system_paths::USR_LOCAL_BIN,
        tools[2],
        system_paths::USR_BIN,
        tools[3],
        system_paths::BIN,
    ]
    .join(":")
}

/// The image's tool directories outside the system ones every launcher PATH ends with: the
/// suite's declared `SPIRA_PATH`, so a Rust child PATH built from the declaration
/// (`release_env::launcher_path`) still reaches cargo.
pub const IMAGE_TOOL_PATH: &str = system_paths::guest::IMAGE_TOOL_PATH;

/// Writes the container's config file ([`Fixture::config_toml`]): the complete fixture with
/// the installed release (`…/spira-releases/current`) rewritten to the staged one and
/// `/fixture/userhome` to this user's `$HOME`, then the batch's own keys set over it. The
/// container is its own (confined) instance whose workspaces root is the batch run directory,
/// so the containment check passes on the merits — never named `prod` to skip it
/// (law-never-disarm-a-check-to-proceed).
const CONFIGURE_SCRIPT: &str = r#"set -eu
sed -e "s#/fixture/userhome/spira/spira-releases/current#$SPIRA_RELEASE#g" -e "s#/fixture/userhome#$HOME#g" "$CONFIGURE_FIXTURE" > "$CONFIGURE_OUT.tmp"
set_key() { "$SPIRA_RELEASE/bin/spira-config" set "spira.$1" "$2" "$CONFIGURE_OUT.tmp" >/dev/null; }
set_key instance "$CONFIGURE_INSTANCE"
set_key workspaces "$CONFIGURE_RUN"
set_key prod "$CONFIGURE_PROD"
set_key runes_dir "$CONFIGURE_PROD/runes"
set_key ctrl "$CONFIGURE_RUN/control"
set_key bd "$(command -v bd)"
set_key run "$CONFIGURE_RUN"
set_key max_dwarves "$CONFIGURE_MAX_DWARVES"
set_key max_live_dwarves "$CONFIGURE_MAX_LIVE_DWARVES"
set_key loom_addr "$CONFIGURE_LOOM_ADDR"
set_key dolt_data "$CONFIGURE_DOLT_DATA"
set_key sccache_dav_addr ""
mv "$CONFIGURE_OUT.tmp" "$CONFIGURE_OUT"
"#;

/// Stage the tree under test as a release layout (DESIGN.md §5, sp-isom7): `$1` is the
/// release root (made afresh), `$2` the build's artifact directory, `$3` the tree; the rest are
/// the binaries `bin/` must hold. Every top-level entry of the tree is linked in beside `bin/`
/// (a release is `git archive` of its commit plus `bin/`); `target/` is not part of a release.
/// A binary the build did not produce is a refusal naming it, never a partial `bin/`.
/// `model-bin/` (sp-zf4q3), the only release directory an enforced dwarf's model may have on
/// PATH, is made by the tree under test's OWN `spira-config link-model-bin` — the very
/// `release_env::link_model_bin` that `release build` calls — never by a list compiled into
/// this script (sp-jq4wq): this script runs from the INSTALLED testenv, which may predate
/// the tree's list, and one that predated sp-zf4q3 staged no `model-bin/` at all. A tree whose
/// spira-config has no such subcommand (older than sp-jq4wq) answers with its top-level usage
/// and gets no `model-bin/`; any other failure is a refusal.
pub const STAGE_SCRIPT: &str = r#"set -eu
r="$1"; a="$2"; w="$3"; shift 3
rm -rf "$r"
mkdir -p "$r/bin"
for f in "$w"/*; do
    n="${f##*/}"
    case "$n" in bin|target) continue ;; esac
    ln -s "$f" "$r/$n"
done
for b in "$@"; do
    [ -x "$a/$b" ] || { echo "testenv: stage: $b was not built into $a" >&2; exit 1; }
    ln -s "$a/$b" "$r/bin/$b"
done
if [ -x "$r/bin/spira-config" ]; then
    if ! out="$("$r/bin/spira-config" link-model-bin "$r" 2>&1)"; then
        case "$out" in
            *"usage: spira-config <"*) ;;
            *) echo "testenv: stage: model-bin: $out" >&2; exit 1 ;;
        esac
    fi
fi
"#;

pub const BASELINE_SCRIPT: &str = ". /workspace/spira/testdb.sh && testdb_up batch_baseline && printf \"TESTDB_NAME=%s\\nTESTDB_DIR=%s\\nTESTDB_BASELINE=%s\\nTESTDB_BD=%s\\nTESTDB_BIN=%s\\nTESTDB_MODE=%s\\n\" \"$TESTDB_NAME\" \"$TESTDB_DIR\" \"${TESTDB_BASELINE:-}\" \"$TESTDB_BD\" \"${TESTDB_BIN:-}\" \"${TESTDB_MODE:-}\"";

/// A harness fault in the container tier, with the exit status it maps to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fault {
    /// rc 2: the container did not come up, or probe failed.
    Up(String),
    /// rc 3: configure / suspend / install failed.
    Install(String),
    /// rc 2: a setup phase was still running at the trial's setup cutoff (DESIGN.md D9).
    /// The phase word is the VERDICT reason's suffix (`deadline-<phase>`).
    Deadline(&'static str),
    /// rc 2: no container slot came free inside the queue bound; the trial judged nothing.
    Queue,
    /// rc 2: the container image is not built; a bounded trial never builds it.
    ImageNotReady,
}

impl Fault {
    pub fn rc(&self) -> i32 {
        match self {
            Fault::Up(_) | Fault::Deadline(_) | Fault::Queue | Fault::ImageNotReady => 2,
            Fault::Install(_) => 3,
        }
    }
    pub fn message(&self) -> &str {
        match self {
            Fault::Up(m) | Fault::Install(m) => m,
            Fault::Deadline(p) => p,
            Fault::Queue => "queue",
            Fault::ImageNotReady => "container image absent (IMAGE-ABSENT): build it with `testenv image` from the tree under test",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Liveness {
    Alive,
    Dead { detail: String },
}

/// The shared test-DB baseline, when it built completely.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TestDb {
    pub name: String,
    pub dir: String,
    pub baseline: String,
    pub bd: String,
    pub bin: String,
    pub mode: String,
}

impl TestDb {
    /// Parse testdb_up's `KEY=value` report; None unless NAME and BASELINE are both set.
    pub fn parse(out: &str) -> Option<TestDb> {
        let mut t = TestDb::default();
        for l in out.lines() {
            let Some((k, v)) = l.split_once('=') else {
                continue;
            };
            let v = v.to_string();
            match k {
                "TESTDB_NAME" => t.name = v,
                "TESTDB_DIR" => t.dir = v,
                "TESTDB_BASELINE" => t.baseline = v,
                "TESTDB_BD" => t.bd = v,
                "TESTDB_BIN" => t.bin = v,
                "TESTDB_MODE" => t.mode = v,
                _ => {}
            }
        }
        (!t.name.is_empty() && !t.baseline.is_empty()).then_some(t)
    }

    /// Shared: each suite copies the baseline (~26 ms). None: each runs bd init (~6 s).
    pub fn env(shared: Option<&TestDb>) -> Vec<(String, String)> {
        let kv = |k: &str, v: &str| (k.to_string(), v.to_string());
        match shared {
            Some(t) => vec![
                kv("TESTDB_SHARED", "1"),
                kv("TESTDB_NAME", &t.name),
                kv("TESTDB_DIR", &t.dir),
                kv("TESTDB_BASELINE", &t.baseline),
                kv("TESTDB_BD", &t.bd),
                kv("TESTDB_BIN", &t.bin),
                kv("TESTDB_MODE", &t.mode),
            ],
            None => vec![
                kv("TESTDB_SHARED", "0"),
                kv("TESTDB_NAME", ""),
                kv("TESTDB_DIR", ""),
            ],
        }
    }
}

/// The test database each suite's `testdb_up` builds (DESIGN-testdb.md §2.4, sp-34ru2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fixtures {
    /// The server template built: every suite gets a private server fixture from it, so a
    /// `bd` call never opens the store (the embedded per-call open is what cost 61 % of wall).
    Server,
    /// Fallback when the template did not build: copies of the embedded baseline.
    Shared(TestDb),
    /// Neither: each suite initialises its own embedded store.
    PerSuite,
}

impl Fixtures {
    /// The suite environment that selects this tier in `testdb.sh`'s `testdb_up`. A server
    /// fixture is made by `testenv testdb up`, found by name on the suite's PATH — the staged
    /// release's `bin/` — however the suite repoints `SPIRA_REPO`/`SPIRA_HOME`.
    pub fn env(&self) -> Vec<(String, String)> {
        match self {
            Fixtures::Server => {
                let mut env = TestDb::env(None);
                env.push(("SPIRA_TESTDB_MODE".into(), "server".into()));
                env.extend(testdb_root_env());
                env
            }
            Fixtures::Shared(t) => TestDb::env(Some(t)),
            Fixtures::PerSuite => TestDb::env(None),
        }
    }

    /// The word the batch log uses.
    pub fn describe(&self) -> String {
        match self {
            Fixtures::Server => "server (a private sql-server per suite)".into(),
            Fixtures::Shared(t) => format!(
                "shared baseline (mode: {}, name: {})",
                if t.mode.is_empty() { "?" } else { &t.mode },
                t.name
            ),
            Fixtures::PerSuite => "per-suite databases".into(),
        }
    }
}

/// podman's own pre-exec refusal: the `--user` account vanished from the container.
pub fn is_user_account_fault(output: &str) -> bool {
    match output.find("unable to find user") {
        Some(i) => output[i..].contains("passwd file"),
        None => false,
    }
}

pub fn df_summary(df: &str) -> String {
    let rows: Vec<String> = df
        .lines()
        .skip(1)
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            (f.len() >= 6).then(|| format!("{} {} free of {}", f[5], f[3], f[1]))
        })
        .collect();
    if rows.is_empty() {
        "unknown".into()
    } else {
        rows.join(", ")
    }
}

pub struct Session<'a> {
    pub rt: &'a dyn ContainerRuntime,
    pub name: String,
    pub instance: String,
    /// `/workspace/target/<profile-dir>` — the artifact under test, as the container sees it.
    pub artifacts: String,
    /// The tree under test staged as a release inside the container (`/tmp/spira-release-
    /// <instance>`): every exec's PATH is built from it, and nothing else (sp-isom7).
    pub release: String,
    /// The binaries the staged release's `bin/` holds: the workspace's binary targets.
    pub bins: Vec<String>,
    pub liveness_retries: u32,
    pub liveness_sleep: Duration,
    /// The trial's setup cutoff (`--deadline`, DESIGN.md D9): every setup exec and
    /// `testenv container` call carries it. None = unbounded, as before.
    pub setup_deadline: Option<Instant>,
    /// Seconds `up` may wait for a container slot before it is a queue fault, not a boot one.
    pub queue_bound: Option<u64>,
    /// A named volume to mount as the container's cargo target (`up --cargo-target-volume`).
    pub cargo_target_volume: Option<String>,
    /// The host's template cache ([`host_testdb_cache`]), bound read-only at
    /// [`CONTAINER_TESTDB_CACHE`] (`up --testdb-cache`). None = no cache: build every time.
    pub testdb_cache: Option<PathBuf>,
    /// The container may run containers of its own.
    pub nested_containers: bool,
    /// The cargo jobs the unit script is handed.
    pub unit_jobs: Option<u32>,
    /// The record of this container under an ordinary pass's home ([`spira_config::pass_fixtures`]).
    pub pass_record: Option<PathBuf>,
}

fn kv(k: &str, v: impl Into<String>) -> (String, String) {
    (k.to_string(), v.into())
}

impl<'a> Session<'a> {
    pub fn new(rt: &'a dyn ContainerRuntime, instance: &str, profile_dir: &str) -> Self {
        Session {
            rt,
            name: format!("spira-batch-{instance}"),
            instance: instance.to_string(),
            artifacts: format!("{WORKSPACE}/target/{profile_dir}"),
            release: format!("{}/spira-release-{instance}", system_paths::TMP),
            bins: Vec::new(),
            liveness_retries: 3,
            liveness_sleep: Duration::from_secs(3),
            setup_deadline: None,
            queue_bound: None,
            cargo_target_volume: None,
            testdb_cache: None,
            nested_containers: false,
            unit_jobs: None,
            pass_record: None,
        }
    }

    /// `/tmp/spira-batch-<instance>`: the batch's SPIRA_RUN inside the container.
    pub fn batch_run(&self) -> String {
        format!("{}/spira-batch-{}", system_paths::TMP, self.instance)
    }

    /// The launcher contract every exec that runs harness code carries (DESIGN.md §5): the
    /// staged release, and a PATH set outright from it — the same rule production's launchers
    /// follow, against a different release.
    pub fn release_env(&self) -> Vec<(String, String)> {
        vec![
            kv("SPIRA_RELEASE", &self.release),
            kv("SPIRA_TOML", self.config_toml()),
            kv("PATH", self.release_path()),
        ]
    }

    /// `<release>/bin:<release>/spira:<image PATH>`.
    pub fn release_path(&self) -> String {
        format!("{r}/bin:{r}/spira:{}", image_path(), r = self.release)
    }

    /// A program in the staged release, by the path an exec names it.
    fn in_release(&self, rel: &str) -> String {
        format!("{}/{rel}", self.release)
    }

    /// Stage the release layout ([`STAGE_SCRIPT`]); before configure, and whether or not the
    /// install runs, since every suite's PATH names it.
    pub fn stage_request(&self) -> ExecRequest {
        let mut argv: Vec<&str> = vec![
            "bash",
            "-c",
            STAGE_SCRIPT,
            "_",
            &self.release,
            &self.artifacts,
            WORKSPACE,
        ];
        argv.extend(self.bins.iter().map(String::as_str));
        self.setup_as_user(&argv, vec![kv("XDG_RUNTIME_DIR", USER_RUNTIME)])
    }

    fn user_env(&self) -> Vec<(String, String)> {
        vec![
            kv("XDG_RUNTIME_DIR", USER_RUNTIME),
            kv(
                "DBUS_SESSION_BUS_ADDRESS",
                format!("unix:path={USER_RUNTIME}/bus"),
            ),
            kv("CARGO_HOME", CONTAINER_CARGO),
            kv("CARGO_TARGET_DIR", CONTAINER_CARGO_TARGET),
            // The container has no sccache (sp-z61hj): a suite that drives a Spira build tool
            // in here builds uncached on purpose, never refused for the host's cache.
            kv(spira_config::build::CACHE_ENV, "off"),
        ]
    }

    fn as_user(&self, argv: &[&str], env: Vec<(String, String)>) -> ExecRequest {
        ExecRequest::new(&self.name, argv)
            .user(SPIRA_USER)
            .env(&env)
    }

    /// A setup exec: [`Session::as_user`] bounded by the setup cutoff (never a suite's).
    fn setup_as_user(&self, argv: &[&str], env: Vec<(String, String)>) -> ExecRequest {
        let mut r = self.as_user(argv, env);
        r.deadline = self.setup_deadline;
        r
    }

    /// `testenv container up --name <n> --checkout <worktree>`, then `probe`.
    pub fn up(&self, checkout: &Path) -> Result<(), Fault> {
        let mut args: Vec<String> = vec![
            "up".into(),
            "--name".into(),
            self.name.clone(),
            "--checkout".into(),
            checkout.display().to_string(),
        ];
        if let Some(b) = self.queue_bound {
            args.extend(["--queue-timeout".into(), b.to_string()]);
        }
        args.push("--no-build".into());
        if let Some(r) = &self.pass_record {
            args.extend([
                "--id-file".into(),
                spira_config::pass_fixtures::cid_file(r)
                    .display()
                    .to_string(),
            ]);
        }
        if let Some(v) = &self.cargo_target_volume {
            args.extend(["--cargo-target-volume".into(), v.clone()]);
        }
        if let Some(c) = &self.testdb_cache {
            args.extend(["--testdb-cache".into(), c.display().to_string()]);
        }
        if self.nested_containers {
            args.push("--nested-containers".into());
        }
        let up = self.rt.testenv(&args, self.setup_deadline);
        if up.rc == RC_DEADLINE {
            return Err(Fault::Deadline("up"));
        }
        if up.rc == RC_QUEUE {
            return Err(Fault::Queue);
        }
        if up.rc == crate::container::RC_IMAGE_NOT_READY {
            return Err(Fault::ImageNotReady);
        }
        if !up.ok() {
            return Err(Fault::Up(format!(
                "container {} did not come up",
                self.name
            )));
        }
        self.probe()
    }

    /// `testenv container probe`: user systemd reachable in the container.
    pub fn probe(&self) -> Result<(), Fault> {
        let probe = self.rt.testenv(
            &["probe".into(), "--name".into(), self.name.clone()],
            self.setup_deadline,
        );
        if probe.rc == RC_DEADLINE {
            return Err(Fault::Deadline("up"));
        }
        if !probe.ok() {
            return Err(Fault::Up(format!(
                "probe failed — user systemd not available in {}",
                self.name
            )));
        }
        Ok(())
    }

    /// The container's one source of config: the tree's complete fixture with every
    /// `/fixture/userhome` path moved under the container user's own home, then this batch's own
    /// values declared over it ([`CONFIGURE_SCRIPT`]). Every later step and suite names it
    /// through `SPIRA_TOML` ([`Self::release_env`]); nothing is derived or defaulted.
    pub fn config_toml(&self) -> String {
        format!("{}/spira-batch-{}.toml", system_paths::TMP, self.instance)
    }

    pub fn configure_request(&self) -> ExecRequest {
        let mut env = self.user_env();
        env.extend([
            kv("CONFIGURE_OUT", self.config_toml()),
            kv(
                "CONFIGURE_FIXTURE",
                format!("{WORKSPACE}/spira/testlib/complete.toml"),
            ),
            kv("CONFIGURE_INSTANCE", &self.instance),
            kv("CONFIGURE_PROD", self.in_release("spira")),
            kv("CONFIGURE_RUN", self.batch_run()),
            kv("CONFIGURE_MAX_DWARVES", "1"),
            kv("CONFIGURE_MAX_LIVE_DWARVES", "1"),
            kv("CONFIGURE_LOOM_ADDR", "127.0.0.1:7300"),
            kv("CONFIGURE_DOLT_DATA", ""),
        ]);
        env.extend(self.release_env());
        self.setup_as_user(&["bash", "-c", CONFIGURE_SCRIPT], env)
    }

    pub fn suspend_request(&self, unit: &str, reason: &str) -> ExecRequest {
        let mut env = vec![
            kv("XDG_RUNTIME_DIR", USER_RUNTIME),
            kv("SPIRA_RUN", self.batch_run()),
            // sp-bp249 follow-up: an explicit SPIRA_RUN now also needs a real config
            // registry in-process (the containment check), so ctrl can no longer infer its
            // home from its own exe's location alone — `bin/ctrl` here is a symlink into
            // `self.artifacts`, outside the staged release tree entirely, so `current_exe`'s
            // ancestor-walk finds no `spira/lib.sh` nearby and comes back empty. Named
            // explicitly, matching the staged layout ([`Self::in_release`]), so this setup
            // step never depends on that inference succeeding.
            kv("SPIRA_HOME", self.in_release("spira")),
        ];
        env.extend(self.release_env());
        // ctrl.sh is the `ctrl` binary now (sp-6onps): a native executable under bin/, not
        // a bash script under spira/. Launched through bash -c 'exec "$0" "$@"' rather than
        // a bare exec of the ELF directly — every other setup step (stage, configure,
        // install) runs this way, through bash, and this one seam is not the place to find
        // out whether a direct podman-exec of a freshly built binary needs something a
        // shell launch already provides for the others. Args travel as bash's own "$0"/"$@",
        // never interpolated into the script text.
        let ctrl = self.in_release("bin/ctrl");
        self.setup_as_user(
            &[
                "bash",
                "-c",
                "exec \"$0\" \"$@\"",
                &ctrl,
                "suspend",
                unit,
                "--reason",
                reason,
                "--owner",
                "sp-fud1",
                "--force",
            ],
            env,
        )
    }

    pub fn install_request(&self) -> ExecRequest {
        let mut env = self.user_env();
        env.extend([
            kv("SPIRA_PROD", self.in_release("spira")),
            kv("SPIRA_INSTALL_FORCE", "1"),
            kv("SPIRA_RUN", self.batch_run()),
            // A fixture builds no lifecycle store, so units-install warns, not faults, when
            // the units that serve or open it never reach active.
            kv("SPIRA_IN_TESTENV", "1"),
        ]);
        env.extend(self.release_env());
        // sp-31dm0: systemd/install.sh is retired; the per-instance unit installer is the
        // compiled units-install binary in the release's own bin/ now, run directly (no
        // `bash` wrapper).
        let install = self.in_release("bin/units-install");
        self.setup_as_user(&[&install, &self.instance], env)
    }

    /// The setup's steps, in order (sp-t26yx, DESIGN.md §11.4): stage; from
    /// [`Provision::Configure`] up, configure; at [`Provision::Install`], suspend the
    /// Rust-backed units the container cannot run ([`SUSPENDED_UNITS`]) and install; one
    /// `command -v` per distinct requirement token (`testenv` is testenv's own and never
    /// checked); the testdb template. Each step is exactly the request that used to be its
    /// own `podman exec`.
    pub fn setup_steps<'t>(
        &self,
        provision: Provision,
        tokens: impl IntoIterator<Item = &'t str>,
    ) -> Vec<plan::Step> {
        let step = |name: String, phase: &str, req: ExecRequest, must: bool| plan::Step {
            name,
            phase: phase.into(),
            argv: req.argv,
            env: req.env,
            must,
        };
        let mut steps = vec![step("stage".into(), "install", self.stage_request(), true)];
        if provision >= Provision::Configure {
            steps.push(step(
                "configure".into(),
                "install",
                self.configure_request(),
                true,
            ));
        }
        if provision == Provision::Install {
            for (unit, reason) in SUSPENDED_UNITS {
                steps.push(step(
                    format!("suspend:{unit}"),
                    "install",
                    self.suspend_request(unit, reason),
                    true,
                ));
            }
            steps.push(step(
                "install".into(),
                "install",
                self.install_request(),
                true,
            ));
        }
        let mut seen = BTreeSet::new();
        for t in tokens {
            if t.is_empty() || t == "testenv" || !seen.insert(t.to_string()) {
                continue;
            }
            steps.push(step(
                format!("requires:{t}"),
                "requirements",
                self.requirement_request(t),
                false,
            ));
        }
        steps.push(step(
            "template".into(),
            "testdb",
            self.testdb_template_request(),
            false,
        ));
        steps
    }

    /// `command -v <token>` as the suite user, on the staged release's PATH.
    pub fn requirement_request(&self, token: &str) -> ExecRequest {
        let mut env = vec![kv("XDG_RUNTIME_DIR", USER_RUNTIME)];
        env.extend(self.release_env());
        self.setup_as_user(
            &[
                "bash",
                "-c",
                "command -v \"$1\" >/dev/null 2>&1",
                "_",
                token,
            ],
            env,
        )
    }

    /// Run the whole setup ([`Session::setup_steps`]) in ONE `podman exec` of `runner` (the
    /// container's path to [`plan::RUNNER_REL`]), bounded by the setup cutoff, and read it
    /// back. A failing stage/configure/suspend/install step is the same harness fault its own
    /// exec was; a requirement that fails is unmet (a SKIP-REQ), never a fault; the template
    /// is reported, not judged. An exec killed at the cutoff is `Fault::Deadline` naming the
    /// phase of the step it was in — never "unmet", never a template failure.
    pub fn setup<'t>(
        &self,
        runner: &str,
        provision: Provision,
        tokens: impl IntoIterator<Item = &'t str>,
        log: &dyn Fn(&str),
    ) -> Result<Setup, SetupFault> {
        let plan = plan::Plan {
            nonce: plan::nonce(),
            steps: self.setup_steps(provision, tokens),
        };
        let json = serde_json::to_string(&plan).unwrap_or_default();
        let mut req =
            ExecRequest::new(&self.name, &[runner, plan::PLAN_ARG, &json]).user(SPIRA_USER);
        req.deadline = self.setup_deadline;
        let t0 = Instant::now();
        let out = self.rt.exec(&req);
        let wall = t0.elapsed().as_secs_f64();
        let parsed = plan::parse(&plan, &out.output);
        let fault = |fault: Fault, reason: &'static str| SetupFault { fault, reason };
        for r in &parsed.results {
            let must = plan.steps.iter().any(|s| s.name == r.name && s.must);
            if !must || r.rc == 0 {
                continue;
            }
            if r.rc == RC_DEADLINE {
                break;
            }
            return Err(match r.name.as_str() {
                "stage" => {
                    log(&format!(
                        "stage rc={} output tail:\n{}",
                        r.rc,
                        tail(&r.output, 40)
                    ));
                    fault(
                        Fault::Install(format!(
                            "staging the release layout at {} failed — harness fault",
                            self.release
                        )),
                        "stage",
                    )
                }
                "configure" => {
                    log(&format!(
                        "configure rc={} output tail:\n{}",
                        r.rc,
                        tail(&r.output, 40)
                    ));
                    fault(
                        Fault::Install("configure failed — harness fault".into()),
                        "install",
                    )
                }
                "install" => {
                    log(&format!(
                        "install rc={} output tail:\n{}",
                        r.rc,
                        tail(&r.output, 40)
                    ));
                    fault(
                        Fault::Install("install failed — harness fault".into()),
                        "install",
                    )
                }
                other => {
                    // The other three branches dump their step's own output tail before
                    // faulting; this one (every "suspend:<unit>" step) did not, which is
                    // why sp-6onps's "ctrl suspend failed" fault carried no evidence at
                    // all — this was the one branch that left an operator guessing.
                    log(&format!(
                        "{other} rc={} output tail:\n{}",
                        r.rc,
                        tail(&r.output, 40)
                    ));
                    fault(
                        Fault::Install(format!(
                            "ctrl suspend failed for {} — harness fault",
                            other.strip_prefix("suspend:").unwrap_or(other)
                        )),
                        "install",
                    )
                }
            });
        }
        if out.rc == RC_DEADLINE {
            // The step it was in: the one that began and never ended, else the first with no
            // result (the exec was cut before the runner said anything).
            let name = parsed.unfinished.clone().or_else(|| {
                plan.steps
                    .iter()
                    .find(|s| !parsed.results.iter().any(|r| r.name == s.name))
                    .map(|s| s.name.clone())
            });
            let phase = name
                .and_then(|n| plan.steps.iter().find(|s| s.name == n))
                .map(|s| s.phase.as_str())
                .unwrap_or("install");
            return Err(fault(Fault::Deadline(static_phase(phase)), "deadline"));
        }
        if parsed.results.len() != plan.steps.len() {
            log(&format!(
                "setup runner rc={} returned {} of {} steps — output tail:\n{}",
                out.rc,
                parsed.results.len(),
                plan.steps.len(),
                out.tail(20)
            ));
            return Err(fault(
                Fault::Install(format!(
                    "the setup runner {runner} did not complete in {} — harness fault",
                    self.name
                )),
                "stage",
            ));
        }
        let mut phase_secs: Vec<(&'static str, f64)> = Vec::new();
        for r in &parsed.results {
            let p = static_phase(&r.phase);
            let secs = r.ms as f64 / 1000.0;
            match phase_secs.iter_mut().find(|(n, _)| *n == p) {
                Some((_, s)) => *s += secs,
                None => phase_secs.push((p, secs)),
            }
        }
        let inside: f64 = phase_secs.iter().map(|(_, s)| s).sum();
        log(&format!(
            "staged the tree under test as a release at {} ({} binaries); PATH={}",
            self.release,
            self.bins.len(),
            self.release_path()
        ));
        match provision {
            Provision::Stage => {}
            Provision::Configure => log(&format!(
                "configured instance {} inside {}; no install and no unit suspended — no selected suite declares `# requires: testenv`",
                self.instance, self.name
            )),
            Provision::Install => log(&format!(
                "configured, suspended the Rust-backed units ({}) and installed instance {} inside {}",
                SUSPENDED_UNITS.map(|(u, _)| u).join(", "),
                self.instance,
                self.name
            )),
        }
        log(&format!(
            "setup in one exec: {wall:.1}s wall, {inside:.1}s in the container ({}) — podman exec overhead {:.1}s",
            parsed
                .results
                .iter()
                .map(|r| format!("{} {:.1}s", r.name, r.ms as f64 / 1000.0))
                .collect::<Vec<_>>()
                .join(", "),
            (wall - inside).max(0.0)
        ));
        let unmet = parsed
            .results
            .iter()
            .filter(|r| r.phase == "requirements" && r.rc != 0)
            .filter_map(|r| r.name.strip_prefix("requires:").map(str::to_string))
            .collect();
        let template = parsed
            .results
            .iter()
            .find(|r| r.name == "template")
            .map(|r| ExecOutcome {
                rc: r.rc,
                output: r.output.clone(),
            })
            .unwrap_or_default();
        let template_ms = parsed
            .results
            .iter()
            .find(|r| r.name == "template")
            .map(|r| r.ms)
            .unwrap_or(0);
        Ok(Setup {
            unmet,
            template,
            template_ms,
            phase_secs,
            wall_secs: wall,
        })
    }

    pub fn baseline_request(&self) -> ExecRequest {
        let mut env = vec![kv("XDG_RUNTIME_DIR", USER_RUNTIME)];
        env.extend(self.release_env());
        self.setup_as_user(&["bash", "-c", BASELINE_SCRIPT], env)
    }

    /// `testenv testdb template` with the artifact under test: the server-mode template is
    /// built once here, so no server-mode suite waits on it (DESIGN-testdb.md §2.1).
    pub fn testdb_template_request(&self) -> ExecRequest {
        let mut env = vec![kv("XDG_RUNTIME_DIR", USER_RUNTIME)];
        env.extend(self.release_env());
        env.extend(testdb_root_env());
        // In the environment, not argv: the binary is the tree under test's, and one from
        // before the cache rejects an unknown flag but ignores an unknown variable.
        if self.testdb_cache.is_some() {
            env.push(kv(TESTDB_TEMPLATE_CACHE_ENV, CONTAINER_TESTDB_CACHE));
        }
        let exe = self.in_release("bin/testenv");
        self.setup_as_user(
            &[&exe, "testdb", "template", "--bd", "bd", "--dolt", "dolt"],
            env,
        )
    }

    /// The store is only ever a speed-up, so its copy is bounded on its own even when the
    /// batch has no setup cutoff: a podman call can take minutes under load (DESIGN.md D12).
    fn store_deadline(&self, now: Instant) -> Instant {
        let cap = now + TEMPLATE_STORE_TIMEOUT;
        self.setup_deadline.map_or(cap, |d| d.min(cap))
    }

    /// After setup: a template the step built is copied out of the container into the host
    /// cache, so the next batch with the same key copies it instead of building; one it
    /// copied from the cache is marked used. The line to log, when there is a cache.
    pub fn keep_template(&self, template: &ExecOutcome) -> Option<String> {
        let cache = self.testdb_cache.as_ref()?;
        let r = crate::testdb::TemplateReport::parse(&template.output).filter(|_| template.ok())?;
        Some(match r.origin {
            crate::testdb::Origin::Root => return None,
            crate::testdb::Origin::Cache => {
                crate::testdb::touch_template(cache, &r.key);
                format!(
                    "testdb template {} copied from the host cache {} — no build",
                    r.key,
                    cache.display()
                )
            }
            crate::testdb::Origin::Built => match crate::testdb::cache_template(
                cache,
                &r.key,
                crate::testdb::TEMPLATE_CACHE_KEYS,
                |dst| {
                    self.rt.copy_out(
                        &self.name,
                        &r.path,
                        dst,
                        Some(self.store_deadline(Instant::now())),
                    )
                },
            ) {
                Ok(gone) if gone.is_empty() => {
                    format!(
                        "testdb template {} built and stored in the host cache {}",
                        r.key,
                        cache.display()
                    )
                }
                Ok(gone) => format!(
                    "testdb template {} built and stored in the host cache {} (evicted {})",
                    r.key,
                    cache.display(),
                    gone.join(", ")
                ),
                Err(e) => format!(
                    "testdb template {} built; storing it in the host cache failed: {e}",
                    r.key
                ),
            },
        })
    }

    /// Build the shared baseline once; None falls back to per-suite databases.
    pub fn baseline(&self) -> (Option<TestDb>, ExecOutcome) {
        let out = self.rt.exec(&self.baseline_request());
        let db = if out.ok() {
            TestDb::parse(&out.output)
        } else {
            None
        };
        (db, out)
    }

    /// Per-suite SPIRA_RUN in parallel mode (`n` is the 1-based launch index).
    pub fn suite_run(&self, n: usize) -> String {
        format!("{}/spira-batch-{}-{n}", system_paths::TMP, self.instance)
    }

    pub fn suite_home(&self, n: usize) -> String {
        format!("{}/home", self.suite_run(n))
    }

    /// The bd call log a suite's run leaves (read into bd_calls/bd_ms).
    pub fn bd_log(&self, mode: Mode, n: usize, suite: &str) -> String {
        match mode {
            Mode::Serial => format!("{}/bd/{suite}.log", self.batch_run()),
            Mode::Parallel => format!("{}/bd-calls.log", self.suite_run(n)),
        }
    }

    pub fn bd_timing_dir(&self) -> String {
        format!("{}/bd-timing-{}", system_paths::TMP, self.instance)
    }

    pub fn suite_request(
        &self,
        mode: Mode,
        n: usize,
        suite: &str,
        fixtures: &Fixtures,
    ) -> ExecRequest {
        let mut env = Vec::new();
        if mode == Mode::Parallel {
            env.push(kv("HOME", self.suite_home(n)));
        }
        env.extend(self.user_env());
        env.push(kv("SPIRA_IN_TESTENV", "1"));
        env.extend(self.release_env());
        env.extend(fixtures.env());
        env.push(kv("TMUX", ""));
        env.push(kv("SPIRA_PATH", IMAGE_TOOL_PATH));
        env.push(kv("SPIRA_BD_LOG", self.bd_log(mode, n, suite)));
        match mode {
            Mode::Parallel => {
                env.push(kv("SPIRA_INSTANCE", format!("{}-{n}", self.instance)));
                env.push(kv("SPIRA_RUN", self.suite_run(n)));
            }
            Mode::Serial => env.push(kv("SPIRA_RUN", self.batch_run())),
        }
        env.push(kv(
            "SPIRA_BD_TIMING_LOG",
            format!("{}/{suite}.log", self.bd_timing_dir()),
        ));
        if let Some(jobs) = self.unit_jobs.filter(|_| suite == crate::unit::SCRIPT) {
            env.push(kv(spira_config::shares::JOBS_ENV, jobs.to_string()));
        }
        let path = format!("{WORKSPACE}/spira/{suite}");
        self.as_user(&["bash", &path], env)
    }

    /// The private HOME a parallel suite gets, created before it starts. The bd meter
    /// (bdmeter.rs) makes it and links itself in as the suite's `bd`, so `bd_ms` is measured;
    /// an artifact set without the meter falls back to the bare directory, unmetered.
    pub fn make_home(&self, n: usize) {
        let home = self.suite_home(n);
        let meter = self.in_release("bin/bd-meter");
        let installed = self
            .rt
            .exec(&ExecRequest::new(&self.name, &[&meter, "--install", &home]).user(SPIRA_USER))
            .ok();
        if !installed {
            let dir = format!("{home}/.config/systemd/user");
            let _ = self
                .rt
                .exec(&ExecRequest::new(&self.name, &["mkdir", "-p", &dir]).user(SPIRA_USER));
        }
    }

    /// Contents of a file inside the container, or empty.
    pub fn read_file(&self, path: &str) -> String {
        let out = self
            .rt
            .exec(&self.as_user(&["cat", path], vec![kv("XDG_RUNTIME_DIR", USER_RUNTIME)]));
        if out.ok() {
            out.output
        } else {
            String::new()
        }
    }

    /// `df` of the filesystems suites write to, one line each, for naming the full one.
    pub fn free_space(&self) -> String {
        let out = self.rt.exec(&self.as_user(
            &["df", "-P", "-h", WORKSPACE, system_paths::TMP],
            vec![kv("XDG_RUNTIME_DIR", USER_RUNTIME)],
        ));
        df_summary(&out.output)
    }

    /// The contents of each of `paths` inside the container, in order, in one exec; a file
    /// that is missing, or an exec that fails, reads as empty.
    pub fn read_files(&self, paths: &[String]) -> Vec<String> {
        if paths.is_empty() {
            return Vec::new();
        }
        let mut argv: Vec<&str> = vec![
            "bash",
            "-c",
            "for f in \"$@\"; do cat -- \"$f\" 2>/dev/null; printf '\\n%s\\n' '@@END@@'; done",
            "_",
        ];
        argv.extend(paths.iter().map(String::as_str));
        let out = self
            .rt
            .exec(&self.as_user(&argv, vec![kv("XDG_RUNTIME_DIR", USER_RUNTIME)]));
        let mut logs: Vec<String> = if out.ok() {
            out.output
                .split("\n@@END@@\n")
                .map(str::to_string)
                .collect()
        } else {
            Vec::new()
        };
        logs.resize(paths.len(), String::new());
        logs
    }

    /// A single failed or empty inspect is transient; only a definitive `false`, or
    /// `liveness_retries` non-true answers in a row, is death. A failed lookup says so.
    ///
    /// The detail names the container (sp-2zu0t: a harness-fault line that only says
    /// `ExitCode=… OOMKilled=…` cannot be correlated to any container after the fact — the
    /// container is already removed by the time anyone reads the gate's output) and, when
    /// every attempt came back as a failed/empty lookup rather than a definitive `false`,
    /// says so explicitly instead of asserting `ExitCode`/`OOMKilled` values that were never
    /// actually read: under podman control-plane contention (DESIGN.md §11.4) `podman
    /// inspect` itself can time out or error, which is evidence the *lookup* is unreliable,
    /// not evidence the container died.
    pub fn liveness(&self) -> Liveness {
        let mut n = 0;
        let mut confirmed_dead = false;
        loop {
            match self.rt.inspect(&self.name, "{{.State.Running}}").as_deref() {
                Some("true") => return Liveness::Alive,
                Some("false") => {
                    confirmed_dead = true;
                    break;
                }
                _ => {
                    n += 1;
                    if n >= self.liveness_retries {
                        break;
                    }
                    std::thread::sleep(self.liveness_sleep);
                }
            }
        }
        let name = &self.name;
        if !confirmed_dead {
            // Every inspect attempt failed or was empty: the container's actual state was
            // never read. ExitCode/OOMKilled would be fabricated confidence, so the detail
            // says exactly what happened instead of printing stale-looking fault fields.
            return Liveness::Dead {
                detail: format!(
                    "container={name} state unknown — {n} consecutive `podman inspect` \
                     lookups failed or returned no answer (never saw Running=false)"
                ),
            };
        }
        let exit = self
            .rt
            .inspect(&self.name, "{{.State.ExitCode}}")
            .unwrap_or_else(|| "inspect-failed".into());
        let oom = self
            .rt
            .inspect(&self.name, "{{.State.OOMKilled}}")
            .unwrap_or_else(|| "inspect-failed".into());
        Liveness::Dead {
            detail: format!("container={name} ExitCode={exit} OOMKilled={oom}"),
        }
    }

    /// Peak memory of the container's cgroup in MiB, if readable.
    pub fn cgroup_peak_mib(&self) -> Option<u64> {
        let cg = self.rt.inspect(&self.name, "{{.State.CgroupPath}}")?;
        let p = format!(
            "{}/{}/memory.peak",
            system_paths::SYS_FS_CGROUP,
            cg.trim_start_matches('/')
        );
        let bytes: u64 = std::fs::read_to_string(p).ok()?.trim().parse().ok()?;
        (bytes > 0).then_some(bytes / 1_048_576)
    }

    /// `peak tasks N of LIMIT` from the container cgroup's `pids.peak` and `pids.max`, if the
    /// kernel exposes them.
    pub fn pids_peak_line(&self) -> Option<String> {
        let cg = self.rt.inspect(&self.name, "{{.State.CgroupPath}}")?;
        let dir = format!(
            "{}/{}",
            system_paths::SYS_FS_CGROUP,
            cg.trim_start_matches('/')
        );
        let read = |f: &str| std::fs::read_to_string(format!("{dir}/{f}")).ok();
        pids_peak_line(&read("pids.peak")?, &read("pids.max")?)
    }

    /// Remove the container inline, with no stop grace: the fallback when it cannot be
    /// renamed out of the way for [`Session::down_detached`].
    pub fn down(&self) -> ExecOutcome {
        self.rt.testenv(
            &[
                "down".into(),
                "--name".into(),
                self.name.clone(),
                "--volumes".into(),
                "--no-grace".into(),
            ],
            None,
        )
    }

    /// Removes the container. Detached only for a run that settled its own verdict and was not
    /// cancelled: a fault's verdict must mean nothing of the run is still running.
    pub fn teardown(&self, settled: bool) -> Teardown {
        if settled && !crate::runtime::cancelled() {
            if let Some(reap) = self.down_detached() {
                return Teardown::Detached(reap);
            }
        }
        if !self.down().ok() || self.rt.exists(&self.name) {
            self.rt.purge(&self.name);
        }
        if self.rt.exists(&self.name) {
            Teardown::Survived
        } else {
            Teardown::Removed
        }
    }

    /// Teardown off the run's critical path (sp-ikh6qw): rename the container to
    /// [`reap_name`], which frees its name for the next run of the same key at once, then
    /// remove it with `rm -f -t 0` in a detached `testenv container down` this run never
    /// waits on. The reap name keeps the orphan prefix and has no owner file, so the orphan
    /// sweep removes it if the detached removal fails. The reap name on success; None when
    /// the rename failed and nothing was spawned.
    pub fn down_detached(&self) -> Option<String> {
        let reap = reap_name(&self.name);
        if !self.rt.rename(&self.name, &reap) {
            return None;
        }
        self.rt.testenv_detached(&[
            "down".into(),
            "--name".into(),
            reap.clone(),
            "--volumes-of".into(),
            self.name.clone(),
            "--no-grace".into(),
        ]);
        Some(reap)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Teardown {
    /// Renamed to this and removed by a detached `down`.
    Detached(String),
    Removed,
    Survived,
}

/// The name a torn-down container is renamed to before its detached removal (sp-ikh6qw):
/// `name` itself as the prefix, so it stays inside the orphan sweep's prefix, and this pid,
/// so it is never the name of the next run's container.
pub fn reap_name(name: &str) -> String {
    format!("{name}-reap-{}", std::process::id())
}

/// The name a container's cargo volumes carry: its original name, before any [`reap_name`].
/// A sweep that removes a reaped container must remove these, not `<reap name>-cargo-*`.
pub fn volume_base(name: &str) -> &str {
    match name.rsplit_once("-reap-") {
        Some((base, pid)) if !pid.is_empty() && pid.bytes().all(|b| b.is_ascii_digit()) => base,
        _ => name,
    }
}

#[cfg(test)]
pub mod fake {
    //! A scripted container runtime: records every call; answers exec by the first rule
    //! whose predicate matches the request.
    use super::*;
    use std::sync::Mutex;

    type RunOnceHook = Box<dyn Fn(&crate::runtime::RunRequest) + Send + Sync>;
    type TestenvHook = Box<dyn Fn(&[String]) + Send + Sync>;
    type Answer = std::sync::Arc<dyn Fn(&ExecRequest) -> ExecOutcome + Send + Sync>;
    type Rule = (Box<dyn Fn(&ExecRequest) -> bool + Send + Sync>, Answer);

    #[derive(Default)]
    pub struct FakeRuntime {
        pub execs: Mutex<Vec<ExecRequest>>,
        pub testenv_calls: Mutex<Vec<Vec<String>>>,
        /// Called with the arguments of each `testenv container` call as it is made.
        pub on_testenv: Mutex<Option<TestenvHook>>,
        pub purged: Mutex<Vec<String>>,
        rules: Mutex<Vec<Rule>>,
        pub running: Mutex<Vec<Option<String>>>,
        pub testenv_rc: Mutex<std::collections::HashMap<String, i32>>,
        /// Shared, so a held detached removal can finish on a thread of its own.
        pub containers: std::sync::Arc<Mutex<Vec<String>>>,
        /// While set, the daemon answers for no ID: nothing is confirmed gone.
        pub daemon_silent: Mutex<bool>,
        /// While set, `inspect` gives no ID.
        pub no_ids: Mutex<bool>,
        pub inspect_extra: Mutex<std::collections::HashMap<String, String>>,
        /// What `container inspect` describes a container as, by name; unset is its name alone.
        pub described: Mutex<std::collections::HashMap<String, serde_json::Value>>,
        /// Names `purge` leaves standing.
        pub stuck: Mutex<Vec<String>>,
        /// What a listing fails with; unset lists.
        pub listing_fails: Mutex<Option<String>>,
        /// `testenv container` subcommand → how long it takes (for the setup-cutoff tests).
        pub testenv_delay: Mutex<std::collections::HashMap<String, Duration>>,
        /// Plan execs seen ([`crate::plan`]): what really crosses podman, once per setup.
        pub plans: Mutex<usize>,
        /// Answer plan execs with this instead of running their steps (a broken runner).
        pub plan_answer: Mutex<Option<ExecOutcome>>,
        /// Foreign-repository tiers run (`run_once`), and the rc each tier name answers.
        pub once_calls: Mutex<Vec<crate::runtime::RunRequest>>,
        /// What the offline profile's check refuses with; None = fit.
        pub offline_refusal: Mutex<Option<String>>,
        /// Called with each `run_once` request as the container starts.
        pub on_run_once: Mutex<Option<RunOnceHook>>,
        pub once_rc: Mutex<std::collections::HashMap<String, i32>>,
        /// Tiers that run until the run is cancelled, then answer the cancelled rc.
        pub once_hang: Mutex<std::collections::HashSet<String>>,
        /// What a cap tripping inside each `run_once`, `purge` and exec with an output file
        /// would have reported.
        pub cut_here: Mutex<Vec<(String, Vec<String>)>>,
        /// `(from, to)` of every rename; a rename fails while `rename_fails` is set.
        pub renames: Mutex<Vec<(String, String)>>,
        pub rename_fails: Mutex<bool>,
        /// The detached calls ([`ContainerRuntime::testenv_detached`]), also in `testenv_calls`.
        pub detached: Mutex<Vec<Vec<String>>>,
        /// While set, a detached `down` runs on a thread of its own that waits for this
        /// signal (or 10 s) before it removes the container: a removal still in flight.
        pub detached_hold: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
        /// The threads of held detached removals, to join on.
        pub detached_threads: Mutex<Vec<std::thread::JoinHandle<()>>>,
        /// A detached `down` that fails: the container survives it.
        pub detached_fails: Mutex<bool>,
        /// `copy_out` calls (container, path) seen; each copies `<container_fs>/<path>`.
        pub copies: Mutex<Vec<(String, String)>>,
        /// The host directory standing in for the container's filesystem; None = cp fails.
        pub container_fs: Mutex<Option<PathBuf>>,
        /// The daemon the runtime reports; None = podman.
        pub backend: Mutex<Option<spira_config::container_backend::Backend>>,
    }

    impl FakeRuntime {
        pub fn new() -> Self {
            Self::default()
        }
        pub fn on(
            &self,
            pred: impl Fn(&ExecRequest) -> bool + Send + Sync + 'static,
            ans: impl Fn(&ExecRequest) -> ExecOutcome + Send + Sync + 'static,
        ) {
            self.rules
                .lock()
                .unwrap()
                .push((Box::new(pred), std::sync::Arc::new(ans)));
        }
        /// Answer a suite script (`bash /workspace/spira/<suite>`) with rc and output.
        pub fn suite(&self, suite: &str, rc: i32, output: &str) {
            let out = output.to_string();
            self.on_suite(suite, move |_| ExecOutcome {
                rc,
                output: out.clone(),
            });
        }
        /// Answer a suite script with whatever `ans` does.
        pub fn on_suite(
            &self,
            suite: &str,
            ans: impl Fn(&ExecRequest) -> ExecOutcome + Send + Sync + 'static,
        ) {
            let path = format!("{WORKSPACE}/spira/{suite}");
            self.on(
                move |r| r.argv.get(1).map(String::as_str) == Some(path.as_str()),
                ans,
            );
        }
        /// Successive answers to `{{.State.Running}}`; when exhausted, "true".
        pub fn running_answers(&self, answers: &[Option<&str>]) {
            *self.running.lock().unwrap() = answers.iter().map(|a| a.map(str::to_string)).collect();
        }
        pub fn exec_argv(&self) -> Vec<Vec<String>> {
            self.execs
                .lock()
                .unwrap()
                .iter()
                .map(|r| r.argv.clone())
                .collect()
        }
        pub fn suite_execs(&self) -> Vec<ExecRequest> {
            self.execs
                .lock()
                .unwrap()
                .iter()
                .filter(|r| {
                    r.argv
                        .get(1)
                        .is_some_and(|a| a.starts_with(&format!("{WORKSPACE}/spira/test-")))
                })
                .cloned()
                .collect()
        }
    }

    impl FakeRuntime {
        /// One exec, recorded and answered by the first matching rule.
        pub fn exec_one(&self, req: &ExecRequest) -> ExecOutcome {
            self.execs.lock().unwrap().push(req.clone());
            // The answer runs outside the lock, so concurrent execs really overlap.
            let ans = {
                let rules = self.rules.lock().unwrap();
                rules.iter().find(|(p, _)| p(req)).map(|(_, a)| a.clone())
            };
            let out = ans.map(|a| a(req)).unwrap_or_default();
            if let Some(p) = &req.output {
                let _ = std::fs::write(p, &out.output);
                self.note_cut();
            }
            out
        }

        /// A plan exec (`<runner> plan <json>`, [`crate::plan`]) is answered the way the real
        /// runner answers it: each step becomes the exec it used to be (recorded and answered
        /// by the rules), framed; a step answered with `RC_DEADLINE` is the one the cutoff
        /// killed (begun, never ended), and a failing `must` step ends the plan.
        fn exec_plan(&self, req: &ExecRequest) -> Option<ExecOutcome> {
            if req.argv.get(1).map(String::as_str) != Some(crate::plan::PLAN_ARG)
                || !req.argv[0].ends_with(crate::plan::RUNNER_REL)
            {
                return None;
            }
            let plan: crate::plan::Plan = serde_json::from_str(req.argv.get(2)?).ok()?;
            *self.plans.lock().unwrap() += 1;
            if let Some(a) = self.plan_answer.lock().unwrap().clone() {
                return Some(a);
            }
            let mut out = String::new();
            for step in &plan.steps {
                out.push_str(&crate::plan::frame_begin(&plan.nonce, &step.name));
                let mut sr = ExecRequest::new(&req.container, &[]);
                sr.argv = step.argv.clone();
                sr.env = step.env.clone();
                sr.user = req.user.clone();
                sr.deadline = req.deadline;
                let o = self.exec_one(&sr);
                if o.rc == RC_DEADLINE {
                    return Some(ExecOutcome {
                        rc: RC_DEADLINE,
                        output: out,
                    });
                }
                out.push_str(&crate::plan::frame_end(
                    &plan.nonce,
                    &step.name,
                    o.rc,
                    0,
                    &o.output,
                ));
                if step.must && o.rc != 0 {
                    return Some(ExecOutcome {
                        rc: o.rc,
                        output: out,
                    });
                }
            }
            Some(ExecOutcome { rc: 0, output: out })
        }
    }

    impl FakeRuntime {
        fn note_cut(&self) {
            let what = crate::cap::describe();
            let report = crate::cap::trip_report(&what, 1, "test");
            self.cut_here.lock().unwrap().push((what, report));
        }
    }

    /// A tier host that provides nothing: a tier with `needs` is a fault on it.
    pub struct NoHost;
    pub static NO_HOST: NoHost = NoHost;

    impl crate::tierhost::TierHost for NoHost {
        fn missing(&self, needs: &[String]) -> Vec<(String, String)> {
            needs
                .iter()
                .map(|n| (n.clone(), "this host provides nothing".to_string()))
                .collect()
        }
        fn run_once(&self, _: &crate::runtime::RunRequest, _: &str) -> ExecOutcome {
            ExecOutcome {
                rc: crate::foreign::RC_PODMAN,
                output: String::new(),
            }
        }
    }

    /// A tier host that provides `provides`, runs each tier to `rc`, and records what it was asked.
    #[derive(Default)]
    pub struct FakeHost {
        pub provides: Vec<String>,
        pub rc: i32,
        pub calls: Mutex<Vec<(crate::runtime::RunRequest, String)>>,
    }

    impl crate::tierhost::TierHost for FakeHost {
        fn missing(&self, needs: &[String]) -> Vec<(String, String)> {
            needs
                .iter()
                .filter(|n| !self.provides.contains(n))
                .map(|n| (n.clone(), "the fixture's host lacks it".to_string()))
                .collect()
        }
        fn run_once(&self, req: &crate::runtime::RunRequest, repo: &str) -> ExecOutcome {
            self.calls
                .lock()
                .unwrap()
                .push((req.clone(), repo.to_string()));
            ExecOutcome {
                rc: self.rc,
                output: String::new(),
            }
        }
    }

    impl ContainerRuntime for FakeRuntime {
        fn check_offline(&self, _: &[String], _: &std::path::Path) -> Result<(), String> {
            self.offline_refusal
                .lock()
                .unwrap()
                .clone()
                .map_or(Ok(()), Err)
        }
        fn check_access(&self, _: &crate::runtime::RunRequest) -> ExecOutcome {
            ExecOutcome::default()
        }
        fn run_once(&self, req: &crate::runtime::RunRequest) -> ExecOutcome {
            self.once_calls.lock().unwrap().push(req.clone());
            if let Some(hook) = &*self.on_run_once.lock().unwrap() {
                hook(req);
            }
            self.note_cut();
            let tier = req.name.rsplit('-').next().unwrap_or("").to_string();
            if self.once_hang.lock().unwrap().contains(&tier) {
                let end = Instant::now() + Duration::from_secs(20);
                // clock-safe: the fake hangs until cap::tripped_anywhere (the signal) or a 20s cap; the sleep only paces that poll
                while !crate::cap::tripped_anywhere() && Instant::now() < end {
                    // clock-safe: the fake hangs until cap::tripped_anywhere (the signal) or a 20s cap; the sleep only paces that poll
                    std::thread::sleep(Duration::from_millis(20));
                }
                return ExecOutcome {
                    rc: crate::runtime::RC_CANCELLED,
                    output: String::new(),
                };
            }
            let rc = self
                .once_rc
                .lock()
                .unwrap()
                .get(&tier)
                .copied()
                .unwrap_or(0);
            let _ = std::fs::write(&req.output, format!("fake tier {tier} rc={rc}\n"));
            ExecOutcome {
                rc,
                output: String::new(),
            }
        }
        fn exec(&self, req: &ExecRequest) -> ExecOutcome {
            if let Some(o) = self.exec_plan(req) {
                return o;
            }
            self.exec_one(req)
        }
        fn daemon(&self) -> Option<spira_config::container_backend::Backend> {
            Some(
                self.backend
                    .lock()
                    .unwrap()
                    .clone()
                    .unwrap_or(spira_config::container_backend::Backend::Podman),
            )
        }
        fn gone(&self, id: &str) -> bool {
            // A container keeps its ID through a rename.
            let name = id.strip_prefix("id-").unwrap_or(id);
            let renamed = self.renames.lock().unwrap().clone();
            !*self.daemon_silent.lock().unwrap()
                && !self.exists(name)
                && !renamed.iter().any(|(f, t)| f == name && self.exists(t))
        }
        fn inspect(&self, name: &str, format: &str) -> Option<String> {
            if format == "{{.Id}}" && self.exists(name) && !*self.no_ids.lock().unwrap() {
                return Some(format!("id-{name}"));
            }
            if format == "{{.State.Running}}" {
                let mut r = self.running.lock().unwrap();
                if r.is_empty() {
                    return Some("true".into());
                }
                return r.remove(0);
            }
            self.inspect_extra
                .lock()
                .unwrap()
                .get(&format!("{name} {format}"))
                .cloned()
        }
        fn exists(&self, name: &str) -> bool {
            self.containers.lock().unwrap().iter().any(|c| c == name)
        }
        fn names_with_prefix(&self, prefix: &str) -> Vec<String> {
            self.containers
                .lock()
                .unwrap()
                .iter()
                .filter(|c| c.starts_with(prefix))
                .cloned()
                .collect()
        }
        fn list_containers(&self) -> Result<Vec<String>, String> {
            match self.listing_fails.lock().unwrap().clone() {
                Some(why) => Err(why),
                None => Ok(self.containers.lock().unwrap().clone()),
            }
        }
        fn inspect_container(&self, name: &str) -> Result<Option<crate::whose::Container>, String> {
            if !self.exists(name) {
                return Ok(None);
            }
            let described = self.described.lock().unwrap().get(name).cloned();
            let rows =
                serde_json::json!([described.unwrap_or_else(|| serde_json::json!({"Name": name}))]);
            Ok(crate::whose::containers_of(&rows.to_string())?
                .into_iter()
                .next())
        }
        fn purge(&self, name: &str) {
            self.note_cut();
            self.purged.lock().unwrap().push(name.into());
            let stuck = self.stuck.lock().unwrap().iter().any(|s| s == name);
            self.containers
                .lock()
                .unwrap()
                .retain(|c| stuck || c != name);
        }
        fn rename(&self, from: &str, to: &str) -> bool {
            self.renames.lock().unwrap().push((from.into(), to.into()));
            let mut cs = self.containers.lock().unwrap();
            if *self.rename_fails.lock().unwrap() || !cs.iter().any(|c| c == from) {
                return false;
            }
            for c in cs.iter_mut().filter(|c| *c == from) {
                *c = to.to_string();
            }
            true
        }
        fn testenv_detached(&self, args: &[String]) {
            self.testenv_calls.lock().unwrap().push(args.to_vec());
            self.detached.lock().unwrap().push(args.to_vec());
            if args.first().map(String::as_str) != Some("down")
                || *self.detached_fails.lock().unwrap()
            {
                return;
            }
            let Some(name) = args
                .iter()
                .position(|a| a == "--name")
                .and_then(|i| args.get(i + 1))
                .cloned()
            else {
                return;
            };
            match self.detached_hold.lock().unwrap().take() {
                None => self.containers.lock().unwrap().retain(|c| *c != name),
                Some(hold) => {
                    let containers = std::sync::Arc::clone(&self.containers);
                    let t = std::thread::spawn(move || {
                        let _ = hold.recv();
                        containers.lock().unwrap().retain(|c| *c != name);
                    });
                    self.detached_threads.lock().unwrap().push(t);
                }
            }
        }
        fn testenv(&self, args: &[String], deadline: Option<Instant>) -> ExecOutcome {
            self.testenv_calls.lock().unwrap().push(args.to_vec());
            if let Some(hook) = &*self.on_testenv.lock().unwrap() {
                hook(args);
            }
            let sub0 = args.first().cloned().unwrap_or_default();
            if let Some(d) = self.testenv_delay.lock().unwrap().get(&sub0).copied() {
                // a slow call: past the deadline it is "killed" like the real one
                let end = Instant::now() + d;
                // clock-safe: the fake hangs until cap::tripped_anywhere (the signal) or a 20s cap; the sleep only paces that poll
                while Instant::now() < end {
                    // clock-safe: the fake hangs until cap::tripped_anywhere (the signal) or a 20s cap; the sleep only paces that poll
                    if deadline.is_some_and(|dl| Instant::now() >= dl) {
                        return ExecOutcome {
                            rc: RC_DEADLINE,
                            output: String::new(),
                        };
                    }
                    // clock-safe: the fake hangs until cap::tripped_anywhere (the signal) or a 20s cap; the sleep only paces that poll
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
            let sub = args.first().cloned().unwrap_or_default();
            let rc = self
                .testenv_rc
                .lock()
                .unwrap()
                .get(&sub)
                .copied()
                .unwrap_or(0);
            if sub == "down" && rc == 0 {
                if let Some(i) = args.iter().position(|a| a == "--name") {
                    let n = args[i + 1].clone();
                    self.containers.lock().unwrap().retain(|c| *c != n);
                }
            }
            if sub == "up" && rc == 0 {
                if let Some(i) = args.iter().position(|a| a == "--name") {
                    self.containers.lock().unwrap().push(args[i + 1].clone());
                }
            }
            ExecOutcome {
                rc,
                output: if sub == "tag" {
                    "tag123\n".into()
                } else {
                    String::new()
                },
            }
        }
        fn copy_out(
            &self,
            name: &str,
            from: &str,
            to: &Path,
            _deadline: Option<Instant>,
        ) -> Result<(), String> {
            self.copies.lock().unwrap().push((name.into(), from.into()));
            let root = self
                .container_fs
                .lock()
                .unwrap()
                .clone()
                .ok_or("no such container path")?;
            crate::testdb::copy_tree(&root.join(from.trim_start_matches('/')), to)
                .map_err(|e| e.to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::FakeRuntime;
    use super::*;

    #[test_id(tnckqxa)]
    #[test]
    fn a_reaped_containers_volumes_are_named_for_its_original_name() {
        let reap = reap_name("spira-warm-0-17-42-0");
        assert_ne!(reap, "spira-warm-0-17-42-0");
        assert_eq!(volume_base(&reap), "spira-warm-0-17-42-0");
        assert_eq!(volume_base("spira-batch-abc123"), "spira-batch-abc123");
        assert_eq!(volume_base("spira-batch-x-reap-"), "spira-batch-x-reap-");
        assert_eq!(
            volume_base("spira-batch-x-reap-1a"),
            "spira-batch-x-reap-1a"
        );
    }

    fn timed_out_setup(
        settled: bool,
    ) -> (Teardown, Vec<String>, usize, std::sync::mpsc::Sender<()>) {
        let rt = FakeRuntime::new();
        let s = Session::new(&rt, "capped", "debug");
        rt.containers.lock().unwrap().push(s.name.clone());
        let (hold, held) = std::sync::mpsc::channel();
        *rt.detached_hold.lock().unwrap() = Some(held);
        let cut = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        crate::runtime::LOCAL_CANCEL.with(|l| *l.borrow_mut() = Some(cut.clone()));
        let trip = cut.clone();
        rt.on(
            |_| true,
            move |_| {
                trip.store(true, std::sync::atomic::Ordering::SeqCst);
                ExecOutcome {
                    rc: crate::runtime::RC_CANCELLED,
                    output: String::new(),
                }
            },
        );
        let runner = rt.exec(&ExecRequest::new(
            &s.name,
            &[&format!("{WORKSPACE}/runner")],
        ));
        assert_eq!(runner.rc, crate::runtime::RC_CANCELLED);
        if settled {
            cut.store(false, std::sync::atomic::Ordering::SeqCst);
        }
        let t = s.teardown(settled);
        crate::runtime::LOCAL_CANCEL.with(|l| *l.borrow_mut() = None);
        let left = rt.containers.lock().unwrap().clone();
        let detached = rt.detached.lock().unwrap().len();
        (t, left, detached, hold)
    }

    #[test_id(tj3kjya)]
    #[test]
    fn a_timed_out_setup_runner_has_its_container_removed_before_the_verdict() {
        let (t, left, detached, _hold) = timed_out_setup(false);
        assert_eq!(t, Teardown::Removed);
        assert!(
            left.is_empty(),
            "still running after teardown returned: {left:?}"
        );
        assert_eq!(detached, 0, "a fault's removal is never left in flight");
    }

    #[test_id(t61pc7s)]
    #[test]
    fn only_a_settled_uncancelled_run_leaves_its_removal_in_flight() {
        let (t, left, detached, _hold) = timed_out_setup(true);
        assert!(matches!(t, Teardown::Detached(_)), "{t:?}");
        assert_eq!(
            left.len(),
            1,
            "the held detached removal is still in flight"
        );
        assert_eq!(detached, 1);
    }

    #[test_id(tokmbdh)]
    #[test]
    fn the_summary_line_parses_a_cgroup_peak() {
        assert_eq!(
            pids_peak_line("21345\n", "32768\n").as_deref(),
            Some("peak tasks 21345 of 32768")
        );
        assert_eq!(
            pids_peak_line("7\n", "max\n").as_deref(),
            Some("peak tasks 7 of max")
        );
        assert_eq!(pids_peak_line("", "32768"), None);
        assert_eq!(pids_peak_line("12", "lots"), None);
    }

    #[test_id(tsgw3gb)]
    #[test]
    fn suspension_reasons_do_not_blame_the_image_rustc() {
        for (unit, reason) in SUSPENDED_UNITS {
            assert!(
                !reason.contains("rustc") && !reason.contains("lockfile"),
                "{unit}: {reason}"
            );
        }
    }

    fn rel() -> String {
        format!("{}/spira-release-abc123", system_paths::TMP)
    }

    fn run() -> String {
        format!("{}/spira-batch-abc123", system_paths::TMP)
    }

    fn session(rt: &FakeRuntime) -> Session<'_> {
        let mut s = Session::new(rt, "abc123", "debug");
        s.liveness_sleep = Duration::from_millis(1);
        s
    }

    #[test_id(tdviav9)]
    #[test]
    fn a_suite_home_is_made_by_the_bd_meter_and_falls_back_to_mkdir_without_it() {
        let rt = FakeRuntime::new();
        let s = session(&rt);
        s.make_home(3);
        let argv = rt.exec_argv();
        assert_eq!(
            argv.len(),
            1,
            "one exec when the meter is in the artifact set"
        );
        assert_eq!(
            argv[0],
            vec![
                format!("{}/bin/bd-meter", rel()),
                "--install".into(),
                s.suite_home(3)
            ]
        );
        let rt = FakeRuntime::new();
        rt.on(
            |r| r.argv[0].ends_with("/bd-meter"),
            |_| ExecOutcome {
                rc: 127,
                output: "not found".into(),
            },
        );
        let s = session(&rt);
        s.make_home(1);
        let argv = rt.exec_argv();
        assert_eq!(argv.len(), 2);
        assert_eq!(
            argv[1],
            vec![
                "mkdir".to_string(),
                "-p".into(),
                format!("{}/.config/systemd/user", s.suite_home(1))
            ]
        );
    }

    #[test_id(tqk6gal)]
    #[test]
    fn testdb_template_runs_the_artifact_under_test_as_the_suite_user() {
        let rt = FakeRuntime::new();
        let s = session(&rt);
        let r = s.testdb_template_request();
        assert_eq!(r.argv[0], format!("{}/bin/testenv", rel()));
        assert_eq!(
            r.argv[1..],
            ["testdb", "template", "--bd", "bd", "--dolt", "dolt"]
        );
        assert_eq!(r.user.as_deref(), Some(SPIRA_USER));
        assert_eq!(r.env_value("SPIRA_RELEASE"), Some(rel().as_str()));
    }

    const RUNNER: &str = system_paths::guest::TESTENV_RUNNER;

    fn run_setup(s: &Session, provision: Provision, tokens: &[&str]) -> Result<Setup, SetupFault> {
        s.setup(RUNNER, provision, tokens.iter().copied(), &|_| {})
    }

    #[test_id(tmox7un)]
    #[test]
    fn install_runs_configure_suspends_then_install_from_the_staged_release() {
        let rt = FakeRuntime::new();
        let s = session(&rt);
        run_setup(&s, Provision::Install, &[]).unwrap();
        // stage first, then configure, two suspends, install, then the template
        let mut argv = rt.exec_argv();
        assert_eq!(argv.remove(0)[..3], ["bash", "-c", STAGE_SCRIPT]);
        assert_eq!(argv.len(), 5);
        assert_eq!(argv[4][1..3], ["testdb", "template"]);
        rt.execs.lock().unwrap().remove(0);
        assert_eq!(argv[0], vec!["bash", "-c", CONFIGURE_SCRIPT]);
        assert_eq!(
            argv[1][..6],
            [
                "bash",
                "-c",
                "exec \"$0\" \"$@\"",
                &format!("{}/bin/ctrl", rel()),
                "suspend",
                "spira-loom"
            ]
        );
        assert_eq!(argv[2][5], "spira-call");
        assert_eq!(
            argv[3],
            vec![format!("{}/bin/units-install", rel()).as_str(), "abc123"]
        );
        let execs = rt.execs.lock().unwrap();
        for r in execs.iter().take(4) {
            assert_eq!(r.user.as_deref(), Some("spirauser"));
            assert_eq!(r.env_value("SPIRA_RELEASE"), Some(rel().as_str()));
            assert_eq!(
                r.env_value("PATH"),
                Some(format!("{0}/bin:{0}/spira:{1}", rel(), image_path()).as_str()),
                "PATH is set outright from the staged release"
            );
            assert_eq!(r.env_value("SPIRA_ARTIFACTS"), None);
            assert_eq!(r.container, "spira-batch-abc123");
        }
        assert_eq!(
            execs[0].env_value("CONFIGURE_PROD"),
            Some(format!("{}/spira", rel()).as_str())
        );
        assert_eq!(
            execs[3].env_value("SPIRA_PROD"),
            Some(format!("{}/spira", rel()).as_str()),
            "units render against the staged release's root, which has bin/"
        );
        assert_eq!(execs[0].env_value("CONFIGURE_DOLT_DATA"), Some(""));
        assert_eq!(execs[3].env_value("SPIRA_INSTALL_FORCE"), Some("1"));
        assert_eq!(execs[3].env_value("SPIRA_RUN"), Some(run().as_str()));
    }

    #[test_id(tq4pmiv)]
    #[test]
    fn configure_provision_stages_and_configures_and_never_suspends_or_installs() {
        let rt = FakeRuntime::new();
        let s = session(&rt);
        let lines = std::sync::Mutex::new(Vec::<String>::new());
        s.setup(RUNNER, Provision::Configure, ["jq"], &|m| {
            lines.lock().unwrap().push(m.into())
        })
        .unwrap();
        let argv = rt.exec_argv();
        assert_eq!(
            argv.len(),
            4,
            "stage, configure, the jq check, the template: {argv:?}"
        );
        assert_eq!(argv[0][..3], ["bash", "-c", STAGE_SCRIPT]);
        assert_eq!(argv[1], vec!["bash", "-c", CONFIGURE_SCRIPT]);
        assert_eq!(argv[3][1..3], ["testdb", "template"]);
        assert!(!argv.iter().any(|a| a
            .iter()
            .any(|w| w == "suspend" || w.ends_with("bin/units-install"))));
        let execs = rt.execs.lock().unwrap();
        assert_eq!(
            execs[1].env_value("CONFIGURE_OUT").map(str::to_string),
            Some(s.config_toml()),
            "configure writes the file every suite is handed as SPIRA_TOML"
        );
        let lines = lines.lock().unwrap();
        assert!(
            lines
                .iter()
                .any(|l| l.contains("no install") && l.contains("# requires: testenv")),
            "{lines:?}"
        );
    }

    #[test_id(tbuctne)]
    #[test]
    fn a_batch_provisions_the_install_only_when_a_suite_needs_it() {
        assert_eq!(Provision::for_batch(true, true), Provision::Install);
        assert_eq!(Provision::for_batch(true, false), Provision::Configure);
        assert_eq!(Provision::for_batch(false, true), Provision::Stage);
        assert_eq!(Provision::for_batch(false, false), Provision::Stage);
    }

    #[test_id(tw2egjh)]
    #[test]
    fn staging_links_the_tree_and_the_workspace_binaries_as_a_release() {
        let rt = FakeRuntime::new();
        let mut s = session(&rt);
        s.bins = vec!["spira-config".into(), "testenv".into()];
        run_setup(&s, Provision::Stage, &[]).unwrap();
        let argv = rt.exec_argv();
        assert_eq!(argv.len(), 2, "stage, then the template (no install)");
        assert_eq!(argv[0][..3], ["bash", "-c", STAGE_SCRIPT]);
        assert_eq!(
            argv[0][3..],
            [
                "_",
                &rel(),
                &format!("{WORKSPACE}/target/debug"),
                WORKSPACE,
                "spira-config",
                "testenv"
            ]
        );
        let rt = FakeRuntime::new();
        rt.on(
            |r| r.argv.get(2).map(String::as_str) == Some(STAGE_SCRIPT),
            |_| ExecOutcome {
                rc: 1,
                output: "testenv: stage: testenv was not built into /workspace/target/debug".into(),
            },
        );
        let e = run_setup(&session(&rt), Provision::Install, &[]).unwrap_err();
        assert_eq!(
            e.fault.rc(),
            3,
            "a release that cannot be staged is a harness fault"
        );
        assert_eq!(e.reason, "stage");
        assert_eq!(rt.exec_argv().len(), 1, "nothing runs after a failed stage");
    }

    #[test_id(tao7fhv)]
    #[test]
    fn a_failed_step_is_an_install_fault_and_stops() {
        let rt = FakeRuntime::new();
        rt.on(
            |r| r.argv.get(4).map(String::as_str) == Some("suspend"),
            |_| ExecOutcome {
                rc: 1,
                output: String::new(),
            },
        );
        let e = run_setup(&session(&rt), Provision::Install, &["jq"]).unwrap_err();
        assert_eq!(e.fault.rc(), 3);
        assert_eq!(e.reason, "install");
        assert!(e.fault.message().contains("spira-loom"));
        assert_eq!(
            rt.exec_argv().len(),
            3,
            "stage, configure, the failed suspend — then nothing"
        );
    }

    #[test_id(tlu7600)]
    #[test]
    fn the_whole_setup_is_one_exec_as_the_suite_user_under_the_cutoff() {
        let rt = FakeRuntime::new();
        let mut s = session(&rt);
        let cut = Instant::now() + Duration::from_secs(60);
        s.setup_deadline = Some(cut);
        let got = run_setup(&s, Provision::Install, &["jq", "dolt"]).unwrap();
        assert_eq!(
            *rt.plans.lock().unwrap(),
            1,
            "one podman exec for every setup step"
        );
        assert_eq!(
            rt.exec_argv().len(),
            8,
            "stage, configure, 2 suspends, install, 2 checks, template"
        );
        for r in rt.execs.lock().unwrap().iter() {
            assert_eq!(r.user.as_deref(), Some(SPIRA_USER));
            assert_eq!(r.deadline, Some(cut));
        }
        assert!(got.unmet.is_empty());
        assert_eq!(
            got.phase_secs.iter().map(|(p, _)| *p).collect::<Vec<_>>(),
            vec!["install", "requirements", "testdb"]
        );
    }

    #[test_id(t0w3se1)]
    #[test]
    fn a_setup_cut_during_install_is_a_deadline_fault_named_install() {
        let rt = FakeRuntime::new();
        rt.on(
            |r| {
                r.argv
                    .first()
                    .is_some_and(|a| a.ends_with("bin/units-install"))
            },
            |_| ExecOutcome {
                rc: RC_DEADLINE,
                output: String::new(),
            },
        );
        let e = run_setup(&session(&rt), Provision::Install, &["jq"]).unwrap_err();
        assert_eq!(e.fault, Fault::Deadline("install"));
    }

    #[test_id(tt4giut)]
    #[test]
    fn a_template_cut_at_the_cutoff_is_a_deadline_fault_not_a_fallback() {
        let rt = FakeRuntime::new();
        rt.on(
            |r| r.argv.get(1).map(String::as_str) == Some("testdb"),
            |_| ExecOutcome {
                rc: RC_DEADLINE,
                output: String::new(),
            },
        );
        let e = run_setup(&session(&rt), Provision::Install, &[]).unwrap_err();
        assert_eq!(e.fault, Fault::Deadline("testdb"));
    }

    #[test_id(t1g66j7)]
    #[test]
    fn a_failed_template_is_reported_not_a_fault() {
        let rt = FakeRuntime::new();
        rt.on(
            |r| r.argv.get(1).map(String::as_str) == Some("testdb"),
            |_| ExecOutcome {
                rc: 1,
                output: "bd init (server) failed".into(),
            },
        );
        let got = run_setup(&session(&rt), Provision::Install, &[]).unwrap();
        assert_eq!(got.template.rc, 1);
        assert!(got.template.output.contains("bd init"));
    }

    #[test_id(t6rf0t7)]
    #[test]
    fn a_runner_that_says_nothing_is_a_harness_fault_never_a_pass() {
        let rt = FakeRuntime::new();
        *rt.plan_answer.lock().unwrap() = Some(ExecOutcome {
            rc: 127,
            output: "crun: executable file not found".into(),
        });
        let e = run_setup(&session(&rt), Provision::Install, &[]).unwrap_err();
        assert_eq!((e.fault.rc(), e.reason), (3, "stage"));
        // and one cut before it said anything is a deadline in its first phase
        *rt.plan_answer.lock().unwrap() = Some(ExecOutcome {
            rc: RC_DEADLINE,
            output: String::new(),
        });
        let e = run_setup(&session(&rt), Provision::Install, &[]).unwrap_err();
        assert_eq!(e.fault, Fault::Deadline("install"));
    }

    #[test_id(tibng2t)]
    #[test]
    fn the_template_and_server_fixtures_live_on_the_container_tmpfs() {
        let rt = FakeRuntime::new();
        let s = session(&rt);
        let r = s.testdb_template_request();
        assert_eq!(r.env_value("TESTDB_ROOT"), Some(CONTAINER_TESTDB_ROOT));
        assert_eq!(r.env_value("TESTDB_REQUIRE_TMPFS"), Some("1"));
        assert!(CONTAINER_TESTDB_ROOT.starts_with("/tmp/"));
        let env = Fixtures::Server.env();
        assert!(env.contains(&("TESTDB_ROOT".into(), CONTAINER_TESTDB_ROOT.into())));
        assert!(env.contains(&("TESTDB_REQUIRE_TMPFS".into(), "1".into())));
    }

    #[test_id(tr6mckm)]
    #[test]
    fn up_then_probe_and_their_faults() {
        let wt = testkit::TempDir::new("testenv-up");
        let rt = FakeRuntime::new();
        session(&rt).up(wt.path()).unwrap();
        let calls = rt.testenv_calls.lock().unwrap().clone();
        assert_eq!(
            calls[0],
            vec![
                "up",
                "--name",
                "spira-batch-abc123",
                "--checkout",
                &wt.path().display().to_string(),
                "--no-build"
            ]
        );
        assert_eq!(calls[1], vec!["probe", "--name", "spira-batch-abc123"]);
        let rt = FakeRuntime::new();
        rt.testenv_rc.lock().unwrap().insert("probe".into(), 1);
        assert_eq!(session(&rt).up(wt.path()).unwrap_err().rc(), 2);
    }

    #[test_id(thjbtic)]
    #[test]
    fn a_target_volume_is_passed_to_up_and_otherwise_absent() {
        let wt = testkit::TempDir::new("testenv-up");
        let rt = FakeRuntime::new();
        let mut s = session(&rt);
        s.cargo_target_volume = Some("vol-x".into());
        s.up(wt.path()).unwrap();
        let calls = rt.testenv_calls.lock().unwrap().clone();
        assert!(calls[0]
            .windows(2)
            .any(|w| w == ["--cargo-target-volume", "vol-x"]));
    }

    #[test_id(tw197xm)]
    #[test]
    fn the_template_step_reads_the_host_cache_only_when_the_session_binds_one() {
        let wt = testkit::TempDir::new("testenv-up");
        let tpl = testkit::TempDir::new("testenv-tpl-cache");
        let rt = FakeRuntime::new();
        let s = session(&rt);
        assert!(!s
            .testdb_template_request()
            .env
            .iter()
            .any(|(k, _)| k == TESTDB_TEMPLATE_CACHE_ENV));
        s.up(wt.path()).unwrap();
        assert!(!rt.testenv_calls.lock().unwrap()[0]
            .iter()
            .any(|a| a == "--testdb-cache"));

        let rt = FakeRuntime::new();
        let mut s = session(&rt);
        s.testdb_cache = Some(tpl.path().join("tpl-cache"));
        let r = s.testdb_template_request();
        assert!(r.env.contains(&(
            TESTDB_TEMPLATE_CACHE_ENV.to_string(),
            CONTAINER_TESTDB_CACHE.to_string()
        )));
        // A tree under test from before the cache rejects an unknown flag: argv stays as it was.
        assert_eq!(
            r.argv[1..],
            ["testdb", "template", "--bd", "bd", "--dolt", "dolt"]
        );
        s.up(wt.path()).unwrap();
        assert!(rt.testenv_calls.lock().unwrap()[0].windows(2).any(|w| w
            == [
                "--testdb-cache",
                &tpl.path().join("tpl-cache").display().to_string()
            ]));
    }

    fn template_out(origin: crate::testdb::Origin) -> ExecOutcome {
        ExecOutcome {
            rc: 0,
            output: format!(
                "TESTDB_TEMPLATE=/tmp/spira-testdb/template-k1\nTESTDB_TEMPLATE_KEY=k1\nTESTDB_TEMPLATE_ORIGIN={}\n",
                origin.word()
            ),
        }
    }

    #[test_id(t41sjr7)]
    #[test]
    fn storing_a_template_is_bounded_even_when_the_batch_has_no_setup_cutoff() {
        let rt = FakeRuntime::new();
        let mut s = session(&rt);
        s.setup_deadline = None;
        let t0 = s.store_deadline(Instant::now()) - TEMPLATE_STORE_TIMEOUT;
        assert_eq!(
            s.store_deadline(t0),
            t0 + TEMPLATE_STORE_TIMEOUT,
            "no cutoff: the cap"
        );
        s.setup_deadline = Some(t0 + Duration::from_secs(5));
        assert_eq!(
            s.store_deadline(t0),
            t0 + Duration::from_secs(5),
            "an earlier cutoff wins"
        );
        s.setup_deadline = Some(t0 + Duration::from_secs(600));
        assert_eq!(
            s.store_deadline(t0),
            t0 + TEMPLATE_STORE_TIMEOUT,
            "a later cutoff: the cap"
        );
    }

    #[test_id(tx9nouz)]
    #[test]
    fn a_built_template_is_copied_out_to_the_host_cache_and_a_cached_one_is_not() {
        let d = testkit::TempDir::new("testenv-keep-template");
        let ctr = d.join("ctr");
        let tpl = ctr.join("tmp/spira-testdb/template-k1");
        std::fs::create_dir_all(tpl.join("ws/.beads")).unwrap();
        std::fs::write(tpl.join("READY"), "").unwrap();
        let rt = FakeRuntime::new();
        *rt.container_fs.lock().unwrap() = Some(ctr.clone());
        let mut s = session(&rt);
        s.testdb_cache = Some(d.join("cache"));

        let m = s
            .keep_template(&template_out(crate::testdb::Origin::Built))
            .unwrap();
        assert!(m.contains("stored in the host cache"), "{m}");
        assert_eq!(
            rt.copies.lock().unwrap().clone(),
            [(
                "spira-batch-abc123".to_string(),
                format!("{CONTAINER_TESTDB_ROOT}/template-k1")
            )]
        );
        assert!(d.join("cache/template-k1/READY").is_file());
        assert!(d.join("cache/template-k1/ws/.beads").is_dir());

        let m = s
            .keep_template(&template_out(crate::testdb::Origin::Cache))
            .unwrap();
        assert!(m.contains("no build"), "{m}");
        assert_eq!(
            rt.copies.lock().unwrap().len(),
            1,
            "a cache hit copies nothing out"
        );
        assert_eq!(
            s.keep_template(&template_out(crate::testdb::Origin::Root)),
            None
        );
        let failed = ExecOutcome {
            rc: 1,
            ..template_out(crate::testdb::Origin::Built)
        };
        assert_eq!(
            s.keep_template(&failed),
            None,
            "a failed step stores nothing"
        );
        s.testdb_cache = None;
        assert_eq!(
            s.keep_template(&template_out(crate::testdb::Origin::Built)),
            None
        );
    }

    #[test_id(tnljfjh)]
    #[test]
    fn requirements_are_checked_once_each_and_testenv_is_always_met() {
        let rt = FakeRuntime::new();
        rt.on(
            |r| r.argv.last().map(String::as_str) == Some("dolt"),
            |_| ExecOutcome {
                rc: 1,
                output: String::new(),
            },
        );
        let got = run_setup(
            &session(&rt),
            Provision::Stage,
            &["jq", "dolt", "jq", "testenv"],
        )
        .unwrap();
        assert_eq!(got.unmet.into_iter().collect::<Vec<_>>(), vec!["dolt"]);
        let checks = rt
            .exec_argv()
            .into_iter()
            .filter(|a| a.get(2).is_some_and(|c| c.starts_with("command -v")))
            .count();
        assert_eq!(
            checks, 2,
            "once per distinct token; testenv is never checked"
        );
    }

    #[test_id(t7tk0qq)]
    #[test]
    fn setup_execs_carry_the_cutoff_and_suite_execs_never_do() {
        let rt = FakeRuntime::new();
        let mut s = session(&rt);
        let cut = Instant::now() + Duration::from_secs(60);
        s.setup_deadline = Some(cut);
        for r in [
            s.stage_request(),
            s.configure_request(),
            s.suspend_request("u", "why"),
            s.install_request(),
            s.baseline_request(),
            s.testdb_template_request(),
        ] {
            assert_eq!(r.deadline, Some(cut), "{:?}", r.argv);
        }
        let fx = Fixtures::PerSuite;
        let suite = s.suite_request(Mode::Parallel, 1, "test-a.sh", &fx);
        assert_eq!(
            suite.deadline, None,
            "a suite is bounded by the suite phase, not setup"
        );
    }

    #[test_id(tfdra1m)]
    #[test]
    fn a_requirement_check_killed_at_the_cutoff_is_a_deadline_fault_not_unmet() {
        let rt = FakeRuntime::new();
        rt.on(
            |r| r.argv.last().map(String::as_str) == Some("jq"),
            |_| ExecOutcome {
                rc: RC_DEADLINE,
                output: String::new(),
            },
        );
        assert_eq!(
            run_setup(&session(&rt), Provision::Install, &["jq"]).map(|_| ()),
            Err(SetupFault {
                fault: Fault::Deadline("requirements"),
                reason: "deadline"
            })
        );
    }

    #[test_id(ttcvtz8)]
    #[test]
    fn a_container_up_past_the_cutoff_is_a_deadline_fault_named_up() {
        let wt = testkit::TempDir::new("testenv-up");
        let rt = FakeRuntime::new();
        rt.testenv_delay
            .lock()
            .unwrap()
            .insert("up".into(), Duration::from_secs(5));
        let mut s = session(&rt);
        s.setup_deadline = Some(Instant::now() + Duration::from_millis(50));
        assert_eq!(s.up(wt.path()), Err(Fault::Deadline("up")));
        assert_eq!(Fault::Deadline("up").rc(), 2);
    }

    #[test_id(trq1mva)]
    #[test]
    fn a_bounded_up_never_builds_and_an_unbuilt_image_is_its_own_fault() {
        let wt = testkit::TempDir::new("testenv-up");
        let rt = FakeRuntime::new();
        let mut s = session(&rt);
        s.setup_deadline = Some(Instant::now() + Duration::from_secs(60));
        let _ = s.up(wt.path());
        let calls = rt.testenv_calls.lock().unwrap().clone();
        assert!(calls[0].contains(&"--no-build".to_string()), "{calls:?}");
        assert_eq!(Fault::ImageNotReady.rc(), 2);
    }

    #[test_id(ti6ae86)]
    #[test]
    fn baseline_parses_or_falls_back() {
        let rt = FakeRuntime::new();
        rt.on(|r| r.argv.get(1).map(String::as_str) == Some("-c") && r.argv[2].contains("testdb_up"), |_| ExecOutcome {
            rc: 0,
            output: "noise\nTESTDB_NAME=batch_baseline\nTESTDB_DIR=/d\nTESTDB_BASELINE=/b\nTESTDB_BD=bd\nTESTDB_BIN=\nTESTDB_MODE=file\n".into(),
        });
        let (db, _) = session(&rt).baseline();
        let db = db.unwrap();
        assert_eq!(db.mode, "file");
        let env = TestDb::env(Some(&db));
        assert!(env.contains(&("TESTDB_SHARED".into(), "1".into())));
        assert!(TestDb::parse("TESTDB_NAME=x\n").is_none());
        assert_eq!(
            TestDb::env(None),
            vec![
                ("TESTDB_SHARED".to_string(), "0".to_string()),
                ("TESTDB_NAME".into(), "".into()),
                ("TESTDB_DIR".into(), "".into())
            ]
        );
    }

    #[test_id(tza1pl5)]
    #[test]
    fn a_server_tier_sends_every_suite_to_a_private_server() {
        let rt = FakeRuntime::new();
        let s = session(&rt);
        let r = s.suite_request(Mode::Parallel, 2, "test-a.sh", &Fixtures::Server);
        assert_eq!(r.env_value("SPIRA_TESTDB_MODE"), Some("server"));
        assert_eq!(
            r.env_value("TESTDB_SHARED"),
            Some("0"),
            "no suite takes the embedded shared-baseline branch"
        );
        assert_eq!(r.env_value("TESTDB_BASELINE"), None);
        assert_eq!(
            r.env_value("TESTDB_TESTENV"),
            None,
            "testenv is found by name on the suite's PATH, however it repoints SPIRA_REPO"
        );
        // The fallback tiers never set the mode: testdb_up keeps its embedded default.
        let t = TestDb::parse("TESTDB_NAME=b\nTESTDB_BASELINE=/b\nTESTDB_MODE=embedded\n").unwrap();
        for f in [Fixtures::Shared(t), Fixtures::PerSuite] {
            let r = s.suite_request(Mode::Parallel, 2, "test-a.sh", &f);
            assert_eq!(r.env_value("SPIRA_TESTDB_MODE"), None, "{f:?}");
            assert_eq!(r.env_value("TESTDB_TESTENV"), None, "{f:?}");
        }
        let r = s.suite_request(
            Mode::Parallel,
            2,
            "test-a.sh",
            &Fixtures::Shared(TestDb::parse("TESTDB_NAME=b\nTESTDB_BASELINE=/b\n").unwrap()),
        );
        assert_eq!(r.env_value("TESTDB_SHARED"), Some("1"));
    }

    #[test_id(t4mkhlc)]
    #[test]
    fn parallel_suites_get_private_home_instance_and_run() {
        let rt = FakeRuntime::new();
        let s = session(&rt);
        let r = s.suite_request(Mode::Parallel, 3, "test-a.sh", &Fixtures::PerSuite);
        assert_eq!(
            r.argv,
            vec!["bash".to_string(), format!("{WORKSPACE}/spira/test-a.sh")]
        );
        assert_eq!(r.env[0], ("HOME".into(), format!("{}-3/home", run())));
        assert_eq!(r.env_value("SPIRA_INSTANCE"), Some("abc123-3"));
        assert_eq!(
            r.env_value("SPIRA_RUN"),
            Some(format!("{}-3", run()).as_str())
        );
        assert_eq!(
            r.env_value("SPIRA_BD_LOG"),
            Some(format!("{}-3/bd-calls.log", run()).as_str())
        );
        assert_eq!(r.env_value("SPIRA_IN_TESTENV"), Some("1"));
        assert_eq!(r.env_value("TMUX"), Some(""));
        assert_eq!(r.env_value("SPIRA_TEST_PLAN_BIN"), None);
        assert_eq!(r.env_value("SPIRA_ARTIFACTS"), None);
        assert_eq!(r.env_value("SPIRA_ARTIFACTS_ROOT"), None);
        assert_eq!(r.env_value("SPIRA_RELEASE"), Some(rel().as_str()));
        assert!(r
            .env_value("PATH")
            .unwrap()
            .starts_with(&format!("{0}/bin:{0}/spira:", rel())));
        let r = s.suite_request(Mode::Serial, 1, "test-a.sh", &Fixtures::PerSuite);
        assert_eq!(r.env_value("HOME"), None);
        assert_eq!(r.env_value("SPIRA_INSTANCE"), None);
        assert_eq!(r.env_value("SPIRA_RUN"), Some(run().as_str()));
        assert_eq!(
            r.env_value("SPIRA_BD_LOG"),
            Some(format!("{}/bd/test-a.sh.log", run()).as_str())
        );
    }

    #[test_id(tzm5kgy)]
    #[test]
    fn bd_logs_of_many_suites_are_read_in_one_exec() {
        let rt = FakeRuntime::new();
        rt.on(
            |r| r.argv.get(2).is_some_and(|a| a.contains("@@END@@")),
            |_| ExecOutcome {
                rc: 0,
                output: "12 0 list\n30 0 show\n\n@@END@@\n\n@@END@@\n7 0 list\n\n@@END@@\n".into(),
            },
        );
        let paths: Vec<String> = ["a", "b", "c"]
            .iter()
            .map(|s| format!("{}/{s}.log", system_paths::TMP))
            .collect();
        let logs = session(&rt).read_files(&paths);
        assert_eq!(logs.len(), 3);
        assert_eq!(crate::timing::bd_totals(&logs[0]), (2, 42));
        assert_eq!(crate::timing::bd_totals(&logs[1]), (0, 0));
        assert_eq!(crate::timing::bd_totals(&logs[2]), (1, 7));
        let execs = rt.execs.lock().unwrap();
        assert_eq!(execs.len(), 1, "one exec for every log");
        assert!(paths.iter().all(|p| execs[0].argv.contains(p)));
    }

    #[test_id(tzekspy)]
    #[test]
    fn liveness_retries_empties_but_believes_a_definitive_false() {
        let rt = FakeRuntime::new();
        rt.running_answers(&[None, Some("true")]);
        assert_eq!(session(&rt).liveness(), Liveness::Alive);
        let rt = FakeRuntime::new();
        rt.running_answers(&[Some("false")]);
        assert_eq!(
            session(&rt).liveness(),
            Liveness::Dead {
                detail:
                    "container=spira-batch-abc123 ExitCode=inspect-failed OOMKilled=inspect-failed"
                        .into()
            }
        );
        let rt = FakeRuntime::new();
        rt.running_answers(&[None, None, None]);
        assert!(matches!(session(&rt).liveness(), Liveness::Dead { .. }));
    }

    /// sp-2zu0t: a `harness-fault` line that only says `ExitCode=… OOMKilled=…` cannot be
    /// correlated to any container after the fact (the container is already removed by the
    /// time anyone reads the gate's output), so the detail must name the container. And a
    /// run of failed/empty inspects — the observed shape of podman control-plane contention,
    /// DESIGN.md §11.4 — must say the lookup never got a definitive answer, never assert an
    /// `ExitCode`/`OOMKilled` that was never actually read.
    #[test_id(td3gp47)]
    #[test]
    fn liveness_detail_names_the_container_and_distinguishes_unreachable_from_confirmed_dead() {
        let rt = FakeRuntime::new();
        rt.running_answers(&[Some("false")]);
        let Liveness::Dead { detail } = session(&rt).liveness() else {
            panic!("expected Dead");
        };
        assert!(
            detail.contains("container=spira-batch-abc123"),
            "confirmed-dead detail must name the container: {detail}"
        );
        assert!(
            detail.contains("ExitCode=") && detail.contains("OOMKilled="),
            "confirmed-dead detail must carry the real exit fields: {detail}"
        );

        let rt = FakeRuntime::new();
        rt.running_answers(&[None, None, None]);
        let Liveness::Dead { detail } = session(&rt).liveness() else {
            panic!("expected Dead");
        };
        assert!(
            detail.contains("container=spira-batch-abc123"),
            "unreachable detail must name the container too: {detail}"
        );
        assert!(
            !detail.contains("ExitCode="),
            "an inspect that never answered must not assert an ExitCode it never read: {detail}"
        );
        assert!(
            detail.contains("never saw Running=false"),
            "the unreachable case must say the state was never confirmed: {detail}"
        );
    }

    #[test_id(tqgu8iq)]
    #[test]
    fn df_summary_names_each_mount_and_its_free_space() {
        let df = &format!(
            "Filesystem Size Used Avail Use% Mounted on\ntmpfs 2.0G 2.0G 0 100% {WORKSPACE}\n"
        );
        assert_eq!(df_summary(df), format!("{WORKSPACE} 0 free of 2.0G"));
        assert_eq!(df_summary("df: error"), "unknown");
    }

    #[test_id(trr0j0l)]
    #[test]
    fn account_fault_shape() {
        assert!(is_user_account_fault(
            "Error: unable to find user spirauser: no matching entries in passwd file"
        ));
        assert!(!is_user_account_fault("not ok 1 - passwd file unable"));
    }
}
