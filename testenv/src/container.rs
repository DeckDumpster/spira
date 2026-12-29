//! `testenv container up|down|exec|probe|tag|image|publish` — the fixture container's
//! driver (DESIGN.md §12, sp-s0e1k; replaces spira/testenv.sh). Everything that touches the
//! host goes through [`Host`], so the orchestration is unit-tested against a fake.

mod reclaim;
pub use reclaim::{Watch, STAGE_LOCK, STAGE_MARK};

use crate::docker;
use crate::prune::Landing;
use crate::settings::Source;
use spira_config::bounded::Counted as _;
use spira_config::container_backend::{Backend, THROWAWAY_LABEL};
use spira_config::process::{cfg, cfg_parse};
use spira_config::recipe::HAND_BUILD;
use spira_config::testenv_network::{Network, OFFLINE_NETWORK};
use spira_config::testenv_security::FixtureSecurity;
use std::os::fd::AsFd;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Baked into the image; must agree with the Containerfile (useradd's uid, the volume paths).
pub const SPIRA_USER: &str = "spirauser";
pub const SPIRA_UID: u32 = 1001;
pub const CONTAINER_CHECKOUT: &str = system_paths::guest::WORKSPACE;
pub const CONTAINER_CARGO: &str = system_paths::guest::VAR_SPIRA_CARGO;
/// Cargo's build output lives on the named volume, never in the host-owned bind mount.
pub const CONTAINER_CARGO_TARGET: &str = system_paths::guest::VAR_SPIRA_CARGO_TARGET;
/// The container user's data directory; `up --state-volume` mounts a named volume there so it
/// sits on a real disk rather than the overlay root.
pub const CONTAINER_USER_DATA: &str = system_paths::guest::USER_DATA;
/// The stem of the named volume a unit-tests batch mounts as its cargo target; each branch
/// mounts its own, [`unit_target_volume`]. The sweep (prune.rs) bounds them all together.
pub const UNIT_TARGET_VOLUME: &str = "spira-unit-cargo-target";

/// The cargo target volume a unit-tests batch mounts (sp-fnb2wa): the tested branch's own,
/// so builders alternating branches in the one unit slot never clean each other's builds, and
/// a branch's dependencies stay warm across its amends; a bare revision gets its tree's own.
/// Inside a volume, `spira/unit-tests.sh` still cleans the workspace crates when the tree
/// differs from the last one built there (sp-h6m43s), because cargo trusts mtimes.
pub fn unit_target_volume(branch: Option<&str>, tree: &str) -> String {
    match branch {
        Some(b) => format!("{UNIT_TARGET_VOLUME}-{}", gate::parse::tree_key(b)),
        None => format!("{UNIT_TARGET_VOLUME}-{tree}"),
    }
}
/// pasta's default forwards a container's loopback to the host's; `-T none` and `--no-map-gw`
/// close both, so a container never reaches a host service bound to loopback.
pub const ISOLATED_NETWORK: &str = "pasta:-T,none,--no-map-gw";
/// pasta is rootless-only; rootful podman's default bridge does not forward host loopback.
pub const ISOLATED_NETWORK_ROOTFUL: &str = "bridge";
/// Docker's default bridge; a rootless daemon's bridge is inside its own network namespace, so the host's loopback is not on it.
pub const DOCKER_NETWORK: &str = "bridge";
pub const DEFAULT_NAME: &str = "spira-testenv";
/// Every container `up` starts carries it, so admission counts every caller's containers.
pub const TESTENV_LABEL: &str = "spira.testenv=1";

/// `up --no-build` found no image: the trial ends NO_VERDICT image-not-ready.
pub const RC_IMAGE_NOT_READY: i32 = spira_config::recipe::IMAGE_ABSENT_RC;
/// `image --no-build`: the selected backend does not answer.
pub const RC_BACKEND_UNREACHABLE: i32 = spira_config::recipe::IMAGE_BACKEND_UNREACHABLE_RC;

fn user_runtime() -> String {
    format!("{}/{SPIRA_UID}", system_paths::RUN_USER)
}

/// How a podman call's streams are wired.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Io {
    /// stdout captured, stderr discarded.
    Quiet,
    /// stdout discarded, stderr passed through.
    Loud,
    /// stdout sent to our stderr, stderr passed through (`podman push`).
    ToStderr,
}

/// A build running in the background.
pub trait Build {
    /// Wait up to `d`; Some(rc) once it has exited.
    fn wait(&mut self, d: Duration) -> Option<i32>;
}

/// A held lock file: released when this and every process it was handed to are gone.
#[derive(Default)]
pub struct Lease(Option<std::fs::File>);

pub trait Host {
    /// The container backend every engine call below goes to.
    fn backend(&self) -> &Backend;
    /// `<engine> <args>` on [`Host::backend`].
    fn engine(&self, args: &[String], io: Io) -> (i32, String);
    /// `<engine> build <args>` with stdout+stderr into `log`; Podman's buildah gets `TMPDIR` set to `tmp`.
    /// The build inherits `lease`, so it stays held while the build runs even if we are killed.
    fn build(&self, args: &[String], log: &Path, tmp: &Path, lease: &Lease) -> Box<dyn Build + '_>;
    /// Makes `lock` (and its directory) and holds it; no other process ever sees it unheld.
    fn hold(&self, lock: &Path) -> Result<Lease, String>;
    /// Gives up this process's hold on `lock`; whatever the build left running keeps its own.
    fn release(&self, lock: &Path, lease: Lease);
    /// Starts the process that reclaims `stage` if this one is killed.
    fn reap_after(&self, stage: &str) -> Watch;
    /// In that process: blocks until the build holding `lock` is over.
    fn await_build_end(&self, lock: &Path);
    /// Whether some process holds `lock`; `None` when there is no such file.
    fn held(&self, lock: &Path) -> Option<bool>;
    /// The names of the directories directly in `root`, sorted.
    fn subdirs(&self, root: &Path) -> Vec<String>;
    /// Replace this process with `<engine> <args>` (exec); returns only on failure.
    fn exec_replace(&self, args: &[String]) -> i32;
    fn read(&self, p: &Path) -> Option<Vec<u8>>;
    fn is_file(&self, p: &Path) -> bool;
    fn write(&self, p: &Path, s: &str);
    fn remove(&self, p: &Path);
    /// Copies `from` to `to`, executable bit included (a binary, never text); `to`'s parent
    /// is created if missing, a symlink `from` is followed, and whatever already sits at
    /// `to` is replaced. `Err` carries the reason; the caller decides whether it is fatal.
    fn copy_file(&self, from: &Path, to: &Path) -> Result<(), String>;
    /// This process's own binary's path (`std::env::current_exe`), so a sibling binary from
    /// the same build can be found by name. `None` when the OS cannot answer.
    fn current_exe(&self) -> Option<PathBuf>;
    /// Builds `spira-config` (release profile) in `repo_root` and returns its binary path,
    /// or `None` on any failure. The fallback `stage_spira_config` takes when no sibling of
    /// this process's own binary exists.
    fn build_spira_config(&self, repo_root: &Path) -> Option<PathBuf>;
    /// The image closure of the home repository's landing ref, extracted under a scratch
    /// directory the caller removes. None: no registered repository.
    fn landing_closure(&self) -> Option<Result<PathBuf, String>>;
    /// Copies the tree at `src` into a fresh, writable directory `dest` (made, with its
    /// parents). The copy is writable whatever `src`'s modes are: a release tree is read-only.
    fn make_context(&self, src: &Path, dest: &Path) -> Result<(), String>;
    /// Removes a directory tree this process made.
    fn remove_tree(&self, p: &Path);
    fn sleep(&self, d: Duration);
    fn now(&self) -> u64;
    fn pid(&self) -> u32;
    fn parent_pid(&self) -> u32;
    fn pid_live(&self, pid: u32) -> bool;
    fn ppid_of(&self, pid: u32) -> Option<u32>;
    fn sysctl(&self, path: &str) -> Option<String>;
    fn free_disk(&self, p: &Path) -> String;
    fn free_mem(&self) -> String;
    fn owner_dir(&self) -> PathBuf;
    /// Each of `dir`'s immediate entries that is a symlink, resolved to its target's own
    /// absolute, canonical parent directory, each listed once (sp-e5v53-3): the extra bind
    /// mounts a checkout whose build directories are themselves symlinks elsewhere (a gate
    /// tree's `target/{release,debug,tree-tools}`, gate/src/target.rs's tmpfs root)
    /// needs, so the symlink still resolves once the checkout itself is bind-mounted into a
    /// container — nothing outside the checkout is otherwise visible in there, and a bind
    /// mount preserves a symlink as a symlink, never resolving it for the mount. Empty for a
    /// `dir` with no symlinked entries, or that does not exist — every ordinary (non-gate)
    /// worktree's `target/` is a real directory and this always reports nothing for one.
    fn symlinked_targets(&self, dir: &Path) -> Vec<PathBuf>;
    /// The git common dir of `checkout` when it is a linked worktree (its `.git` is a file
    /// pointing at `<common>/worktrees/<name>`), canonical; `None` for an ordinary clone,
    /// whose `.git` directory is already inside the mount.
    fn linked_git_common_dir(&self, checkout: &Path) -> Option<PathBuf>;
    fn err(&self, line: &str);
    fn out(&self, line: &str);
}

/// What the subcommands read (DESIGN.md §12.2).
#[derive(Clone)]
pub struct Conf {
    /// The harness root: `<root>/spira/testenv/Containerfile`. None = not found.
    pub harness: Option<PathBuf>,
    pub registry: String,
    pub max_concurrent: i64,
    pub cpus: Option<String>,
    pub pids_limit: u64,
    pub network: Network,
    pub security: FixtureSecurity,
    pub queue_timeout: u64,
    pub queue_poll: u64,
    pub heartbeat: u64,
    pub basic_wait_ticks: u32,
    pub basic_retry_sleep: u64,
    /// Bytes the unit tier's cargo target volumes may hold between them; 0 = no cap.
    pub target_cap: u64,
    /// Where an image build stages its context, log and buildah's `TMPDIR`.
    pub scratch_root: PathBuf,
    /// `image --keep-log`: the build log lives here, outliving its stage.
    pub keep_log: Option<PathBuf>,
    /// `image --retain`: image references the prune never removes.
    pub retain: Vec<String>,
    /// The home of the ordinary pass this runs inside.
    pub pass_home: Option<PathBuf>,
    /// Whether `up` records what it starts under `pass_home`.
    pub record_up: bool,
}

/// SPIRA_TESTENV_CPUS: trimmed and kept only when it parses as a positive number — a given
/// non-numeric or non-positive value is simply not an override (the cgroup's own CPU share
/// governs), never a parse refusal; this key has no "bad value" the way SPIRA_BATCH_MAXPAR
/// does. Pure over the already-fetched string so a unit test can drive it directly.
fn valid_cpus(raw: &str) -> Option<String> {
    let v = raw.trim().to_string();
    v.parse::<f64>().is_ok_and(|n| n > 0.0).then_some(v)
}

