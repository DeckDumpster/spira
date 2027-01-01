//! How a Spira build compiles (sp-z61hj; DESIGN-build-cache.md): through the box's one
//! shared compilation cache (`sccache`), and — for a one-shot build — without cargo's
//! incremental cache. Every build tool (gate, testenv, release) asks here; none spells the
//! wrapper or the switch itself.
//!
//! ACROSS FOLDERS: every build names its checkout and build directory as sccache base folders
//! ([`base_dirs`]), so the same code in another folder is a hit. A crate that bakes its own folder in
//! with `env!` is keyed by that folder instead, or a hit would hand it another checkout's path.
//!
//! THE SHARED STORE (sp-xtdqi, reversing sccache-dav/DESIGN.md §5's earlier call): a box
//! that runs `sccache-dav` (sp-xjnzl) names it with `SPIRA_SCCACHE_DAV_ADDR` — resolved
//! in-process, `[spira]`-table-aware, via [`Store::from_values`]/[`Store::from_env`], never a
//! bare environment read (law-a-binary-resolves-the-config-it-reads) — and [`Wrapper::env`] carries it (`SCCACHE_WEBDAV_ENDPOINT`/`SCCACHE_WEBDAV_KEY_PREFIX`)
//! into every build this module wires up, not only the one whose own `~/.cargo/config.toml`
//! happened to set it. The earlier design (DESIGN.md §5) kept this an "ambient environment
//! change" on purpose; it did not survive a gate restarting the box's one sccache client
//! daemon, which fixes its backend at spawn time and then ignores every later invocation's
//! environment — the daemon silently kept answering from the LOCAL DISK cache until an
//! operator noticed and re-exported the webdav vars by hand.

use std::path::{Path, PathBuf};

/// The operator's switch: unset, empty or `sccache` — the cache is required; `off` — an
/// explicit, loud opt-out (a host or container without sccache).
pub const CACHE_ENV: &str = "SPIRA_BUILD_CACHE";

/// The conf.d key naming the one cargo home every host cargo runs under.
pub const CARGO_HOME_KEY: &str = "SPIRA_CARGO_HOME";

/// `CARGO_HOME=<value>` for a configured cargo home, nothing when the key is empty. Every site
/// that starts a cargo appends this, so sccache sees one registry path whichever site built.
pub fn cargo_home_env(get: impl Fn(&str) -> Option<String>) -> Vec<(String, String)> {
    get(CARGO_HOME_KEY)
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .map(|v| vec![("CARGO_HOME".to_string(), v)])
        .unwrap_or_default()
}

/// [`cargo_home_env`] for a binary that builds no config snapshot of its own (`testenv`,
/// `release`, `queue`): resolved in-process through [`crate::process::cfg`].
pub fn cargo_home_env_from_process() -> Vec<(String, String)> {
    cargo_home_env(|k| {
        crate::process::cfg(k)
            .map_err(|e| {
                eprintln!("spira_config::build: {k}: {e} — cargo runs under its default home")
            })
            .ok()
    })
}

/// The compiler wrapper every build path uses, resolved on the build's own PATH.
pub const WRAPPER: &str = "sccache";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Wrapper {
    /// Compile through sccache at this absolute path.
    Sccache(PathBuf),
    /// `SPIRA_BUILD_CACHE=off`: no wrapper, said out loud by the caller.
    Off,
}

/// The conf.d key naming this box's shared compilation cache (sp-xtdqi): `ip:port`, no
/// default — absent means the unit is not installed and no build points at a shared store.
pub const STORE_ADDR_ENV: &str = "SPIRA_SCCACHE_DAV_ADDR";

/// The variable a project's tiers and CI entry are told the shared cache's URL by.
pub const ENDPOINT_ENV: &str = "SHARED_SCCACHE_ENDPOINT";

/// `addr` ([`STORE_ADDR_ENV`]) as a container on this host reaches the store: by name, never by
/// the host's LAN address, which rootless networking copies into the container itself.
pub fn container_endpoint(addr: &str) -> Option<String> {
    let addr = addr.trim();
    if addr.is_empty() {
        return None;
    }
    let authority = addr.split_once("://").map_or(addr, |(_, rest)| rest);
    let authority = authority.split('/').next().unwrap_or_default();
    match authority
        .rsplit_once(':')
        .and_then(|(_, p)| p.parse::<u16>().ok())
    {
        Some(port) => Some(format!("http://host.containers.internal:{port}")),
        None => {
            eprintln!("spira_config::build: {STORE_ADDR_ENV}={addr}: no port — containers are not told of the shared store");
            None
        }
    }
}