/// The home of the pass this runs inside, and whether `up` records under it.
fn pass_env(src: &Source) -> (Option<PathBuf>, bool) {
    use spira_config::pass_fixtures as records;
    (
        src.get(records::PASS_HOME_ENV).map(PathBuf::from),
        src.get(records::RECORD_UP_ENV).is_some(),
    )
}

impl Conf {
    pub fn load(src: &Source, harness: Option<PathBuf>) -> Result<Conf, String> {
        let num = |env: &str| -> Option<i64> { src.get(env).and_then(|v| v.trim().parse().ok()) };
        Ok(Conf {
            registry: cfg("SPIRA_TESTENV_REGISTRY")?,
            max_concurrent: cfg_parse("SPIRA_TESTENV_MAX_CONCURRENT")?,
            cpus: valid_cpus(&cfg("SPIRA_TESTENV_CPUS")?),
            pids_limit: cfg_parse("SPIRA_TESTENV_PIDS_LIMIT")?,
            network: Network::declared()?,
            security: FixtureSecurity::declared()?,
            queue_timeout: cfg_parse::<i64>("SPIRA_TESTENV_QUEUE_TIMEOUT")?.max(0) as u64,
            queue_poll: cfg_parse::<i64>("SPIRA_TESTENV_QUEUE_POLL")?.max(1) as u64,
            heartbeat: num("SPIRA_TESTENV_BUILD_HEARTBEAT").unwrap_or(60).max(1) as u64,
            basic_wait_ticks: num("SPIRA_TESTENV_BASIC_WAIT_TICKS").unwrap_or(20).max(0) as u32,
            basic_retry_sleep: num("SPIRA_TESTENV_BASIC_RETRY_SLEEP").unwrap_or(2).max(0) as u64,
            target_cap: cfg_parse::<u64>("SPIRA_TESTENV_TARGET_CAP_MIB")?.saturating_mul(1 << 20),
            scratch_root: crate::worktree::scratch_root(&cfg(crate::worktree::SCRATCH_ROOT_KEY)?)?,
            harness,
            keep_log: None,
            retain: Vec::new(),
            pass_home: pass_env(src).0,
            record_up: pass_env(src).1,
        })
    }

    fn spira_dir(&self) -> Option<PathBuf> {
        self.harness.as_ref().map(|h| h.join("spira"))
    }
}

/// `up`'s exit when it gave up waiting for a container slot: not a failure to boot.
pub const RC_QUEUE: i32 = 71;

/// The marker [`crate::run::Harness::locate`] and the warm refill look for.
pub const HARNESS_MARKER: &str = "spira/testenv/Containerfile";

pub const USAGE: &[&str] = &[
    "usage: testenv container up|down|exec|probe|tag|image|publish|prune|running [OPTIONS]",
    "  up      [--name NAME] [--checkout PATH] [--queue-timeout SECS] [--pids-limit N] [--memory SIZE] [--testdb-cache DIR] [--state-volume] [--nested-containers]",
    "  down    [--name NAME] [--volumes | --volumes-of NAME] [--no-grace] [--force-foreign]",
    "  exec    [--name NAME] [--user USER] CMD ARGS...",
    "  probe   [--name NAME]",
    "  running  # the name of every running container on the selected backend, one per line",
    "  tag     [--tree PATH]  # print the computed image tag (the build closure hash) of PATH's Containerfile",
    "  image   [--tree PATH] [--keep-log FILE | --no-build] [--retain REF]...  # acquire the image (pull if configured, else build); print its ref; each REF stays in the store; --no-build never builds: 66 absent, 69 backend unreachable",
    "  publish          # push the image to SPIRA_TESTENV_REGISTRY under that tag",
    "  prune   [--current REF]  # remove superseded and dangling images; sweep the unit target volumes to their cap",
];

/// `podman build` with buildah's temp dir (layer blobs, run bundles) on `tmp`, whatever
/// environment the caller has.
fn podman_build_command(
    args: &[String],
    stdout: std::fs::File,
    stderr: std::fs::File,
    tmp: &Path,
) -> std::process::Command {
    use std::process::{Command, Stdio};
    // batch-job: podman runs for as long as its work does
    let mut c = Command::new("podman");
    c.args(args)
        .env("TMPDIR", tmp)
        .stdin(Stdio::null())
        .stdout(stdout)
        .stderr(stderr);
    crate::util::close_inherited_fds(&mut c);
    c
}

struct DockerImage {
    daemon: String,
    id: String,
}

pub struct Driver<'a> {
    pub host: &'a dyn Host,
    pub conf: &'a Conf,
}

fn s(v: &str) -> String {
    v.to_string()
}

fn sv(v: &[&str]) -> Vec<String> {
    v.iter().map(|x| x.to_string()).collect()
}

/// sha256sum's stdin form: `<hex>  -\n`.
fn sha256sum_line(bytes: &[u8]) -> Vec<u8> {
    format!("{}  -\n", crate::verdict::sha256_hex(bytes)).into_bytes()
}

/// The tiers doctor-check.sh's build-time check actually branches on (its case
/// statement): FATAL on "runtime", WARN (present-or-waived) on "optional"/"operator".
/// "dev" is an explicit no-op arm (what tests need to exist, not what the image build
/// verifies) and "release" hits no arm at all — it is Spira's own binaries, which testenv
/// stages into the container per run rather than the image installing them (sp-ehj2t).
/// Neither tier can change whether the build passes, so neither may change the tag.
const DEPS_TIERS_DOCTOR_CHECK_READS: &[&str] = &["runtime", "optional", "operator"];

/// Where [`Driver::stage_spira_config`] copies the binary, relative to the harness root
/// (the podman build context) — `testenv/Containerfile` `COPY`s it from exactly here.
/// Named so a missing one is a loud `COPY` failure, not a silent absence.
pub const DOCTOR_CHECK_SPIRA_CONFIG: &str = "testenv/.doctor-check-spira-config";

/// The complete config the image build's two conf.sh-sourcing steps name as `SPIRA_TOML`
/// (conf.sh refuses without one), staged from the repository's own fixture at
/// [`DOCTOR_CHECK_FIXTURE`]. The build context is `spira/`, which holds neither.
pub const DOCTOR_CHECK_TOML: &str = "testenv/.doctor-check.toml";
const DOCTOR_CHECK_FIXTURE: &str = "spira/testlib/complete.toml";

/// The build closure's share of deps.toml: `<name> <tier>\n` for every entry whose tier
/// doctor-check.sh checks, sorted by name so the text is independent of the manifest's own
/// ordering. Unset tier defaults to "optional" (conf.sh's `spira_bin_tier` does the same).
/// None when the manifest does not parse — the closure cannot be summarized, so the tag
/// refuses rather than naming an image from an unreadable one.
fn deps_closure(bytes: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(bytes).ok()?;
    // The image is Linux wherever its name is computed.
    let manifest = spira_config::deps::parse_for(text, "linux").ok()?;
    let mut rows: Vec<(String, String)> = manifest
        .deps
        .into_iter()
        .map(|d| (d.name, d.tier))
        .filter(|(_, tier)| DEPS_TIERS_DOCTOR_CHECK_READS.contains(&tier.as_str()))
        .collect();
    rows.sort();
    let mut out = String::new();
    for (name, tier) in rows {
        out.push_str(&name);
        out.push(' ');
        out.push_str(&tier);
        out.push('\n');
    }
    Some(out)
}

impl Driver<'_> {
    fn err(&self, l: &str) {
        self.host.err(l)
    }

    fn need_harness(&self, what: &str) -> Option<PathBuf> {
        match self.conf.spira_dir() {
            Some(d) => Some(d),
            None => {
                self.err(&format!(
                    "testenv {what}: cannot find the harness ({HARNESS_MARKER}) above the testenv binary; set SPIRA_TESTENV_HARNESS"
                ));
                None
            }
        }
    }

    /// The build-closure hash: Containerfile (by content) and the slice of
    /// deps.toml the image build actually consumes — never by path, so every checkout of
    /// one commit computes one tag. None when the closure cannot be read or deps.toml
    /// cannot be summarized (D18a).
    /// The channel the workspace's `rust-toolchain.toml` pins, the image's only Rust version.
    fn rust_channel(&self, dir: &Path) -> Option<String> {
        let file = dir.parent()?.join("rust-toolchain.toml");
        let text = String::from_utf8_lossy(&self.host.read(&file)?).into_owned();
        let channel = text.lines().find_map(|l| {
            let (k, v) = l.split_once('=')?;
            (k.trim() == "channel").then(|| v.trim().trim_matches('"').to_string())
        });
        let channel = channel.filter(|c| c.starts_with(|ch: char| ch.is_ascii_digit()));
        if channel.is_none() {
            self.err(&format!(
                "testenv: {} names no numeric channel — refusing to build an image with no pinned Rust",
                file.display()
            ));
        }
        channel
    }

    pub fn image_tag(&self) -> Option<String> {
        let dir = self.need_harness("tag")?;
        let cf = dir.join("testenv/Containerfile");
        let deps = dir.join("deps.toml");
        let Some(cf_bytes) = self.host.read(&cf) else {
            self.err(&format!(
                "testenv tag: cannot read {} — refusing to name an image nothing can build",
                cf.display()
            ));
            return None;
        };
        let Some(deps_bytes) = self.host.read(&deps) else {
            self.err(&format!(
                "testenv tag: cannot read {} — refusing to name an image from part of its closure",
                deps.display()
            ));
            return None;
        };
        let Some(deps_text) = deps_closure(&deps_bytes) else {
            self.err(&format!(
                "testenv tag: {} does not parse as the dependency manifest — refusing to name an image from an unreadable closure",
                deps.display()
            ));
            return None;
        };
        let cf_text = match std::str::from_utf8(&cf_bytes) {
            Ok(t) => spira_config::recipe::image_text(spira_config::recipe::CONTAINERFILE, t)
                .into_bytes(),
            Err(_) => cf_bytes.clone(),
        };
        let mut closure = sha256sum_line(&cf_text);
        closure.extend(sha256sum_line(deps_text.as_bytes()));
        closure.extend(sha256sum_line(self.rust_channel(&dir)?.as_bytes()));
        Some(crate::verdict::sha256_hex(&closure)[..12].to_string())
    }

    fn image_ref(&self, tag: &str) -> String {
        format!("localhost/spira-testenv:{tag}")
    }

    fn remote_ref(&self, tag: &str) -> Option<String> {
        let reg = self.conf.registry.trim_end_matches('/');
        (!self.conf.registry.is_empty()).then(|| format!("{reg}/spira-testenv:{tag}"))
    }

    /// The image the home repository's landing ref asks for, hashed by this binary's own tag
    /// function; a registered repository whose closure cannot be hashed is `Unknown`.
    fn landing(&self) -> Landing {
        match self.host.landing_closure() {
            None => Landing::Unregistered,
            Some(Err(e)) => {
                self.err(&format!(
                    "testenv: the landing ref's image closure cannot be read ({e})"
                ));
                Landing::Unknown
            }
            Some(Ok(dir)) => {
                let conf = Conf {
                    harness: Some(dir.clone()),
                    ..self.conf.clone()
                };
                let tag = Driver {
                    host: self.host,
                    conf: &conf,
                }
                .image_tag();
                self.host.remove_tree(&dir);
                tag.map_or(Landing::Unknown, |t| Landing::Image(self.image_ref(&t)))
            }
        }
    }

    fn with_store<T>(&self, f: impl FnOnce(&crate::prune::Store) -> T) -> T {
        let engine = |a: &[String]| self.host.engine(a, Io::Quiet);
        let log = |l: &str| self.err(l);
        f(&crate::prune::Store {
            podman: &engine,
            docker: self.docker(),
            log: &log,
        })
    }

    fn docker(&self) -> bool {
        matches!(self.host.backend(), Backend::Docker { .. })
    }

    fn image_exists(&self, img: &str) -> bool {
        if self.docker() {
            self.pq(&["image", "inspect", img])
        } else {
            self.pq(&["image", "exists", img])
        }
    }

    fn container_exists(&self, name: &str) -> bool {
        if self.docker() {
            self.pq(&["container", "inspect", name])
        } else {
            self.pq(&["container", "exists", name])
        }
    }

    fn pq(&self, args: &[&str]) -> bool {
        self.host.engine(&sv(args), Io::Quiet).0 == 0
    }

    /// The fixture's `--network`: the engine's isolated mode, or none at all under the offline
    /// profile. The engine is asked either way, so offline refuses whatever default refuses.
    fn fixture_network(&self) -> Result<&'static str, String> {
        let isolated = self.isolated_network()?;
        Ok(match self.conf.network {
            Network::Default => isolated,
            Network::Offline => OFFLINE_NETWORK,
        })
    }

    /// The network mode that keeps a container off the host's loopback, chosen by what the
    /// engine itself reports; Err names why it cannot say (fail closed).
    fn isolated_network(&self) -> Result<&'static str, String> {
        if self.docker() {
            let (rc, out) = self.host.engine(
                &sv(&["info", "--format", "{{.SecurityOptions}}"]),
                Io::Quiet,
            );
            return match (rc, out.contains("name=rootless")) {
                (0, true) => Ok(DOCKER_NETWORK),
                (0, false) => Err("the docker daemon is not rootless; refusing to start without network isolation".into()),
                _ => Err("cannot tell whether the docker daemon is rootless; refusing to start without network isolation".into()),
            };
        }
        let (rc, out) = self.host.engine(
            &sv(&["info", "--format", "{{.Host.Security.Rootless}}"]),
            Io::Quiet,
        );
        match (rc, out.trim()) {
            (0, "true") => Ok(ISOLATED_NETWORK),
            (0, "false") => Ok(ISOLATED_NETWORK_ROOTFUL),
            _ => Err("cannot tell whether podman is rootless; refusing to start without network isolation".into()),
        }
    }

    /// Local, else pulled from the registry and retagged, else built. The local ref.
    pub fn ensure_image(&self) -> Option<String> {
        self.acquire_image(true)
    }

    /// `build = false` never builds: a cold build inside a bounded trial spends the budget.
    fn acquire_image(&self, build: bool) -> Option<String> {
        let tag = self.image_tag()?;
        let img = self.image_ref(&tag);
        if self.image_exists(&img) {
            return Some(img);
        }
        if let Some(remote) = self.remote_ref(&tag) {
            self.err(&format!("testenv: trying {remote}"));
            if self.pq(&["pull", "-q", &remote]) && self.pq(&["tag", &remote, &img]) {
                self.err(&format!("testenv: pulled {remote}"));
                let landing = self.landing();
                self.with_store(|st| {
                    st.prune_images_retaining(&img, &landing, &self.conf.retain, Some(i64::MAX))
                });
                return Some(img);
            }
            if build {
                self.err(&format!(
                    "testenv: {remote} is not in the registry — building it"
                ));
            }
        }
        if !build {
            self.err(&format!(
                "testenv: IMAGE-ABSENT {img} — a bounded trial does not build it; build it once, inside the checkout, with `{HAND_BUILD}` (about twenty minutes cold)"
            ));
            return None;
        }
        let started = self.host.now() as i64;
        if !self.build_image(&img) {
            return None;
        }
        let landing = self.landing();
        self.with_store(|st| {
            st.prune_images_retaining(&img, &landing, &self.conf.retain, Some(started))
        });
        Some(img)
    }

    /// One heartbeat: furthest STEP (multi-stage `[i/n] STEP` too, sp-dvfea), last output
    /// line, elapsed, free disk and memory.
    pub fn heartbeat(&self, start: u64, log: &str) {
        let stage = failing_step(log)
            .lines()
            .next()
            .filter(|l| is_step_header(l))
            .map(|l| l.chars().take(100).collect::<String>())
            .unwrap_or_else(|| "(no build output yet)".into());
        let last = log
            .lines()
            .rfind(|l| !l.trim().is_empty())
            .map(|l| l.chars().take(160).collect::<String>());
        let dir = self.conf.spira_dir().unwrap_or_default();
        self.err(&format!(
            "testenv: building — {stage} — elapsed {}s — disk {} free, memory {} free",
            self.host.now().saturating_sub(start),
            self.host.free_disk(&dir),
            self.host.free_mem()
        ));
        if let Some(l) = last {
            self.err(&format!("testenv:   last output: {l}"));
        }
    }

    /// Stages a copy of THIS process's own sibling `spira-config` binary into `context` (a
    /// temp copy of the harness tree — the harness itself may be a read-only release) at [`DOCTOR_CHECK_SPIRA_CONFIG`], so `testenv/Containerfile`'s doctor-check
    /// step can `COPY` it onto the image's PATH. sp-xjnzl: conf.sh now resolves
    /// configuration through a `spira-config` subprocess call even for a plain `deps.toml`
    /// read (`spira_deps_list`) — a cold image build never staged one, so every doctor-check
    /// step failed closed with "deps.toml did not load" the first time this tree tried a
    /// fresh build since that change landed. The build context is `spira/` (this module's
    /// own doc comment), which does not contain `spira-config`'s source — building it
    /// in-container is not an option — so the already-built sibling binary from THIS
    /// process's own `cargo build --workspace` is copied in instead. `None` (and a loud
    /// `self.err`) when no sibling exists: the Containerfile's `COPY` then fails the build
    /// loudly rather than running doctor-check against a silently-absent manifest reader.
    fn stage_spira_config(&self, dir: &Path, context: &Path) -> Option<PathBuf> {
        let sibling = self
            .host
            .current_exe()
            .and_then(|exe| exe.parent().map(|p| p.join("spira-config")))
            .filter(|p| self.host.is_file(p));
        let source = match sibling {
            Some(p) => p,
            // No sibling next to THIS invocation of testenv — a caller that built only
            // `-p testenv` (the gate's own host-side container step does; round-vm's
            // REMOTE_SCRIPT and TEMPLATE_SCRIPT build both explicitly, so this path is for
            // every OTHER caller). Build it ourselves rather than depend on every caller
            // remembering to: a doctor-check that needs a prerequisite the caller forgot is
            // the same silent-absence failure mode this whole fix exists to close.
            None => {
                let Some(repo_root) = dir.parent() else {
                    self.err("testenv: cannot find the repository root above the harness — skipping the spira-config stage for doctor-check");
                    return None;
                };
                self.err("testenv: no spira-config next to this binary — building it now (cargo build --release -p spira-config)");
                match self.host.build_spira_config(repo_root) {
                    Some(p) => p,
                    None => {
                        self.err(&format!(
                            "testenv: could not build spira-config in {} — the Containerfile's doctor-check step needs it on PATH",
                            repo_root.display()
                        ));
                        return None;
                    }
                }
            }
        };
        let dest = context.join(DOCTOR_CHECK_SPIRA_CONFIG);
        match self.host.copy_file(&source, &dest) {
            Ok(()) => Some(dest),
            Err(why) => {
                self.err(&format!(
                    "testenv: could not stage spira-config into the build context: {why}"
                ));
                None
            }
        }
    }

    fn stage_doctor_check_toml(&self, dir: &Path, context: &Path) -> bool {
        let Some(root) = dir.parent() else {
            self.err("testenv: cannot find the repository root above the harness — no config to stage for doctor-check");
            return false;
        };
        match self.host.copy_file(
            &root.join(DOCTOR_CHECK_FIXTURE),
            &context.join(DOCTOR_CHECK_TOML),
        ) {
            Ok(()) => true,
            Err(why) => {
                self.err(&format!(
                    "testenv: could not stage {DOCTOR_CHECK_FIXTURE} into the build context: {why}"
                ));
                false
            }
        }
    }

    fn build_image(&self, img: &str) -> bool {
        let Some(dir) = self.need_harness("image") else {
            return false;
        };
        let hb = self.conf.heartbeat;
        self.err(&format!(
            "testenv: COLD build of {img} — the tag is a hash of testenv/Containerfile"
        ));
        self.err("testenv: and deps.toml, so this VM has nothing to pull and must build it. Cold");
        self.err("testenv: builds compile a Go and a Rust toolchain from source and have taken");
        self.err(&format!(
            "testenv: close to twenty minutes; a heartbeat line follows at least every {hb}s —"
        ));
        self.err("testenv: silence past that means stuck, not slow.");
        self.reclaim_dead_builds();
        let name = reclaim::stage_name(self.host.pid(), self.host.now());
        let stage = self.conf.scratch_root.join(&name);
        let lock = stage.join(STAGE_LOCK);
        let lease = match self.host.hold(&lock) {
            Ok(l) => l,
            Err(why) => {
                self.err(&format!("testenv: could not lock the build stage: {why}"));
                return false;
            }
        };
        let _reaper = self.host.reap_after(&name);
        let context = stage.join("context");
        if let Err(why) = self.host.make_context(&dir, &context) {
            self.host.remove_tree(&stage);
            self.err(&format!(
                "testenv: could not stage the build context: {why}"
            ));
            return false;
        }
        let Some(_staged) = self.stage_spira_config(&dir, &context) else {
            self.host.remove_tree(&stage);
            // Both the sibling check and the on-demand build (stage_spira_config's own
            // fallback) failed: refuse now, with the reason already on stderr, rather than
            // run a podman build the Containerfile's own COPY step would only fail deep
            // inside, confusingly.
            self.err("testenv: refusing the image build — no spira-config to stage for doctor-check (see above)");
            return false;
        };
        if !self.stage_doctor_check_toml(&dir, &context) {
            self.host.remove_tree(&stage);
            self.err("testenv: refusing the image build — no config to stage for doctor-check (see above)");
            return false;
        }
        let Some(channel) = self.rust_channel(&dir) else {
            self.host.remove_tree(&stage);
            return false;
        };
        // The index's stamp hashes mtimes, which the context copy changes: left in, conf.sh
        // refuses it as stale. The directories it was derived from are in the context.
        self.host
            .remove(&context.join(spira_config::registry::INDEX_FILE));
        let log = self
            .conf
            .keep_log
            .clone()
            .unwrap_or_else(|| stage.join("build.log"));
        let tmp = stage.join("tmp");
        let start = self.host.now();
        let mut args = vec![s("build")];
        if !self.docker() {
            // Recorded on every working container, and in no layer's cache key.
            let mark = stage.join(STAGE_MARK);
            self.host.write(&mark, "");
            args.extend([s("--default-mounts-file"), mark.display().to_string()]);
        }
        args.extend([
            s("--build-arg"),
            format!("RUST_VERSION={channel}"),
            s("-t"),
            s(img),
            s("-f"),
            context.join("testenv/Containerfile").display().to_string(),
            context.display().to_string(),
        ]);
        let mut b = self.host.build(&args, &log, &tmp, &lease);
        let read_log =
            || String::from_utf8_lossy(&self.host.read(&log).unwrap_or_default()).into_owned();
        let rc = loop {
            if let Some(rc) = b.wait(Duration::from_secs(hb)) {
                break rc;
            }
            self.heartbeat(start, &read_log());
        };
        let text = read_log();
        self.host.release(&lock, lease);
        self.reclaim_ended(&name);
        if rc == 0 {
            if self.conf.keep_log.is_some() {
                self.host.remove(&log);
            }
            return true;
        }
        let lower = text.to_lowercase();
        if lower.contains("no space left on device") || text.contains("ENOSPC") {
            self.err(&format!(
                "testenv: image build failed — disk exhausted on this VM ({} free)",
                self.host.free_disk(&dir)
            ));
        } else {
            self.err(&format!(
                "testenv: image build failed — check Containerfile in {}",
                dir.join("testenv").display()
            ));
            for l in failing_step(&text).lines() {
                self.err(l);
            }
        }
        false
    }

    pub fn cmd_prune(&self, args: &[String]) -> i32 {
        let current = match args {
            [] => match self.image_tag() {
                Some(t) => self.image_ref(&t),
                None => return 1,
            },
            [flag, r] if flag == "--current" && !r.is_empty() => r.clone(),
            _ => {
                self.err("usage: testenv container prune [--current REF]");
                return 1;
            }
        };
        let landing = self.landing();
        self.with_store(|st| {
            st.prune_images(&current, &landing, None);
            st.sweep_target_volumes(self.conf.target_cap);
        });
        0
    }

    /// The conf that builds from `tree`'s own `spira/testenv/Containerfile`; the installed
    /// harness when `tree` carries none (a registered repository that is not this one).
    fn conf_for_tree(&self, tree: &Path) -> Conf {
        let own = self.host.is_file(&tree.join(HARNESS_MARKER));
        Conf {
            harness: own
                .then(|| tree.to_path_buf())
                .or_else(|| self.conf.harness.clone()),
            ..self.conf.clone()
        }
    }

    pub fn cmd_tag(&self) -> i32 {
        match self.image_tag() {
            Some(t) => {
                self.host.out(&t);
                0
            }
            None => 1,
        }
    }

    /// Present or pulled, never built: [`RC_IMAGE_NOT_READY`] when only a build would give it,
    /// [`RC_BACKEND_UNREACHABLE`] when the backend cannot say.
    pub fn cmd_image_no_build(&self) -> i32 {
        if self.host.engine(&sv(&["info"]), Io::Quiet).0 != 0 {
            self.err(&format!(
                "testenv: the {} container backend does not answer",
                self.host.backend().name()
            ));
            return RC_BACKEND_UNREACHABLE;
        }
        if self.image_tag().is_none() {
            return 1;
        }
        match self.acquire_image(false) {
            Some(i) => {
                self.host.out(&i);
                0
            }
            None => RC_IMAGE_NOT_READY,
        }
    }

    pub fn cmd_image(&self) -> i32 {
        match self.ensure_image() {
            Some(i) => {
                self.host.out(&i);
                0
            }
            None => 1,
        }
    }

    fn cmd_detach_reaper(&self, stage: &str) -> i32 {
        let started = self
            .host
            .current_exe()
            .ok_or_else(|| std::io::Error::other("cannot find this executable"))
            .and_then(|exe| reclaim::detach_reaper(&exe, stage));
        match started {
            Ok(()) => 0,
            Err(e) => {
                self.err(&format!("testenv: cannot start the reaper of {stage}: {e}"));
                1
            }
        }
    }

    /// Push under the closure hash; nothing floating is ever pushed.
    pub fn cmd_publish(&self) -> i32 {
        if self.conf.registry.is_empty() {
            self.err("testenv publish: SPIRA_TESTENV_REGISTRY is unset — nowhere to publish to");
            return 1;
        }
        let Some(img) = self.ensure_image() else {
            return 1;
        };
        let tag = img.rsplit(':').next().unwrap_or_default().to_string();
        let remote = self.remote_ref(&tag).unwrap_or_default();
        if !self.pq(&["tag", &img, &remote]) {
            self.err(&format!("testenv publish: could not tag {img} as {remote}"));
            return 1;
        }
        self.err(&format!("testenv: pushing {remote}"));
        // outside-door: an image publish, run only by workflows on GitHub's runners.
        if self.host.engine(&sv(&["push", &remote]), Io::ToStderr).0 != 0 {
            self.err("testenv publish: push failed");
            return 1;
        }
        self.host.out(&remote);
        0
    }

    fn owner_file(&self, name: &str) -> PathBuf {
        self.host.owner_dir().join(format!("{name}.owner"))
    }

    fn backend_record_file(&self, name: &str) -> PathBuf {
        self.host
            .owner_dir()
            .join(format!("{name}.container-backend.json"))
    }

    fn docker_daemon(&self) -> Option<String> {
        let Backend::Docker { endpoint } = self.host.backend() else {
            return None;
        };
        let (rc, info) = self.host.engine(&sv(&docker::INFO), Io::Quiet);
        (rc == 0)
            .then(|| docker::daemon_identity(endpoint, &info))
            .flatten()
    }

    /// The daemon and the ID `img` has on it, recorded as the check stage; the container
    /// is then started from that ID, never from the name that could move.
    fn resolve_docker_image(&self, name: &str, img: &str) -> Result<DockerImage, String> {
        let Some(daemon) = self.docker_daemon() else {
            return Err(
                "the docker daemon does not report its Name and DockerRootDir; refusing to start"
                    .into(),
            );
        };
        let (rc, id) = self.host.engine(
            &sv(&["image", "inspect", "--format", "{{.Id}}", img]),
            Io::Quiet,
        );
        let id = id.trim().to_string();
        if rc != 0 || id.is_empty() {
            return Err(format!(
                "cannot resolve {img} to an image ID on the docker daemon"
            ));
        }
        let found = DockerImage { daemon, id };
        self.append_backend_record(name, "check", img, &found)?;
        Ok(found)
    }

    /// The start stage: the daemon is the one the check found and the container holds the image ID the check resolved.
    fn record_started(&self, name: &str, found: &DockerImage) -> Result<(), String> {
        let daemon = self
            .docker_daemon()
            .unwrap_or_else(|| "one that reports no identity".into());
        if daemon != found.daemon {
            return Err(format!(
                "the docker daemon is {daemon}, not {} the check found",
                found.daemon
            ));
        }
        let (_, image) = self.host.engine(
            &sv(&["container", "inspect", "--format", "{{.Image}}", name]),
            Io::Quiet,
        );
        if image.trim() != found.id {
            return Err(format!(
                "{name} runs {}, not {} the check found",
                image.trim(),
                found.id
            ));
        }
        self.append_backend_record(name, "up", &found.id, found)
    }

    fn append_backend_record(
        &self,
        name: &str,
        stage: &str,
        image: &str,
        found: &DockerImage,
    ) -> Result<(), String> {
        let Backend::Docker { endpoint } = self.host.backend() else {
            return Ok(());
        };
        let file = self.backend_record_file(name);
        let mut text =
            String::from_utf8_lossy(&self.host.read(&file).unwrap_or_default()).into_owned();
        text.push_str(
            &serde_json::json!({
                "backend": "docker",
                "endpoint": endpoint,
                "stage": stage,
                "container": name,
                "image": image,
                "daemon_id": found.daemon,
                "image_id": found.id,
            })
            .to_string(),
        );
        text.push('\n');
        self.host.write(&file, &text);
        Ok(())
    }

    /// The file podman writes the container's id into, where the usage sampler names its scope from.
    fn cid_file(&self, name: &str) -> PathBuf {
        self.host.owner_dir().join(format!("{name}.cid"))
    }

    /// True when `target` is this process or an ancestor of it.
    fn caller_or_ancestor(&self, target: u32) -> bool {
        let mut pid = self.host.pid();
        let mut hops = 0;
        while pid != 0 && hops < 4096 {
            if pid == target {
                return true;
            }
            pid = self.host.ppid_of(pid).unwrap_or(0);
            hops += 1;
        }
        false
    }

    fn running_count(&self) -> Option<usize> {
        let (rc, out) = self.host.engine(
            &sv(&["ps", "-q", "--filter", &format!("label={TESTENV_LABEL}")]),
            Io::Quiet,
        );
        (rc == 0).then(|| out.lines().filter(|l| !l.trim().is_empty()).count())
    }

    /// Block until fewer than `max_concurrent` testenv containers run (0 disables), for at
    /// most `bound` seconds. Every wait says its length as `testenv: queue-wait=<n>s
    /// pool=container`, the line the gate sums into its queue field.
    pub fn admit(&self, bound: u64) -> bool {
        let max = self.conf.max_concurrent;
        if max <= 0 {
            return true;
        }
        let max = max as usize;
        let mut n = self.running_count().unwrap_or(0);
        if n < max {
            return true;
        }
        self.err(&format!(
            "testenv: {n} testenv containers already running (limit {max}) — queueing"
        ));
        let mut waited = 0;
        while n >= max {
            if waited >= bound {
                self.err(&format!(
                    "testenv: gave up waiting for a slot after {bound}s (still {n}/{max} running)"
                ));
                self.err(&format!("testenv: queue-wait={waited}s pool=container"));
                return false;
            }
            self.host.sleep(Duration::from_secs(self.conf.queue_poll));
            waited += self.conf.queue_poll;
            n = self.running_count().unwrap_or(0);
        }
        self.err(&format!(
            "testenv: slot free ({n}/{max} running) — starting"
        ));
        self.err(&format!("testenv: queue-wait={waited}s pool=container"));
        true
    }

    fn wait_for(&self, ticks: u32, args: &[&str]) -> bool {
        for _ in 0..ticks {
            if self.pq(args) {
                return true;
            }
            self.host.sleep(Duration::from_millis(500));
        }
        false
    }

    fn exec_out(&self, name: &str, argv: &[&str]) -> Option<String> {
        let mut a = vec!["exec", name];
        a.extend_from_slice(argv);
        let (rc, out) = self.host.engine(&sv(&a), Io::Quiet);
        (rc == 0).then_some(out)
    }

    fn kernel_task_ceiling_below(&self, limit: u64) -> Option<(&'static str, u64)> {
        [
            (
                "kernel.pid_max",
                format!("{}/kernel/pid_max", system_paths::PROC_SYS),
            ),
            (
                "kernel.threads-max",
                format!("{}/kernel/threads-max", system_paths::PROC_SYS),
            ),
        ]
        .into_iter()
        .find_map(|(key, path)| {
            let v = self.host.sysctl(&path)?.trim().parse::<u64>().ok()?;
            (v < limit).then_some((key, v))
        })
    }

    fn pair(cur: Option<String>, max: Option<String>, unbounded: &str) -> (String, String) {
        match (cur, max) {
            (Some(c), Some(m)) if !c.is_empty() && !m.is_empty() && m != unbounded => (c, m),
            _ => ("?".into(), "?".into()),
        }
    }

    fn pids_pressure(&self, name: &str) -> (String, String) {
        let out = self.exec_out(
            name,
            &[
                "cat",
                &format!("{}/pids.current", system_paths::SYS_FS_CGROUP),
                &format!("{}/pids.max", system_paths::SYS_FS_CGROUP),
            ],
        );
        let Some(out) = out else {
            return ("?".into(), "?".into());
        };
        let mut l = out.lines();
        Self::pair(
            l.next().map(|v| v.trim().to_string()),
            l.next().map(|v| v.trim().to_string()),
            "max",
        )
    }

    fn slice_pressure(&self, name: &str) -> (String, String) {
        let slice = format!("user-{SPIRA_UID}.slice");
        let Some(out) = self.exec_out(
            name,
            &[
                "systemctl",
                "show",
                &slice,
                "-p",
                "TasksCurrent",
                "-p",
                "TasksMax",
            ],
        ) else {
            return ("?".into(), "?".into());
        };
        let field = |k: &str| {
            out.lines()
                .find_map(|l| l.strip_prefix(k))
                .map(|v| v.trim().to_string())
        };
        Self::pair(field("TasksCurrent="), field("TasksMax="), "infinity")
    }

    fn keyring_pressure(&self, name: &str) -> (String, String) {
        let cur = self
            .exec_out(
                name,
                &["sh", "-c", &format!("wc -l < {}/keys", system_paths::PROC)],
            )
            .map(|v| v.trim().to_string());
        let max = self
            .exec_out(
                name,
                &[
                    "cat",
                    &format!("{}/kernel/keys/maxkeys", system_paths::PROC_SYS),
                ],
            )
            .map(|v| v.trim().to_string());
        Self::pair(cur, max, "\u{0}")
    }

    /// Measure the three candidates and name the one closest to its cap (sp-cvle7).
    pub fn diagnose_boot_failure(&self, name: &str) {
        let (pu, pm) = self.pids_pressure(name);
        let (tu, tm) = self.slice_pressure(name);
        let (ku, km) = self.keyring_pressure(name);
        self.err(&format!(
            "testenv: resource check for {name} — pids {pu}/{pm}, user-{SPIRA_UID}.slice tasks {tu}/{tm}, keyring {ku}/{km}"
        ));
        let mut best: Option<(u64, String)> = None;
        for (n, u, m) in [
            ("pids", &pu, &pm),
            ("user-slice-tasks", &tu, &tm),
            ("keyring", &ku, &km),
        ] {
            let (Ok(uv), Ok(mv)) = (u.parse::<u64>(), m.parse::<u64>()) else {
                continue;
            };
            if mv == 0 {
                continue;
            }
            let pct = uv * 100 / mv;
            if best.as_ref().is_none_or(|(b, _)| pct > *b) {
                best = Some((pct, format!("{n} ({u}/{m}, {pct}%)")));
            }
        }
        match best {
            Some((pct, label)) if pct >= 90 => {
                self.err(&format!("testenv: exhausted resource for {name} — {label}"))
            }
            Some((_, label)) => self.err(&format!(
                "testenv: no candidate resource for {name} is near its cap (closest: {label}) — inconclusive"
            )),
            None => self.err(&format!(
                "testenv: could not measure any candidate resource for {name} — container unreachable"
            )),
        }
    }

    pub fn cmd_up(&self, args: &[String]) -> i32 {
        let mut name = s(DEFAULT_NAME);
        let mut checkout: Option<String> = None;
        let mut queue_bound = self.conf.queue_timeout;
        let mut build = true;
        let mut pids_limit = self.conf.pids_limit;
        let mut memory: Option<String> = None;
        let mut target_volume: Option<String> = None;
        let mut testdb_cache: Option<String> = None;
        let mut id_file: Option<PathBuf> = None;
        let mut state_volume = false;
        let mut nested = false;
        let mut i = 0;
        while i < args.len() {
            if args[i] == "--no-build" {
                build = false;
                i += 1;
                continue;
            }
            if args[i] == "--state-volume" {
                state_volume = true;
                i += 1;
                continue;
            }
            if args[i] == "--nested-containers" {
                nested = true;
                i += 1;
                continue;
            }
            match (args[i].as_str(), args.get(i + 1)) {
                ("--queue-timeout", Some(v)) => match v.parse() {
                    Ok(n) => queue_bound = n,
                    Err(_) => {
                        self.err(&format!("testenv up: --queue-timeout is not a number: {v}"));
                        return 1;
                    }
                },
                ("--pids-limit", Some(v)) if v.parse::<u64>().is_ok_and(|n| n > 0) => {
                    pids_limit = v.parse().unwrap_or(pids_limit)
                }
                ("--memory", Some(v)) if !v.is_empty() => memory = Some(v.clone()),
                ("--cargo-target-volume", Some(v)) if !v.is_empty() => {
                    target_volume = Some(v.clone())
                }
                ("--testdb-cache", Some(v)) if !v.is_empty() => testdb_cache = Some(v.clone()),
                ("--id-file", Some(v)) if !v.is_empty() => id_file = Some(PathBuf::from(v)),
                ("--name", Some(v)) => name = v.clone(),
                ("--checkout", Some(v)) => checkout = Some(v.clone()),
                (a, _) => {
                    self.err(&format!("testenv up: unknown argument: {a}"));
                    return 1;
                }
            }
            i += 2;
        }
        let checkout = match checkout
            .or_else(|| self.conf.harness.as_ref().map(|h| h.display().to_string()))
        {
            Some(c) => c,
            None => {
                self.need_harness("up");
                return 1;
            }
        };
        if self.container_exists(&name) {
            self.err(&format!("testenv: {name} already exists; nothing to do"));
            return 0;
        }
        let conf = self.conf_for_tree(Path::new(&checkout));
        let Some(img) = (Driver {
            host: self.host,
            conf: &conf,
        })
        .acquire_image(build) else {
            return if build { 1 } else { RC_IMAGE_NOT_READY };
        };
        if !self.admit(queue_bound) {
            return RC_QUEUE;
        }
        if target_volume.is_some() {
            self.with_store(|st| st.sweep_target_volumes(self.conf.target_cap));
        }
        // sp-e5v53-3: a checkout whose build directories are themselves symlinks elsewhere
        // (a gate tree's `target/{release,debug,tree-tools}`, gate/src/target.rs's
        // tmpfs root) needs that elsewhere mounted too — the bind mount below preserves the
        // symlink as a symlink, and nothing outside the checkout is otherwise visible once
        // inside the container, so a suite built through it "was not built" from in here.
        // Empty, and this is one volume line fewer, for every ordinary (non-gate) worktree.
        let target_dir = Path::new(&checkout).join("target");
        let extra_mounts: Vec<String> = self
            .host
            .symlinked_targets(&target_dir)
            .into_iter()
            .flat_map(|p| [s("--volume"), format!("{}:{}:z", p.display(), p.display())])
            .chain(
                self.host
                    .linked_git_common_dir(Path::new(&checkout))
                    .into_iter()
                    .flat_map(|p| [s("--volume"), format!("{}:{}:ro", p.display(), p.display())]),
            )
            .collect();
        let network = match self.fixture_network() {
            Ok(n) => n,
            Err(why) => {
                self.err(&format!("testenv: {why}"));
                return 1;
            }
        };
        if let Some((key, ceiling)) = self.kernel_task_ceiling_below(pids_limit) {
            self.err(&format!(
                "testenv: {key} is {ceiling}, below the container pids limit {}; raising the container limit alone does nothing — raise {key} or lower the limit",
                pids_limit
            ));
            return 1;
        }
        let init_options: Vec<String> = if self.docker() {
            [
                "--tmpfs",
                system_paths::RUN,
                "--tmpfs",
                &format!("{}/lock", system_paths::RUN),
                "--tmpfs",
                system_paths::TMP,
                "-e",
                "container=docker",
            ]
            .map(s)
            .into()
        } else {
            vec![s("--systemd=true")]
        };
        let mut img = img;
        let mut fixture_image = None;
        if self.docker() {
            match self.resolve_docker_image(&name, &img) {
                Ok(found) => {
                    img = found.id.clone();
                    fixture_image = Some(found);
                }
                Err(why) => {
                    self.err(&format!("testenv: {why}"));
                    return 1;
                }
            }
        }
        // podman refuses a cidfile that exists.
        let own_cid = self.cid_file(&name);
        self.host.remove(&own_cid);
        if id_file.is_none() && self.conf.record_up {
            if let Some(pass) = &self.conf.pass_home {
                use spira_config::pass_fixtures as records;
                match records::create(pass, &name, self.host.parent_pid(), self.host.backend()) {
                    Ok(record) => id_file = Some(records::cid_file(&record)),
                    Err(e) => {
                        self.err(&format!(
                            "testenv: cannot record {name} under the pass's home: {e}"
                        ));
                        return 1;
                    }
                }
            }
        }
        // A pass's record takes the ID from the client itself, as soon as the container exists.
        let cid = id_file.unwrap_or_else(|| own_cid.clone());
        self.host.remove(&cid);
        let run: Vec<String> = [
            s("run"),
            s("-d"),
            s("--name"),
            name.clone(),
            s("--cidfile"),
            cid.display().to_string(),
        ]
        .into_iter()
        .chain(init_options)
        .chain([
            s(crate::runtime::PIDS_LIMIT_FLAG),
            pids_limit.to_string(),
            s("--network"),
            s(network),
            s("--label"),
            s(TESTENV_LABEL),
            s("--volume"),
            format!("{checkout}:{CONTAINER_CHECKOUT}:z"),
        ])
        .chain(self.conf.security.args(self.host.backend()))
        // For a caller that runs containers inside this one: the inner network needs a tap
        // device, and the runtime's sethostname is refused by the default seccomp profile
        // without CAP_SYS_ADMIN.
        .chain(
            nested
                .then(|| {
                    [
                        s("--device"),
                        s(system_paths::DEV_NET_TUN),
                        s("--security-opt"),
                        s("seccomp=unconfined"),
                    ]
                })
                .into_iter()
                .flatten(),
        )
        .chain(self.conf.cpus.iter().flat_map(|c| [s("--cpus"), c.clone()]))
        .chain(memory.iter().flat_map(|m| [s("--memory"), m.clone()]))
        .chain(extra_mounts)
        .chain(
            target_volume
                .iter()
                .flat_map(|v| [s("--volume"), format!("{v}:{CONTAINER_CARGO_TARGET}")]),
        )
        .chain(
            state_volume
                .then(|| [s("--volume"), format!("{name}-state:{CONTAINER_USER_DATA}")])
                .into_iter()
                .flatten(),
        )
        .chain(testdb_cache.iter().flat_map(|c| {
            [
                s("--volume"),
                format!("{c}:{}:ro", crate::fixture::CONTAINER_TESTDB_CACHE),
            ]
        }))
        .chain([
            s("--volume"),
            format!("{name}-cargo-reg:{CONTAINER_CARGO}/registry"),
            s("--volume"),
            format!("{name}-cargo-git:{CONTAINER_CARGO}/git"),
            img,
        ])
        .collect();
        let throwaway = target_volume
            .iter()
            .cloned()
            .chain(state_volume.then(|| format!("{name}-state")))
            .chain([format!("{name}-cargo-reg"), format!("{name}-cargo-git")]);
        for v in throwaway {
            self.pq(&["volume", "create", "--label", THROWAWAY_LABEL, &v]);
        }
        let ran = self.host.engine(&run, Io::Loud).0;
        if cid != own_cid {
            if let Some(id) = self.host.read(&cid) {
                self.host.write(&own_cid, &String::from_utf8_lossy(&id));
            }
        }
        if ran != 0 {
            self.err(&format!(
                "testenv: {} run {name} failed",
                self.host.backend().name()
            ));
            return 1;
        }
        if let Some(found) = &fixture_image {
            if let Err(why) = self.record_started(&name, found) {
                self.err(&format!("testenv: {why}"));
                self.pq(&["rm", "-f", &name]);
                self.host.remove(&self.backend_record_file(&name));
                return 1;
            }
        }
        // First writer wins: a caller (the runner) may already have claimed it.
        let owner = self.owner_file(&name);
        if !self.host.is_file(&owner) {
            self.host
                .write(&owner, &format!("{}\n", self.host.parent_pid()));
        }
        let mut attempt = 0;
        while !self.wait_for(
            self.conf.basic_wait_ticks,
            &["exec", &name, "systemctl", "is-active", "basic.target"],
        ) {
            if attempt < 1 {
                attempt += 1;
                self.err(&format!(
                    "testenv: systemd basic.target startup attempt {attempt} failed; retrying after {}s",
                    self.conf.basic_retry_sleep
                ));
                self.host
                    .sleep(Duration::from_secs(self.conf.basic_retry_sleep));
                continue;
            }
            self.err(&format!(
                "testenv: system systemd did not reach basic.target after {} attempt(s)",
                attempt + 1
            ));
            self.diagnose_boot_failure(&name);
            self.pq(&["stop", &name]);
            self.pq(&["rm", &name]);
            return 1;
        }
        let unit = format!("user@{SPIRA_UID}.service");
        // systemd 259's logind refuses a caller that rootless Docker started (EUNATCH); the unit starts all the same.
        if !self.pq(&["exec", &name, "loginctl", "enable-linger", SPIRA_USER]) {
            self.pq(&["exec", &name, "systemctl", "start", &unit]);
        }
        self.pq(&[
            "exec",
            &name,
            "git",
            "config",
            "--system",
            "--add",
            "safe.directory",
            CONTAINER_CHECKOUT,
        ]);
        // The cargo volumes' mountpoints are created root-owned; chown once, when wrong (D21).
        let uid = SPIRA_UID.to_string();
        self.pq(&[
            "exec",
            &name,
            "bash",
            "-c",
            "mkdir -p \"$1/target\" 2>/dev/null\n    for d in \"$1\" \"$1/registry\" \"$1/git\" \"$1/target\"; do\n        [ -d \"$d\" ] || continue\n        [ \"$(stat -c %u \"$d\" 2>/dev/null)\" = \"$2\" ] || chown -R \"$2:$2\" \"$d\"\n    done",
            "_",
            CONTAINER_CARGO,
            &uid,
        ]);
        if self.wait_for(20, &["exec", &name, "systemctl", "is-active", &unit]) {
            self.err(&format!(
                "testenv: user@{SPIRA_UID}.service active; systemctl --user ready"
            ));
        } else {
            self.err(&format!(
                "testenv: WARNING user@{SPIRA_UID}.service did not start"
            ));
            self.err(
                "testenv: probe exits non-zero; use SPIRA_SYSTEMCTL stub for systemctl --user",
            );
        }
        0
    }

    pub fn cmd_down(&self, args: &[String]) -> i32 {
        let mut name = s(DEFAULT_NAME);
        let (mut volumes, mut force, mut no_grace) = (false, false, false);
        let mut volumes_of: Option<String> = None;
        let mut i = 0;
        while i < args.len() {
            match (args[i].as_str(), args.get(i + 1)) {
                ("--name", Some(v)) => {
                    name = v.clone();
                    i += 1;
                }
                // The volumes are named for the container's original name, not the one a
                // detached teardown renamed it to (sp-ikh6qw).
                ("--volumes-of", Some(v)) => {
                    volumes_of = Some(v.clone());
                    i += 1;
                }
                ("--volumes", _) => volumes = true,
                ("--no-grace", _) => no_grace = true,
                ("--force-foreign", _) => force = true,
                (a, _) => {
                    self.err(&format!("testenv down: unknown argument: {a}"));
                    return 1;
                }
            }
            i += 1;
        }
        let owner = self.owner_file(&name);
        if !force && self.host.is_file(&owner) {
            let text =
                String::from_utf8_lossy(&self.host.read(&owner).unwrap_or_default()).into_owned();
            if let Ok(pid) = text.trim().parse::<u32>() {
                if pid != 0 && self.host.pid_live(pid) && !self.caller_or_ancestor(pid) {
                    self.err(&format!(
                        "testenv down: {name} is owned by pid {pid} (not this process or an ancestor of it)"
                    ));
                    self.err(
                        "testenv down: refusing — pass --force-foreign to tear it down anyway",
                    );
                    return 1;
                }
            }
        }
        if no_grace {
            // A batch's container holds nothing worth a clean shutdown: its results are
            // already on the host. `stop`'s grace was most of a 33 s teardown (sp-ikh6qw).
            if self.docker() {
                self.pq(&["rm", "-f", &name]);
            } else {
                self.pq(&["rm", "-f", "-t", "0", &name]);
            }
        } else {
            self.pq(&["stop", &name]);
            self.pq(&["rm", &name]);
        }
        // A failed teardown keeps the owner file, so an orphan sweep can still find both.
        if !self.container_exists(&name) {
            self.host.remove(&owner);
            self.host.remove(&self.cid_file(&name));
            self.host.remove(&self.backend_record_file(&name));
        }
        self.forget_pass_records(&name);
        if let Some(base) = volumes_of.as_deref().or(volumes.then_some(name.as_str())) {
            self.pq(&["volume", "rm", &format!("{base}-cargo-reg")]);
            self.pq(&["volume", "rm", &format!("{base}-cargo-git")]);
            self.pq(&["volume", "rm", &format!("{base}-state")]);
        }
        0
    }

    /// Drops the pass's records of `name` whose container the daemon answers it no longer holds.
    fn forget_pass_records(&self, name: &str) {
        use spira_config::pass_fixtures as records;
        let Some(pass) = &self.conf.pass_home else {
            return;
        };
        for record in records::all(pass).unwrap_or_default() {
            // Another daemon's answer says nothing about this record; the reaper asks its own.
            let ours = records::daemon(&record).is_ok_and(|d| d == *self.host.backend());
            if records::container(&record) != name || !ours {
                continue;
            }
            let filter = match records::id(&record) {
                Ok(Some(id)) => format!("id={id}"),
                Ok(None) if self.docker() => format!("name=^/{name}$"),
                Ok(None) => format!("name=^{name}$"),
                Err(_) => continue,
            };
            // A query that lists nothing and succeeds is an answer; a failed one is not.
            let (rc, listed) = self
                .host
                .engine(&sv(&["ps", "-a", "-q", "--filter", &filter]), Io::Quiet);
            if rc == 0 && listed.trim().is_empty() {
                if let Err(e) = records::remove(&record) {
                    self.err(&format!("testenv: cannot drop {}: {e}", record.display()));
                }
            }
        }
    }

    pub fn exec_args(name: &str, user: &str, cmd: &[String]) -> Vec<String> {
        let mut a = vec![s("exec"), s("--user"), s(user)];
        if user == SPIRA_USER {
            let rt = user_runtime();
            for kv in [
                format!("XDG_RUNTIME_DIR={rt}"),
                format!("DBUS_SESSION_BUS_ADDRESS=unix:path={rt}/bus"),
                format!("CARGO_HOME={CONTAINER_CARGO}"),
                format!("CARGO_TARGET_DIR={CONTAINER_CARGO_TARGET}"),
            ] {
                a.push(s("-e"));
                a.push(kv);
            }
        }
        a.push(s(name));
        a.extend(cmd.iter().cloned());
        a
    }

    pub fn cmd_exec(&self, args: &[String]) -> i32 {
        let mut name = s(DEFAULT_NAME);
        let mut user = s("root");
        let mut i = 0;
        while i < args.len() {
            match args[i].as_str() {
                "--name" if i + 1 < args.len() => {
                    name = args[i + 1].clone();
                    i += 2;
                }
                "--user" if i + 1 < args.len() => {
                    user = args[i + 1].clone();
                    i += 2;
                }
                "--" => {
                    i += 1;
                    break;
                }
                a if a.starts_with('-') => {
                    self.err(&format!("testenv exec: unknown option: {a}"));
                    return 1;
                }
                _ => break,
            }
        }
        let cmd = &args[i..];
        if cmd.is_empty() {
            self.err("testenv exec: command required");
            return 1;
        }
        self.host.exec_replace(&Self::exec_args(&name, &user, cmd))
    }

    /// Prints the name of every running container on the selected backend; 1 when it cannot list them.
    pub fn cmd_running(&self) -> i32 {
        let (rc, out) = self
            .host
            .engine(&sv(&["ps", "--format", "{{.Names}}"]), Io::Quiet);
        if rc != 0 {
            self.err(&format!(
                "testenv running: the {} backend did not list its containers (rc={rc})",
                self.host.backend().name()
            ));
            return 1;
        }
        for name in out.lines().map(str::trim).filter(|l| !l.is_empty()) {
            self.host.out(name);
        }
        0
    }

    pub fn cmd_probe(&self, args: &[String]) -> i32 {
        let mut name = s(DEFAULT_NAME);
        let mut i = 0;
        while i < args.len() {
            match (args[i].as_str(), args.get(i + 1)) {
                ("--name", Some(v)) => name = v.clone(),
                (a, _) => {
                    self.err(&format!("testenv probe: unknown argument: {a}"));
                    return 1;
                }
            }
            i += 2;
        }
        let unit = format!("user@{SPIRA_UID}.service");
        let rt = format!("XDG_RUNTIME_DIR={}", user_runtime());
        let ok = self.pq(&["exec", &name, "systemctl", "is-active", &unit])
            && self.pq(&[
                "exec",
                "--user",
                SPIRA_USER,
                "-e",
                &rt,
                &name,
                "systemctl",
                "--user",
                "is-active",
                "default.target",
            ]);
        i32::from(!ok)
    }

    pub fn dispatch(&self, args: &[String]) -> i32 {
        let rest = args.get(1..).unwrap_or(&[]);
        if let (Some(verb @ ("tag" | "image")), Some(flags)) =
            (args.first().map(String::as_str), tree_flags(rest))
        {
            let TreeFlags {
                tree,
                keep,
                no_build,
                retain,
            } = flags;
            let usable = !tree.is_empty()
                && keep.is_none_or(|k| !k.is_empty() && verb == "image")
                && (!no_build || verb == "image")
                && (retain.is_empty() || verb == "image")
                && retain.iter().all(|r| !r.is_empty());
            if usable {
                let mut conf = self.conf_for_tree(Path::new(tree));
                conf.keep_log = keep.map(PathBuf::from);
                conf.retain = retain.into_iter().cloned().collect();
                let d = Driver {
                    host: self.host,
                    conf: &conf,
                };
                return match (verb, no_build) {
                    ("tag", _) => d.cmd_tag(),
                    (_, true) => d.cmd_image_no_build(),
                    _ => d.cmd_image(),
                };
            }
        }
        match args.first().map(String::as_str) {
            Some("up") => self.cmd_up(rest),
            Some(reclaim::DETACH_VERB) if rest.len() == 1 => self.cmd_detach_reaper(&rest[0]),
            Some(reclaim::REAP_VERB) if rest.len() == 1 => self.cmd_reap(&rest[0]),
            Some("down") => self.cmd_down(rest),
            Some("exec") => self.cmd_exec(rest),
            Some("probe") => self.cmd_probe(rest),
            Some("running") if rest.is_empty() => self.cmd_running(),
            Some("tag") if rest.is_empty() => self.cmd_tag(),
            Some("image") if rest.is_empty() => self.cmd_image(),
            Some("publish") => self.cmd_publish(),
            Some("prune") => self.cmd_prune(rest),
            _ => {
                for l in USAGE {
                    self.err(l);
                }
                1
            }
        }
    }
}