/// `addr` as anywhere but a container on this host reaches the store; `auto` is resolved here.
pub fn lan_endpoint(addr: &str) -> Option<String> {
    Store::from_values(|_| Some(addr.to_string())).map(|s| s.endpoint)
}

/// The configured store address, resolved in-process from this binary's own environment and
/// the `spira.toml` [`crate::discover`] finds. `None` on an unset `SPIRA_HOME`, a resolution
/// error, or an unconfigured store.
pub fn addr_from_env() -> Option<String> {
    let home = std::env::var("SPIRA_HOME").ok().filter(|v| !v.is_empty())?;
    addr_for_home(Path::new(&home))
}

/// [`addr_from_env`] for a caller that located `home` itself (`unit-ensure`, which may run
/// with `SPIRA_HOME` unset).
pub fn addr_for_home(home: &Path) -> Option<String> {
    let env_map: std::collections::BTreeMap<String, String> = std::env::vars().collect();
    let repo = crate::resolve::derive_home_repo(home, &env_map);
    let resolved = crate::resolve::resolve_for_process(home, &repo, &env_map).ok()?;
    Some(resolved.get(STORE_ADDR_ENV).to_string()).filter(|v| !v.trim().is_empty())
}

/// This box's shared compilation cache (sccache-dav, sp-xjnzl): the operator's own endpoint,
/// resolved from config, never hardcoded. `key_prefix` is fixed at `/` — the whole store is
/// one flat namespace today (round-vm's own generated scripts hardcode the same "/"); a
/// second namespace is a config knob to add later, not a speculative one to carry now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Store {
    pub endpoint: String,
    pub key_prefix: String,
}

impl Store {
    /// From an already-resolved config snapshot (`gate`'s `Ctx::vars`, `dwarf`'s `Conf`, a
    /// test fixture) — `get` answers exactly like that snapshot's own accessor: an absent or
    /// empty value is "not set". `None` when the operator never named a store — a build must
    /// treat that exactly like any other absence: the local-disk cache, never a refusal.
    pub fn from_values(get: impl Fn(&str) -> Option<String>) -> Option<Store> {
        let addr = get(STORE_ADDR_ENV).filter(|v| !v.trim().is_empty())?;
        let addr = match crate::hostaddr::resolve_hostport(&addr) {
            Ok(a) => a,
            Err(e) => {
                eprintln!("spira_config::build: {STORE_ADDR_ENV}={addr}: {e} — building without the shared store");
                return None;
            }
        };
        let endpoint = if addr.contains("://") {
            addr
        } else {
            format!("http://{addr}")
        };
        Some(Store {
            endpoint,
            key_prefix: "/".to_string(),
        })
    }

    /// [`Store::from_values`], resolved in-process from this binary's own environment and
    /// whichever `spira.toml` [`crate::discover`] finds (law-a-binary-resolves-the-config-it-
    /// reads) — for a caller (`testenv`, `release`) that builds no config snapshot of its own
    /// the way `gate`/`dwarf` already do. `None` on an unset `SPIRA_HOME` or any resolution
    /// error, same as a genuinely unconfigured store: a build never refuses for want of this.
    pub fn from_env() -> Option<Store> {
        let addr = addr_from_env()?;
        Store::from_values(|k| (k == STORE_ADDR_ENV).then(|| addr.clone()))
    }

    fn env_pairs(&self) -> [(String, String); 2] {
        [
            ("SCCACHE_WEBDAV_ENDPOINT".into(), self.endpoint.clone()),
            ("SCCACHE_WEBDAV_KEY_PREFIX".into(), self.key_prefix.clone()),
        ]
    }
}

/// The transient user unit the box's one sccache server runs in.
pub const SERVER_UNIT: &str = "spira-sccache-server";

/// An sccache client starts a server of its own when none answers, and has no switch against it.
/// This names a cache level that does not exist, so such a server dies before it takes the port
/// and `SCCACHE_IGNORE_SERVER_IO_ERROR` compiles locally. The unit never carries it.
pub const NO_SERVER: (&str, &str) = ("SCCACHE_MULTILEVEL_CHAIN", "a-build-starts-no-server");

/// [`NO_SERVER`] when `env` already carries it, for a caller that filters a build's environment.
pub fn carried_no_server(
    env: &std::collections::BTreeMap<String, String>,
) -> Option<(String, String)> {
    let (k, v) = NO_SERVER;
    (env.get(k).map(String::as_str) == Some(v)).then(|| (k.to_string(), v.to_string()))
}