struct TreeFlags<'a> {
    tree: &'a String,
    keep: Option<&'a String>,
    no_build: bool,
    retain: Vec<&'a String>,
}

/// `--tree PATH [--keep-log FILE | --no-build] [--retain REF]...`, the flags in any order.
fn tree_flags(rest: &[String]) -> Option<TreeFlags<'_>> {
    let (mut tree, mut keep, mut no_build, mut retain) = (None, None, false, Vec::new());
    let mut i = 0;
    while i < rest.len() {
        match (rest[i].as_str(), rest.get(i + 1)) {
            ("--tree", Some(v)) if tree.is_none() => tree = Some(v),
            ("--keep-log", Some(v)) if keep.is_none() && !no_build => keep = Some(v),
            ("--retain", Some(v)) => retain.push(v),
            ("--no-build", _) if keep.is_none() && !no_build => {
                no_build = true;
                i += 1;
                continue;
            }
            _ => return None,
        }
        i += 2;
    }
    Some(TreeFlags {
        tree: tree?,
        keep,
        no_build,
        retain,
    })
}

pub use spira_config::recipe::{failing_step, is_step_header};

/// The `executable` cargo reports for the binary target `name`, from
/// `--message-format=json-render-diagnostics` output: wherever the target directory is.
pub fn executable_from_cargo_json(stdout: &str, name: &str) -> Option<PathBuf> {
    stdout.lines().rev().find_map(|l| {
        let v: serde_json::Value = serde_json::from_str(l).ok()?;
        if v["reason"] != "compiler-artifact" || v["target"]["name"] != name {
            return None;
        }
        v["executable"].as_str().map(PathBuf::from)
    })
}

/// `git archive` of the files the image tag hashes, at `rev` of the repository at `repo`, into `into`.
fn extract_closure(repo: &str, rev: &str, into: &Path) -> Result<(), String> {
    // batch-job: archives three files of a local repository, bounded by git itself
    let mut archive = std::process::Command::new("git")
        .args([
            "-C",
            repo,
            "archive",
            "--format=tar",
            rev,
            "spira/testenv/Containerfile",
            "spira/deps.toml",
            "rust-toolchain.toml",
        ])
        .stdout(std::process::Stdio::piped())
        .counted()
        .spawn()
        .map_err(|e| format!("git archive: {e}"))?;
    let out = archive.stdout.take().ok_or("git archive: no stdout")?;
    // batch-job: unpacks that archive
    let st = std::process::Command::new("tar")
        .arg("-x")
        .arg("-C")
        .arg(into)
        .stdin(out)
        .counted()
        .status()
        .map_err(|e| format!("tar: {e}"))?;
    if !archive.wait().map_err(|e| e.to_string())?.success() || !st.success() {
        return Err(format!("cannot read the image closure of {rev} in {repo}"));
    }
    Ok(())
}

/// The real host.
pub struct RealHost {
    pub scratch_root: PathBuf,
    pub backend: Backend,
}

struct RealBuild(std::process::Child);