/// `systemd-run` arguments that run the sccache server in the foreground as [`SERVER_UNIT`].
pub fn server_unit_args(sccache_bin: &Path, store: &Store, tmp: &Path) -> Vec<String> {
    let mut args: Vec<String> = [
        "--user",
        "--quiet",
        "--collect",
        &format!("--unit={SERVER_UNIT}"),
        // A stray server on the port is asked to stop; any other program there is left alone.
        // With the unit's SCCACHE_START_SERVER the same command would serve instead of stop.
        // Bounded, or a holder that never answers ends the start in a timeout, which no alarm counts.
        &format!(
            "--property=ExecStartPre=-{0}/timeout 30 {0}/env -u SCCACHE_START_SERVER {1} --stop-server",
            system_paths::USR_BIN,
            sccache_bin.display()
        ),
        "--property=Restart=always",
        "--property=RestartSec=2",
        "--setenv=SCCACHE_START_SERVER=1",
        "--setenv=SCCACHE_NO_DAEMON=1",
        "--setenv=SCCACHE_IDLE_TIMEOUT=0",
        &format!("--setenv=TMPDIR={}", tmp.display()),
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    args.extend(
        store
            .env_pairs()
            .iter()
            .map(|(k, v)| format!("--setenv={k}={v}")),
    );
    args.push(sccache_bin.display().to_string());
    args
}

/// Read with `env!`, these are hashed as written rather than relative to the base folders.
const VERBATIM_ENV_DEPS: &str = crate::verbatim_env_deps!();

#[doc(hidden)]
#[macro_export]
macro_rules! verbatim_env_deps {
    () => {
        "CARGO_MANIFEST_DIR,CARGO_MANIFEST_PATH,SPIRA_HOME"
    };
}

/// The settings that let a build in `checkout`, writing to `build`, share the cache with the
/// same code in any other folder. sccache reads them from each compile's environment. A folder
/// reached through a link is named both ways, since the compiler may see either.
pub fn base_dirs(checkout: &Path, build: Option<&Path>) -> Vec<(String, String)> {
    let mut dirs: Vec<String> = Vec::new();
    for d in std::iter::once(checkout).chain(build) {
        for d in [Some(d.to_path_buf()), std::fs::canonicalize(d).ok()]
            .into_iter()
            .flatten()
        {
            let d = d.display().to_string();
            // sccache ignores the whole list for one relative entry.
            if d.starts_with('/') && !dirs.contains(&d) {
                dirs.push(d);
            }
        }
    }
    vec![
        (BASEDIRS_ENV.into(), dirs.join(":")),
        (VERBATIM_KEY.into(), VERBATIM_ENV_DEPS.into()),
    ]
}

pub const BASEDIRS_ENV: &str = "SCCACHE_BASEDIRS";
pub const VERBATIM_KEY: &str = "SCCACHE_BASEDIRS_VERBATIM_ENV_DEPS";

/// [`base_dirs`] as shell words, for a script that builds in `$checkout` into `$build`.
#[macro_export]
macro_rules! base_dirs_words {
    ($checkout:literal, $build:literal) => {
        concat!(
            "SCCACHE_BASEDIRS=\"",
            $checkout,
            ":",
            $build,
            "\" SCCACHE_BASEDIRS_VERBATIM_ENV_DEPS=",
            $crate::verbatim_env_deps!()
        )
    };
}

/// What the server-unit start does to the machine, behind a seam so a unit test spawns nothing.
trait ServerEffectors {
    fn start_unit(&self, args: &[String]);
    /// `systemctl is-active`'s word; empty when there is no manager to ask.
    fn unit_state(&self) -> String;
    fn stop_stray(&self, sccache_bin: &Path);
}

struct SystemEffectors;

impl ServerEffectors for SystemEffectors {
    fn start_unit(&self, args: &[String]) {
        let _ = crate::bounded::bounded(Path::new("systemd-run"))
            .args(args)
            .output();
    }

    fn unit_state(&self) -> String {
        crate::bounded::bounded(Path::new("systemctl"))
            .args(["--user", "is-active", SERVER_UNIT])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default()
    }

    fn stop_stray(&self, sccache_bin: &Path) {
        // The unit's port, whatever private server this process's environment names.
        let _ = crate::bounded::bounded(sccache_bin)
            .arg("--stop-server")
            .env_remove("SCCACHE_SERVER_PORT")
            .env_remove("SCCACHE_SERVER_UDS")
            .output();
    }
}

/// What [`ensure_server_unit`] found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ServerUnit {
    Running,
    NotActive,
}