impl Build for RealBuild {
    fn wait(&mut self, d: Duration) -> Option<i32> {
        let end = std::time::Instant::now() + d;
        loop {
            match self.0.try_wait() {
                Ok(Some(st)) => return Some(st.code().unwrap_or(1)),
                Ok(None) => {}
                Err(_) => return Some(1),
            }
            if std::time::Instant::now() >= end {
                return None;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }
}

struct FailedBuild;

impl Build for FailedBuild {
    fn wait(&mut self, _: Duration) -> Option<i32> {
        Some(127)
    }
}

/// Bytes as `df -h`/`free -h` print them: one decimal under 10, binary units.
pub fn human(bytes: u64) -> String {
    let units = ["B", "K", "M", "G", "T", "P"];
    let mut v = bytes as f64;
    let mut u = 0;
    while v >= 1024.0 && u < units.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 {
        format!("{bytes}B")
    } else if v < 10.0 {
        format!("{v:.1}{}", units[u])
    } else {
        format!("{v:.0}{}", units[u])
    }
}

impl RealHost {
    /// The command for `<engine> <args>` on the selected backend: podman with `TMPDIR` on the
    /// scratch root, or the docker client bound to the declared endpoint alone.
    pub fn engine_command(&self, args: &[String]) -> Result<std::process::Command, String> {
        match &self.backend {
            Backend::Podman => {
                let mut c = crate::util::podman_command(&self.scratch_root)?;
                c.args(args);
                Ok(c)
            }
            Backend::Docker { endpoint } => {
                Ok(crate::docker::ProcDocker::new(endpoint, &self.scratch_root)?.command(args))
            }
        }
    }
}

impl Host for RealHost {
    fn backend(&self) -> &Backend {
        &self.backend
    }

    fn engine(&self, args: &[String], io: Io) -> (i32, String) {
        use std::process::Stdio;
        let mut c = match self.engine_command(args) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("testenv: {e}");
                return (127, String::new());
            }
        };
        c.stdin(Stdio::null());
        // `podman run`/`up` starts conmon, which daemonizes and outlives this call; it must
        // never inherit a caller's lock fd this process did not open itself (sp-ohwg7).
        crate::util::close_inherited_fds(&mut c);
        match io {
            Io::Quiet => {
                c.stderr(Stdio::null());
                match c.counted().output() {
                    Ok(o) => (
                        o.status.code().unwrap_or(1),
                        String::from_utf8_lossy(&o.stdout).into_owned(),
                    ),
                    Err(_) => (127, String::new()),
                }
            }
            Io::Loud => {
                c.stdout(Stdio::null());
                (
                    c.counted()
                        .status()
                        .map(|s| s.code().unwrap_or(1))
                        .unwrap_or(127),
                    String::new(),
                )
            }
            Io::ToStderr => {
                let err = std::io::stderr()
                    .as_fd()
                    .try_clone_to_owned()
                    .map(Stdio::from);
                c.stdout(err.unwrap_or(Stdio::null()));
                (
                    c.counted()
                        .status()
                        .map(|s| s.code().unwrap_or(1))
                        .unwrap_or(127),
                    String::new(),
                )
            }
        }
    }