/// The folder the unit's server's temporary files live in: its own, so no session's removed
/// `TMPDIR` can break a compile. Created here, before the unit starts, and recreated if gone.
fn server_tmp_dir() -> Result<PathBuf, String> {
    let dir = Path::new(&crate::process::cfg("SPIRA_RUN")?)
        .join("sccache-server")
        .join("tmp");
    std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    Ok(dir)
}

/// Starts [`SERVER_UNIT`]. A unit that is not active leaves this build compiling uncached. One
/// waiting to restart has no server of its own, so whatever holds its port is a stray: a unit
/// started without the `ExecStartPre` above cannot remove it itself.
fn ensure_server_unit(
    fx: &dyn ServerEffectors,
    sccache_bin: &Path,
    store: &Store,
    tmp: &Path,
) -> ServerUnit {
    fx.start_unit(&server_unit_args(sccache_bin, store, tmp));
    let state = fx.unit_state();
    if state == "active" {
        return ServerUnit::Running;
    }
    if state == "activating" {
        fx.stop_stray(sccache_bin);
    }
    eprintln!("spira_config::build: {SERVER_UNIT} is not active — this build compiles uncached until it is");
    ServerUnit::NotActive
}

impl Wrapper {
    /// The environment a cargo invocation gets. `RUSTC_WRAPPER=""` (off) also overrides a
    /// wrapper an operator's cargo config names. Never a `CARGO_*` variable: sccache hashes
    /// those into every key, so one would split the cache between callers (DESIGN §2.2).
    ///
    /// `store`: the shared compilation cache this box names, if any (sp-xtdqi) —
    /// [`Store::from_values`]/[`Store::from_env`], resolved by the caller. `None` here means
    /// exactly what an absent `SPIRA_SCCACHE_DAV_ADDR` means: no shared store, build through
    /// whatever backend the operator's own `~/.cargo/config.toml` (if any) already names.
    /// `Some` is taken only for [`Wrapper::Sccache`] — [`Wrapper::Off`] runs no wrapper at all,
    /// so a store to point it at is moot — and starts [`SERVER_UNIT`] on it. Neither setup nor a
    /// compile under these vars starts a server in the caller.
    pub fn env(&self, store: Option<&Store>) -> Vec<(String, String)> {
        self.env_with(&SystemEffectors, store.map(|_| server_tmp_dir()), store)
    }

    fn env_with(
        &self,
        fx: &dyn ServerEffectors,
        tmp: Option<Result<PathBuf, String>>,
        store: Option<&Store>,
    ) -> Vec<(String, String)> {
        if let (Wrapper::Sccache(p), Some(s)) = (self, store) {
            match tmp.unwrap_or_else(|| Err("no scratch directory".into())) {
                Ok(tmp) => {
                    ensure_server_unit(fx, p, s, &tmp);
                }
                Err(e) => eprintln!("spira_config::build: {SERVER_UNIT} not started: {e}"),
            }
        }
        self.vars(store)
    }

    /// [`Wrapper::env`]'s variables alone, starting nothing.
    pub fn vars(&self, store: Option<&Store>) -> Vec<(String, String)> {
        match self {
            Wrapper::Sccache(p) => {
                let mut v = vec![
                    ("RUSTC_WRAPPER".into(), p.display().to_string()),
                    // A compile whose server vanished runs rustc locally instead of failing.
                    ("SCCACHE_IGNORE_SERVER_IO_ERROR".into(), "1".into()),
                    // sccache caches a clippy run only when the compiler cargo names to
                    // clippy-driver is the bare word; a path reads as a second input file.
                    ("RUSTC".into(), "rustc".into()),
                ];
                if let Some(s) = store {
                    v.extend(s.env_pairs());
                    // Only where the unit exists: without it a client's own server is the cache.
                    if cfg!(target_os = "linux") {
                        v.push((NO_SERVER.0.into(), NO_SERVER.1.into()));
                    }
                }
                v
            }
            Wrapper::Off => vec![("RUSTC_WRAPPER".into(), String::new())],
        }
    }

    /// One line for a log: which cache this build compiles through.
    pub fn describe(&self) -> String {
        match self {
            Wrapper::Sccache(p) => format!(
                "build cache: sccache ({}) — libraries are shared across folders; every binary's \
                 link and codegen are per-tree",
                p.display()
            ),
            Wrapper::Off => {
                format!("build cache: OFF ({CACHE_ENV}=off) — every dependency compiles cold")
            }
        }
    }
}

fn executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p)
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

/// The first executable `name` on `path` (a PATH string), as an absolute path.
pub fn find_on(path: &str, name: &str) -> Option<PathBuf> {
    path.split(':')
        .filter(|d| d.starts_with('/'))
        .map(|d| Path::new(d).join(name))
        .find(|p| executable(p))
}

/// The wrapper a build running under `path` uses. `setting` is `$SPIRA_BUILD_CACHE`. Err is
/// the refusal: sccache is required and not on `path`, or the setting is not a known value.
pub fn wrapper(path: &str, setting: Option<&str>) -> Result<Wrapper, String> {
    match setting.map(str::trim).unwrap_or("") {
        "off" => Ok(Wrapper::Off),
        "" | "sccache" => find_on(path, WRAPPER).map(Wrapper::Sccache).ok_or_else(|| {
            format!(
                "sccache is not on the build's PATH ({path}) — every Spira build compiles through the box's one shared compilation cache (flake.nix's spira-env carries it). {CACHE_ENV}=off builds uncached, on purpose"
            )
        }),
        other => Err(format!("{CACHE_ENV}={other:?} is not a build cache setting (unset, `sccache` or `off`)")),
    }
}

/// [`wrapper`] for this process: its own PATH and `$SPIRA_BUILD_CACHE`.
pub fn wrapper_from_env() -> Result<Wrapper, String> {
    let path = std::env::var("PATH").unwrap_or_default();
    let setting = std::env::var(CACHE_ENV).ok();
    wrapper(&path, setting.as_deref())
}

/// The arguments that make a cargo build of `profile` one-shot: no incremental cache
/// (write-heavy, useless to a build that is not repeated in place). A `--config` switch, not
/// `CARGO_INCREMENTAL=0`, so the dependencies' cache keys match an interactive build's.
pub fn one_shot(profile: &str) -> [String; 2] {
    [
        "--config".into(),
        format!("profile.{profile}.incremental=false"),
    ]
}

/// [`one_shot`] as shell words, for a command string.
pub fn one_shot_words(profile: &str) -> String {
    format!("--config profile.{profile}.incremental=false")
}

/// The keys of a cargo config file that the harness states on every cargo call it makes: the
/// jobs, the test threads and the retired `spira-admit` wrapper. Incremental, profiles and
/// `env.TMPDIR` are the manifest's or the host's, and `SCCACHE_*` serves interactive shells;
/// all are left alone. Each key is a dotted path; a parse failure is one entry.
/// Pure: the caller reads the file and reports.
pub fn host_drift(text: &str) -> Vec<String> {
    let doc: toml::Table = match text.parse() {
        Ok(d) => d,
        Err(e) => return vec![format!("unparsable ({})", e.message())],
    };
    let mut out = Vec::new();
    if doc.get("build").and_then(|b| b.get("jobs")).is_some() {
        out.push("build.jobs".to_string());
    }
    if doc
        .get("env")
        .and_then(|e| e.get("RUST_TEST_THREADS"))
        .is_some()
    {
        out.push("env.RUST_TEST_THREADS".to_string());
    }
    if let Some(toml::Value::String(w)) = doc.get("build").and_then(|b| b.get("rustc-wrapper")) {
        if Path::new(w)
            .file_name()
            .is_some_and(|n| n == crate::admission::BIN)
        {
            out.insert(0, "build.rustc-wrapper".into());
        }
    }
    out
}

pub const TF_PLUGIN_CACHE_ENV: &str = "TF_PLUGIN_CACHE_DIR";