    fn build(&self, args: &[String], log: &Path, tmp: &Path, lease: &Lease) -> Box<dyn Build + '_> {
        if std::fs::create_dir_all(tmp).is_err() {
            return Box::new(FailedBuild);
        }
        let Ok(f) = std::fs::File::create(log) else {
            return Box::new(FailedBuild);
        };
        let Ok(g) = f.try_clone() else {
            return Box::new(FailedBuild);
        };
        let mut c = match &self.backend {
            Backend::Podman => podman_build_command(args, f, g, tmp),
            Backend::Docker { .. } => match self.engine_command(args) {
                Ok(mut c) => {
                    c.stdin(std::process::Stdio::null()).stdout(f).stderr(g);
                    crate::util::close_inherited_fds(&mut c);
                    c
                }
                Err(_) => return Box::new(FailedBuild),
            },
        };
        // As stdin the lock outlives the fd sweep above; an empty file reads as no input.
        if let Some(lock) = &lease.0 {
            let Ok(lock) = lock.try_clone() else {
                return Box::new(FailedBuild);
            };
            c.stdin(lock);
        }
        match c.counted().spawn() {
            Ok(c) => Box::new(RealBuild(c)),
            Err(_) => Box::new(FailedBuild),
        }
    }

    fn exec_replace(&self, args: &[String]) -> i32 {
        let mut c = match self.engine_command(args) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("testenv exec: {e}");
                return 127;
            }
        };
        // A true exec, not a fork: pre_exec still runs, in this process, right before it —
        // the one chance to drop any inherited lock fd before podman (and conmon, if this
        // is a `run`) takes over this process's image (sp-ohwg7).
        crate::util::close_inherited_fds(&mut c);
        use std::os::unix::process::CommandExt;
        let e = c.exec();
        eprintln!("testenv exec: {}: {e}", self.backend.name());
        127
    }

    fn read(&self, p: &Path) -> Option<Vec<u8>> {
        std::fs::read(p).ok()
    }
    fn is_file(&self, p: &Path) -> bool {
        p.is_file()
    }
    fn write(&self, p: &Path, s: &str) {
        let _ = std::fs::write(p, s);
    }
    fn remove(&self, p: &Path) {
        let _ = std::fs::remove_file(p);
    }
    fn copy_file(&self, from: &Path, to: &Path) -> Result<(), String> {
        if let Some(parent) = to.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
        }
        let real =
            std::fs::canonicalize(from).map_err(|e| format!("resolve {}: {e}", from.display()))?;
        let _ = std::fs::remove_file(to);
        std::fs::copy(&real, to)
            .map_err(|e| format!("copy {} -> {}: {e}", real.display(), to.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(to, std::fs::Permissions::from_mode(0o755));
        }
        Ok(())
    }
    fn current_exe(&self) -> Option<PathBuf> {
        std::env::current_exe().ok()
    }
    fn build_spira_config(&self, repo_root: &Path) -> Option<PathBuf> {
        // batch-job: cargo runs for as long as its work does
        let out = std::process::Command::new("cargo")
            .args([
                "build",
                "--release",
                "-p",
                "spira-config",
                "--message-format=json-render-diagnostics",
            ])
            .envs(spira_config::build::cargo_home_env_from_process())
            .current_dir(repo_root)
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::inherit())
            .counted()
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let bin =
            executable_from_cargo_json(&String::from_utf8_lossy(&out.stdout), "spira-config")?;
        bin.is_file().then_some(bin)
    }
    fn landing_closure(&self) -> Option<Result<PathBuf, String>> {
        let env = |k: &str| std::env::var(k).ok();
        let home = crate::run::Harness::locate(&env)
            .map(|h| h.root)
            .unwrap_or_default();
        let reg = spira_config::repos::Registry::from_env(std::env::vars().collect(), &home);
        let root = reg.root("")?;
        Some((|| {
            let landref = spira_config::repos::landref_explained(&reg, "")?;
            let scratch =
                std::env::temp_dir().join(format!("testenv-landing.{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&scratch);
            std::fs::create_dir_all(&scratch).map_err(|e| e.to_string())?;
            let r = extract_closure(&root, &landref, &scratch);
            if r.is_err() {
                let _ = std::fs::remove_dir_all(&scratch);
            }
            r.map(|()| scratch)
        })())
    }
    fn make_context(&self, src: &Path, dest: &Path) -> Result<(), String> {
        std::fs::create_dir_all(dest).map_err(|e| format!("mkdir {}: {e}", dest.display()))?;
        // batch-job: cp runs for as long as its work does
        let copied = std::process::Command::new("cp")
            .arg("-R")
            .arg("--no-preserve=mode,ownership")
            .arg(src.join("."))
            .arg(dest)
            .counted()
            .status();
        if !matches!(copied, Ok(st) if st.success()) {
            self.remove_tree(dest);
            return Err(format!("copy {} -> {}", src.display(), dest.display()));
        }
        Ok(())
    }
    fn hold(&self, lock: &Path) -> Result<Lease, String> {
        let say = |e: std::io::Error| format!("{}: {e}", lock.display());
        if let Some(dir) = lock.parent() {
            std::fs::create_dir_all(dir).map_err(say)?;
        }
        let taking = lock.with_extension("taking");
        let file = crate::worktree::try_lock(&taking)
            .ok_or_else(|| format!("{}: cannot be locked", taking.display()))?;
        std::fs::rename(&taking, lock).map_err(say)?;
        Ok(Lease(Some(file)))
    }
    fn release(&self, _: &Path, lease: Lease) {
        drop(lease);
    }
    fn reap_after(&self, stage: &str) -> Watch {
        let say = |line: &str| self.err(line);
        self.current_exe()
            .ok_or_else(|| "cannot find this executable".to_string())
            .and_then(|exe| reclaim::start_reaper(&exe, &self.scratch_root, stage, &say))
            .unwrap_or_else(|why| {
                self.err(&format!(
                    "testenv: cannot start the reaper ({why}) — a killed build waits for the next cold build"
                ));
                Watch::default()
            })
    }
    fn await_build_end(&self, lock: &Path) {
        reclaim::await_build_end(lock);
    }
    fn held(&self, lock: &Path) -> Option<bool> {
        lock.is_file()
            .then(|| crate::worktree::try_lock(lock).is_none())
    }
    fn subdirs(&self, root: &Path) -> Vec<String> {
        let Ok(entries) = std::fs::read_dir(root) else {
            return Vec::new();
        };
        let mut out: Vec<String> = entries
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .filter_map(|e| e.file_name().into_string().ok())
            .collect();
        out.sort();
        out
    }
    fn remove_tree(&self, p: &Path) {
        match &self.backend {
            // A killed buildah leaves unreadable mount points and mapped users' files.
            Backend::Podman => {
                let root = self.scratch_root.clone();
                let podman = move || crate::util::podman_command(&root);
                (crate::runtime::tree_remover_through(podman))(p);
            }
            Backend::Docker { .. } => {
                let _ = std::fs::remove_dir_all(p);
            }
        }
    }
    fn sleep(&self, d: Duration) {
        std::thread::sleep(d)
    }
    fn now(&self) -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    }
    fn pid(&self) -> u32 {
        std::process::id()
    }
    fn parent_pid(&self) -> u32 {
        std::os::unix::process::parent_id()
    }
    fn pid_live(&self, pid: u32) -> bool {
        spira_config::proc_table::exists(pid)
    }
    fn ppid_of(&self, pid: u32) -> Option<u32> {
        spira_config::proc_table::info(pid).map(|i| i.parent)
    }
    fn sysctl(&self, path: &str) -> Option<String> {
        std::fs::read_to_string(path).ok()
    }
    // `f_bavail` is 32 bits on a Mac.
    #[allow(clippy::useless_conversion)]
    fn free_disk(&self, p: &Path) -> String {
        use std::os::unix::ffi::OsStrExt;
        let Ok(c) = std::ffi::CString::new(p.as_os_str().as_bytes()) else {
            return "?".into();
        };
        // SAFETY: statvfs fills the zeroed struct from a valid NUL-terminated path.
        let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
            return "?".into();
        }
        #[allow(clippy::useless_conversion)] // f_bavail is u32 on macOS
        human(u64::from(st.f_bavail).saturating_mul(st.f_frsize))
    }
    fn free_mem(&self) -> String {
        spira_config::proc_table::memory_available_kib()
            .map(|kb| human(kb * 1024))
            .unwrap_or_else(|| "?".into())
    }
    fn owner_dir(&self) -> PathBuf {
        PathBuf::from(system_paths::TMP)
    }
    fn linked_git_common_dir(&self, checkout: &Path) -> Option<PathBuf> {
        let dot_git = std::fs::read_to_string(checkout.join(".git")).ok()?;
        let gitdir = PathBuf::from(dot_git.trim().strip_prefix("gitdir:")?.trim());
        let gitdir = if gitdir.is_absolute() {
            gitdir
        } else {
            checkout.join(gitdir)
        };
        let common = std::fs::read_to_string(gitdir.join("commondir")).ok()?;
        std::fs::canonicalize(gitdir.join(common.trim())).ok()
    }
    fn symlinked_targets(&self, dir: &Path) -> Vec<PathBuf> {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return Vec::new();
        };
        let mut out: Vec<PathBuf> = Vec::new();
        for e in entries.flatten() {
            let p = e.path();
            let Ok(meta) = std::fs::symlink_metadata(&p) else {
                continue;
            };
            if !meta.file_type().is_symlink() {
                continue;
            }
            let Ok(canon) = std::fs::canonicalize(&p) else {
                continue;
            };
            let Some(parent) = canon.parent() else {
                continue;
            };
            let parent = parent.to_path_buf();
            if !out.contains(&parent) {
                out.push(parent);
            }
        }
        out
    }
    fn err(&self, line: &str) {
        eprintln!("{line}");
    }
    fn out(&self, line: &str) {
        use std::io::Write;
        let mut o = std::io::stdout().lock();
        let _ = writeln!(o, "{line}");
        let _ = o.flush();
    }
}