/// The one Terraform provider cache of the box, under the run directory and outside every
/// worktree. Created here because terraform refuses a cache directory that does not exist.
/// The lock-file override stays unset, so `.terraform.lock.hcl` remains authoritative.
pub fn tf_plugin_cache(run: &Path) -> std::io::Result<std::path::PathBuf> {
    let dir = run.join("tf-plugin-cache");
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Whether `p` (or its nearest existing ancestor) is on a tmpfs.
pub fn on_tmpfs(p: &Path) -> bool {
    const TMPFS_MAGIC: i64 = 0x0102_1994;
    let mut cur = Some(p);
    while let Some(d) = cur {
        if d.exists() {
            let Ok(c) = std::ffi::CString::new(d.as_os_str().as_encoded_bytes()) else {
                return false;
            };
            // SAFETY: statfs into a zeroed struct we own, on a NUL-terminated path.
            let mut st: libc::statfs = unsafe { std::mem::zeroed() };
            let r = unsafe { libc::statfs(c.as_ptr(), &mut st) };
            #[allow(clippy::unnecessary_cast)]
            return r == 0 && st.f_type as i64 == TMPFS_MAGIC;
        }
        cur = d.parent();
    }
    false
}

/// Bytes under `p`. A symlink at `p` itself is followed (a build directory may be a link to
/// another disk); no symlink below it is.
pub fn size_of(p: &Path) -> u64 {
    match std::fs::metadata(p) {
        Ok(md) if md.is_dir() => entries_size(p),
        _ => within(p),
    }
}

fn within(p: &Path) -> u64 {
    use std::os::unix::fs::MetadataExt;
    let Ok(md) = std::fs::symlink_metadata(p) else {
        return 0;
    };
    if !md.is_dir() {
        return md.blocks() * 512;
    }
    entries_size(p)
}

fn entries_size(p: &Path) -> u64 {
    std::fs::read_dir(p)
        .map(|rd| rd.flatten().map(|e| within(&e.path())).sum())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOST_CONFIG: &str = r#"
[build]
rustc-wrapper = "cargo/bin/spira-admit"
jobs = 6
incremental = false
[env]
RUST_TEST_THREADS = "4"
TMPDIR = "/srv/tmp"
SCCACHE_DIR = "/srv/sccache"
[profile.dev]
codegen-units = 4
[profile.test]
codegen-units = 4
"#;

    #[test_id(t2pvh9d)]
    #[test]
    fn a_container_here_reaches_the_store_by_name_and_everywhere_else_by_address() {
        let named = Some("http://host.containers.internal:9431".to_string());
        for addr in ["auto:9431", "192.0.2.5:9431", "http://192.0.2.5:9431/"] {
            assert_eq!(container_endpoint(addr), named, "{addr}");
        }
        assert_eq!(
            lan_endpoint("192.0.2.5:9431").as_deref(),
            Some("http://192.0.2.5:9431")
        );
        assert_eq!((container_endpoint(""), lan_endpoint("")), (None, None));
        assert_eq!(container_endpoint("192.0.2.5"), None);
    }

    #[test_id(tks7ex8)]
    #[test]
    fn host_drift_names_every_setting_the_harness_declares() {
        let mut got = host_drift(HOST_CONFIG);
        got.sort();
        assert_eq!(
            got,
            ["build.jobs", "build.rustc-wrapper", "env.RUST_TEST_THREADS"]
        );
    }

    #[test_id(tsg0yb1)]
    #[test]
    fn host_drift_leaves_what_the_harness_does_not_state_on_every_call_unreported() {
        let text = "[build]\nincremental = false\n[env]\nTMPDIR = \"/srv/tmp\"\n[profile.dev]\ncodegen-units = 4\n[profile.test]\ncodegen-units = 4\n";
        assert!(host_drift(text).is_empty(), "{:?}", host_drift(text));
    }

    #[test_id(twmux3s)]
    #[test]
    fn host_drift_leaves_sccache_settings_and_a_live_wrapper_alone() {
        let text = "[build]\nrustc-wrapper = \"bin/sccache\"\n[env]\nSCCACHE_DIR = \"x\"\nSCCACHE_CACHE_SIZE = \"9G\"\n";
        assert!(host_drift(text).is_empty());
        assert!(host_drift("").is_empty());
    }

    #[test_id(tke4xsw)]
    #[test]
    fn host_drift_reports_a_file_it_cannot_parse() {
        let got = host_drift("[build\njobs = ");
        assert_eq!(got.len(), 1);
        assert!(got[0].starts_with("unparsable"), "{got:?}");
    }

    #[test_id(trfsicp)]
    #[test]
    fn the_root_manifest_keeps_dev_incremental_off() {
        let m: toml::Table = include_str!("../../Cargo.toml").parse().unwrap();
        assert_eq!(m["profile"]["dev"]["incremental"].as_bool(), Some(false));
    }

    #[test_id(to4tvfa)]
    #[test]
    fn cargo_home_env_carries_a_set_key_and_nothing_for_an_empty_one() {
        let set = cargo_home_env(|k| (k == "SPIRA_CARGO_HOME").then(|| "vol/cargo".to_string()));
        assert_eq!(
            set,
            vec![("CARGO_HOME".to_string(), "vol/cargo".to_string())]
        );
        assert!(cargo_home_env(|_| Some(String::new())).is_empty());
        assert!(cargo_home_env(|_| None).is_empty());
    }

    fn fill(p: &Path, kib: usize) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, vec![1u8; kib * 1024]).unwrap();
    }

    #[test_id(tfx4lxt)]
    #[test]
    fn size_counts_blocks_so_a_sparse_file_holds_nothing() {
        let d = testkit::TempDir::new("warm-sparse");
        let sparse = d.path().join("sparse");
        std::fs::File::create(&sparse)
            .unwrap()
            .set_len(512 * 1024)
            .unwrap();
        let dense = d.path().join("dense");
        fill(&dense, 512);
        assert_eq!(std::fs::metadata(&sparse).unwrap().len(), 512 * 1024);
        assert!(
            size_of(&sparse) < 512 * 1024,
            "length is not usage: unallocated blocks do not count"
        );
        assert!(size_of(&dense) >= 512 * 1024, "allocated blocks count");
    }

    #[test_id(tl4w7pt)]
    #[test]
    fn size_follows_a_link_at_the_root_but_not_below_it() {
        let d = testkit::TempDir::new("size-link");
        let real = d.path().join("real");
        fill(&real.join("x"), 512);
        let elsewhere = d.path().join("elsewhere");
        fill(&elsewhere.join("big"), 512);
        std::os::unix::fs::symlink(&elsewhere, real.join("inner")).unwrap();
        let link = d.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(
            size_of(&link) >= 512 * 1024,
            "a linked build directory holds what its target holds"
        );
        assert!(
            size_of(&link) < 1024 * 1024,
            "a link below the root is not followed"
        );
        assert_eq!(size_of(&link), size_of(&real));
    }

    fn bin_dir(with: bool) -> (testkit::TempDir, String) {
        let d = testkit::TempDir::new("spira-config-build");
        if with {
            let p = d.path().join("sccache");
            // `testkit::write_exe`, never a raw `fs::write` + `chmod` (sp-xtdqi-3): this
            // process never holds a write descriptor on the file, so another test
            // thread's own fork (any `Command::spawn` elsewhere in this binary) cannot
            // inherit one and leave a concurrent exec of THIS file seeing ETXTBSY.
            testkit::write_exe(&p, "#!/bin/sh\n");
        }
        let path = format!("nonexistent-sp-z61hj:{}", d.path().display());
        (d, path)
    }

    #[test_id(ti5ncvf)]
    #[test]
    fn absent_sccache_is_a_refusal_naming_its_supplier_and_the_opt_out() {
        let (_d, path) = bin_dir(false);
        let e = wrapper(&path, None).unwrap_err();
        assert!(e.contains("sccache is not on the build's PATH"), "{e}");
        assert!(
            e.contains("flake.nix") && e.contains("SPIRA_BUILD_CACHE=off"),
            "{e}"
        );
        // A relative PATH entry is never searched.
        assert!(wrapper("relative/dir", None).is_err());
    }

    #[test_id(tehp5we)]
    #[test]
    fn off_is_explicit_and_clears_any_configured_wrapper() {
        let (_d, path) = bin_dir(false);
        let w = wrapper(&path, Some("off")).unwrap();
        assert_eq!(w, Wrapper::Off);
        assert_eq!(
            w.env(None),
            vec![("RUSTC_WRAPPER".to_string(), String::new())]
        );
        assert!(w.describe().contains("OFF"));
        // Off ignores a configured store too — there is no wrapper to point at it.
        let store = Store {
            endpoint: "http://box:9431".into(),
            key_prefix: "/".into(),
        };
        assert_eq!(
            w.env(Some(&store)),
            vec![("RUSTC_WRAPPER".to_string(), String::new())]
        );
    }

    #[test_id(tu9skdk)]
    #[test]
    fn the_shared_server_runs_as_its_own_foreground_unit_on_the_configured_store() {
        let store = Store {
            endpoint: "http://box:9431".into(),
            key_prefix: "/".into(),
        };
        let args = server_unit_args(Path::new("opt/bin/sccache"), &store, Path::new("run/tmp"));
        assert!(
            args.contains(&"--user".to_string()) && args.contains(&format!("--unit={SERVER_UNIT}")),
            "{args:?}"
        );
        for want in [
            "--setenv=SCCACHE_START_SERVER=1",
            "--setenv=SCCACHE_NO_DAEMON=1",
            "--setenv=SCCACHE_WEBDAV_ENDPOINT=http://box:9431",
            "--setenv=SCCACHE_WEBDAV_KEY_PREFIX=/",
            "--setenv=TMPDIR=run/tmp",
            "--setenv=SCCACHE_IDLE_TIMEOUT=0",
            "--property=Restart=always",
            "--property=RestartSec=2",
        ] {
            assert!(args.contains(&want.to_string()), "{want} in {args:?}");
        }
        assert!(
            args.iter()
                .any(|a| a.starts_with("--property=ExecStartPre=-")
                    && a.contains("/timeout 30 ")
                    && a.ends_with("env -u SCCACHE_START_SERVER opt/bin/sccache --stop-server")),
            "{args:?}"
        );
        assert_eq!(
            args.last().map(String::as_str),
            Some("opt/bin/sccache"),
            "the command comes after every option"
        );
    }

    struct Recorder {
        calls: std::cell::RefCell<Vec<&'static str>>,
        state: &'static str,
    }

    impl ServerEffectors for Recorder {
        fn start_unit(&self, _: &[String]) {
            self.calls.borrow_mut().push("start");
        }
        fn unit_state(&self) -> String {
            self.calls.borrow_mut().push("is-active");
            self.state.to_string()
        }
        fn stop_stray(&self, _: &Path) {
            self.calls.borrow_mut().push("stop-stray");
        }
    }

    fn ensure_with(state: &'static str) -> (ServerUnit, Vec<&'static str>) {
        let fx = Recorder {
            calls: Default::default(),
            state,
        };
        let store = Store {
            endpoint: "http://box:9431".into(),
            key_prefix: "/".into(),
        };
        let r = ensure_server_unit(
            &fx,
            Path::new("opt/bin/sccache"),
            &store,
            Path::new("run/tmp"),
        );
        (r, fx.calls.into_inner())
    }

    #[test_id(t9o4dn2)]
    #[test]
    fn only_a_unit_waiting_to_restart_has_the_holder_of_its_port_stopped() {
        let (r, calls) = ensure_with("activating");
        assert_eq!(calls, ["start", "is-active", "stop-stray"]);
        assert_eq!(r, ServerUnit::NotActive);
        // No manager to ask, or no unit: a server on the port may be the only one there is.
        for state in ["", "inactive"] {
            assert_eq!(ensure_with(state).1, ["start", "is-active"], "{state:?}");
        }
    }

    #[test_id(t8v2k1m)]
    #[test]
    fn env_with_an_inactive_unit_runs_only_the_start_and_still_carries_the_store() {
        let run = testkit::TempDir::new("spira-config-env-run");
        let fx = Recorder {
            calls: Default::default(),
            state: "inactive",
        };
        let store = Store {
            endpoint: "http://box:9431".into(),
            key_prefix: "/".into(),
        };
        let env = Wrapper::Sccache("opt/bin/sccache".into()).env_with(
            &fx,
            Some(Ok(run.to_path_buf())),
            Some(&store),
        );
        assert_eq!(fx.calls.into_inner(), ["start", "is-active"]);
        assert!(
            env.contains(&(
                "SCCACHE_WEBDAV_ENDPOINT".to_string(),
                "http://box:9431".to_string()
            )),
            "{env:?}"
        );
    }

    #[test_id(tuiycp7)]
    #[test]
    fn an_active_unit_is_left_alone() {
        let (r, calls) = ensure_with("active");
        assert_eq!(calls, ["start", "is-active"]);
        assert_eq!(r, ServerUnit::Running);
    }

    // ------------------------------------------------------------- Store (sp-xtdqi)

    #[test_id(ts44ha2)]
    #[test]
    fn store_from_values_defaults_the_scheme_and_fixes_the_key_prefix() {
        let v: std::collections::BTreeMap<_, _> =
            [(STORE_ADDR_ENV.to_string(), "192.168.1.56:9431".to_string())].into();
        let s = Store::from_values(|k| v.get(k).cloned()).expect("an address was given");
        assert_eq!(s.endpoint, "http://192.168.1.56:9431");
        assert_eq!(s.key_prefix, "/");

        let v2: std::collections::BTreeMap<_, _> =
            [(STORE_ADDR_ENV.to_string(), "https://box:9431".to_string())].into();
        let s2 = Store::from_values(|k| v2.get(k).cloned()).unwrap();
        assert_eq!(
            s2.endpoint, "https://box:9431",
            "a scheme already present is kept, not doubled"
        );
    }

    #[test_id(t45074w)]
    #[test]
    fn store_from_values_is_none_when_the_operator_never_named_a_store() {
        assert!(Store::from_values(|_| None).is_none(), "absent key");
        assert!(
            Store::from_values(|_| Some("   ".to_string())).is_none(),
            "blank value"
        );
        assert!(
            Store::from_values(|_| Some(String::new())).is_none(),
            "empty value"
        );
    }
}