/// `testenv container <args>`.
pub fn main(args: &[String], harness: Option<PathBuf>) -> i32 {
    let env = |k: &str| std::env::var(k).ok();
    let src = Source { env: &env };
    let conf = match Conf::load(&src, harness) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("testenv container: {e}");
            return 1;
        }
    };
    let backend = match Backend::declared() {
        Ok(b) => b,
        Err(e) => {
            eprintln!("testenv container: {e}");
            return 2;
        }
    };
    Driver {
        host: &RealHost {
            scratch_root: conf.scratch_root.clone(),
            backend,
        },
        conf: &conf,
    }
    .dispatch(args)
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod tmpdir_tests {
    use super::*;

    #[test_id(tebv2tp)]
    #[test]
    fn podman_build_command_sets_tmpdir() {
        let dir = testkit::TempDir::new("podman-build-command");
        let dev = || std::fs::File::create(dir.path().join("log")).unwrap();
        let c = podman_build_command(&[s("build")], dev(), dev(), Path::new("scratch/x/tmp"));
        assert!(
            c.get_envs()
                .any(|(k, v)| k == "TMPDIR" && v == Some(std::ffi::OsStr::new("scratch/x/tmp"))),
            "{:?}",
            c.get_envs().collect::<Vec<_>>()
        );
    }

    #[test_id(tj16z4y)]
    #[test]
    fn a_pull_and_a_hosts_other_podman_calls_take_tmpdir_on_the_scratch_root() {
        let root = testkit::TempDir::new("podman-tmp-host");
        let host = RealHost {
            scratch_root: root.path().to_path_buf(),
            backend: Backend::Podman,
        };
        for args in [
            &["pull", "-q", "r/i:t"][..],
            &["run", "img"],
            &["exec", "c", "true"],
            &["rm", "c"],
        ] {
            let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
            let c = host.engine_command(&args).unwrap();
            assert_eq!(
                tmpdir(&c),
                Some(root.path().join(crate::util::PODMAN_TMP)),
                "{args:?}"
            );
        }
    }

    fn host(root: &Path) -> RealHost {
        RealHost {
            scratch_root: root.to_path_buf(),
            backend: Backend::Podman,
        }
    }

    #[test_id(t2thela)]
    #[test]
    fn a_stage_lock_reads_held_until_its_lease_is_dropped() {
        let root = testkit::TempDir::new("stage-lock");
        let h = host(root.path());
        let lock = root.path().join("image-build-1-1").join(STAGE_LOCK);
        assert_eq!(h.held(&lock), None);
        let lease = h.hold(&lock).unwrap();
        assert_eq!(h.held(&lock), Some(true));
        assert_eq!(h.subdirs(root.path()), ["image-build-1-1"]);
        drop(lease);
        assert_eq!(h.held(&lock), Some(false));
    }

    fn tmpdir(c: &std::process::Command) -> Option<PathBuf> {
        c.get_envs()
            .find(|(k, _)| *k == "TMPDIR")
            .and_then(|(_, v)| v)
            .map(PathBuf::from)
    }
}
