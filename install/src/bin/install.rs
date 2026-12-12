//! `spira-install` — the root installer (`install.sh`, in Rust). Named `spira-install`, not
//! `install`: `/usr/bin/install` is a system command, and a release refuses to ship a binary
//! that shadows one (release::build::clashes). Nine phases: preflight, conflict checks,
//! config, build, database, units, hooks, cockpit, verify. Every tool this phase sequence
//! calls that has not itself moved to Rust yet (`doctor.sh`, `build.sh`,
//! `seed.sh`, `mail`, `release session-hook`, `release intake`, `exclude.sh`, `ready.sh`)
//! is invoked by bare name on the launcher `PATH`, exactly as `install.sh` did — none of
//! them are this bead's scope.
//!
//! usage: spira-install [<instance>] [--dry-run] [--ephemeral] [--skip-build]
//!                       [--no-session-hook] [--system-user] [--proc-starts]
//!                       [--channel-plugin]
//!   --ephemeral skips the session hook and the channel plugin, which both write the client's
//!   own user settings.
//!   --system-user is standalone: root, phase 6.5 only.
//!   --proc-starts is standalone: root, installs and starts spira-proc-starts.service only.
//!   --channel-plugin is standalone: unprivileged, installs the spira-sub channel plugin only;
//!   exits 2 when the client refuses or is absent. `release activate` runs it. --dry-run (--dry) prints.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;
use install::bootstrap::{self, nonempty_env, refuse_root_owner};
use install::checks;
use install::claude_channel;
use install::install_units::{self, Ctx};
use install::systemctl::RealSystemctl;
use install::telemetry::Endpoint;
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

struct Opts {
    instance: Option<String>,
    dry: bool,
    ephemeral: bool,
    skip_build: bool,
    no_session_hook: bool,
    system_user: bool,
    proc_starts: bool,
    channel_plugin: bool,
}

fn parse_args_from(args: impl IntoIterator<Item = String>) -> Result<Opts, String> {
    let mut o = Opts {
        instance: None,
        dry: false,
        ephemeral: false,
        skip_build: false,
        no_session_hook: false,
        system_user: false,
        proc_starts: false,
        channel_plugin: false,
    };
    for a in args {
        match a.as_str() {
            "--dry-run" | "--dry" => o.dry = true,
            "--ephemeral" => o.ephemeral = true,
            "--skip-build" => o.skip_build = true,
            "--no-session-hook" => o.no_session_hook = true,
            "--system-user" => o.system_user = true,
            "--proc-starts" => o.proc_starts = true,
            "--channel-plugin" => o.channel_plugin = true,
            s if s.starts_with("--") => return Err(format!("unknown flag: {s}")),
            s if o.instance.is_none() => o.instance = Some(s.to_string()),
            s => return Err(format!("extra argument: {s}")),
        }
    }
    Ok(o)
}

fn phase(n: &str) {
    println!("\n[{n}]");
}
/// The pinned duckdb, the same version spira/testenv/Containerfile installs (DUCKDB_VERSION).
const DUCKDB_VERSION: &str = "1.5.5";

/// The pinned mozilla/sccache release (sp-x6v17). Same version doctor/src/real.rs's test
/// fixture (REAL_SCCACHE_018_HELP) captures `sccache --help` output for, so the webdav-feature
/// text this code checks at runtime is text an existing test already pins independently.
/// mozilla/sccache's Cargo.toml sets `default = ["all"]`, and `all` lists `webdav` — its
/// release CI (ci.yml's `build` job) builds the plain `sccache` binary for
/// x86_64/aarch64-unknown-linux-musl with no `--no-default-features`, so the published
/// tarball's binary already has the backend doctor::check_sccache requires. (The
/// `--no-default-features --features=dist-server` row in that matrix builds a DIFFERENT
/// binary, `sccache-dist`, not this one.)
const SCCACHE_VERSION: &str = "0.18.0";

/// The pinned inotify-tools release (sp-x6v17). inotify-tools is normally a distro package
/// (`apt install inotify-tools`) and install carries no sudo, so apt cannot be the
/// provisioning path here. Its own release workflow (.github/workflows/build.yml) builds
/// inotifywait with `ALL_STATIC=1` and asserts `file -L "$bin" | grep -q static` before
/// publishing — i.e. upstream already guarantees the binary this tarball carries has no
/// shared-library dependency on the box's libc/distro, which is what makes vendoring it
/// (rather than building from source, which would need a full distro toolchain) safe.
const INOTIFY_TOOLS_VERSION: &str = "4.26.262";

/// Map `std::env::consts::ARCH` to mozilla/sccache's release target triple. Upstream only
/// publishes Linux x86_64/aarch64 (musl) assets.
fn sccache_target(arch: &str) -> Result<&'static str, String> {
    match arch {
        "x86_64" => Ok("x86_64-unknown-linux-musl"),
        "aarch64" => Ok("aarch64-unknown-linux-musl"),
        other => Err(format!("no sccache build for architecture {other}")),
    }
}

/// Map `std::env::consts::ARCH` to inotify-tools' release arch label (its asset names use
/// the bare arch, unlike sccache's target triple).
fn inotify_tools_arch(arch: &str) -> Result<&'static str, String> {
    match arch {
        "x86_64" => Ok("x86_64"),
        "aarch64" => Ok("aarch64"),
        other => Err(format!("no inotify-tools build for architecture {other}")),
    }
}

fn sccache_url(target: &str) -> String {
    format!("https://github.com/mozilla/sccache/releases/download/v{SCCACHE_VERSION}/sccache-v{SCCACHE_VERSION}-{target}.tar.gz")
}

fn inotify_tools_url(arch: &str) -> String {
    format!("https://github.com/inotify-tools/inotify-tools/releases/download/{INOTIFY_TOOLS_VERSION}/inotify-tools-{INOTIFY_TOOLS_VERSION}-{arch}-linux.tar.gz")
}

/// The path of the `sccache` member inside its own release tarball — `tar -O` pulls just
/// this file out without ever extracting the rest to disk. (mozilla/sccache's release.yml
/// `Create release assets` step: `tar -zcvf "$d.tar.gz" "$d"` where `$d` is this exact
/// directory name — the same string the published asset's filename is built from.)
fn sccache_tar_member(target: &str) -> String {
    format!("sccache-v{SCCACHE_VERSION}-{target}/sccache")
}

/// Parses `sccache --help`'s "Enabled features" block the same way doctor::check_sccache
/// does (doctor/src/lib.rs) — reimplemented rather than shared, since install does not
/// otherwise depend on the doctor crate (it invokes doctor as an external binary, phase 0).
fn sccache_help_has_webdav(help: &str) -> bool {
    help.lines()
        .find(|l| l.trim_start().starts_with("WebDAV:"))
        .is_some_and(|l| l.trim_end().ends_with("true"))
}

/// Deadline for a tool's first run on a cold machine, in seconds as `timeout` takes them.
const FIRST_RUN_SECS: &str = "120";

/// Puts `<home>/.local/bin`, where the client and the fetched tools live, ahead on `PATH`.
fn put_local_bin_on_path(home: &str) -> PathBuf {
    let bin = Path::new(home).join(".local/bin");
    let path = std::env::var("PATH").unwrap_or_default();
    if !path.split(':').any(|p| Path::new(p) == bin) {
        std::env::set_var("PATH", format!("{}:{path}", bin.display()));
    }
    bin
}

/// Phase -1: put ~/.local/bin on PATH (for the doctor this process runs next), set dolt's
/// metrics.disabled, and fetch every dependency doctor would otherwise FAIL on
/// (law-install-installs-every-dependency, operator ruling 2026-10-03: install provides every
/// dependency, there is no optional tier) — duckdb, sccache (with its webdav backend),
/// and inotifywait.
fn dependencies(dry: bool) -> Result<(), String> {
    let home = std::env::var("HOME").map_err(|_| "HOME is unset".to_string())?;
    let bin = put_local_bin_on_path(&home);

    let release_root = spira_config::release_env::release_root_for_process()?;
    build_spira_env(dry, &home, Some(&release_root))?;
    let env_bin = spira_config::spira_env_bin(&home);
    let path = std::env::var("PATH").unwrap_or_default();
    std::env::set_var("PATH", format!("{env_bin}:{path}"));

    let dolt_global = Path::new(&home).join(".dolt/config_global.json");
    if dolt_metrics_disabled(&dolt_global) {
        skip("dolt metrics.disabled already true");
    } else if dry {
        would(&format!(
            "set metrics.disabled true in {}",
            dolt_global.display()
        ));
    } else {
        set_dolt_metrics_disabled(&dolt_global)
            .map_err(|e| format!("cannot set dolt metrics.disabled: {e}"))?;
        info(&format!(
            "set dolt metrics.disabled true ({})",
            dolt_global.display()
        ));
    }

    fetch_duckdb(dry, &bin)?;
    fetch_sccache(dry, &bin)?;
    fetch_inotifywait(dry, &bin)?;
    Ok(())
}

fn read_dolt_global(path: &Path) -> Result<serde_json::Map<String, serde_json::Value>, String> {
    match std::fs::read_to_string(path) {
        Ok(text) if text.trim().is_empty() => Ok(Default::default()),
        Ok(text) => match serde_json::from_str::<serde_json::Value>(&text) {
            Ok(serde_json::Value::Object(m)) => Ok(m),
            _ => Err(format!("{} is not a JSON object", path.display())),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Default::default()),
        Err(e) => Err(format!("read {}: {e}", path.display())),
    }
}

fn dolt_metrics_disabled(path: &Path) -> bool {
    read_dolt_global(path)
        .is_ok_and(|m| m.get("metrics.disabled").and_then(|v| v.as_str()) == Some("true"))
}

fn set_dolt_metrics_disabled(path: &Path) -> Result<(), String> {
    let mut m = read_dolt_global(path)?;
    m.insert("metrics.disabled".into(), "true".into());
    let dir = path.parent().ok_or("no parent directory")?;
    std::fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    let tmp = dir.join(".config_global.json.new");
    let body = serde_json::to_string(&m).map_err(|e| e.to_string())?;
    std::fs::write(&tmp, body).map_err(|e| format!("write {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("install {}: {e}", path.display()))
}

/// Whether to build spira-env: `Ok(false)` for a release with no flake, an error when it has
/// one and nix is absent, because every unit resolves its tools from spira-env.
fn spira_env_plan(has_flake: bool, nix: Option<&str>, home: &str) -> Result<bool, String> {
    match (has_flake, nix) {
        (false, _) => Ok(false),
        (true, Some(_)) => Ok(true),
        (true, None) => Err(format!(
            "cannot build spira-env: this release carries flake.nix but nix is not on PATH; every unit resolves its tools from {home}/{} — put nix on PATH and re-run install",
            spira_config::SPIRA_ENV_REL
        )),
    }
}

/// Builds the pinned tool environment (`flake.nix` at the release root) into
/// `~/.local/lib/spira-env`; every unit's PATH and `dolt-beads.service`'s ExecStart resolve
/// dolt and bd from it. Idempotent: an unchanged lock rebuilds to the same store path. Once the
/// previous env is rooted it starts a garbage collection, which the install does not wait for.
fn build_spira_env(dry: bool, home: &str, release_root: Option<&Path>) -> Result<(), String> {
    let root = release_root.filter(|r| release::spira_env::has_flake(r));
    if !spira_env_plan(root.is_some(), which_prog("nix").as_deref(), home)? {
        info("skipping spira-env: no flake.nix/flake.lock in this release");
        return Ok(());
    }
    let root = root.expect("a plan to build implies a flake");
    let tailscale = tailscale_opted_in()?;
    let gc = match gc_plan(
        spira_config::process::cfg("SPIRA_NIX_PROFILE_BIN"),
        spira_config::process::cfg("SPIRA_RUN"),
        root,
    ) {
        Ok(g) => Some(g),
        Err(e) => {
            warn(&format!(
                "nix garbage will not be collected by this install: {e}"
            ));
            None
        }
    };
    let backend = runtime::units::from_env(std::sync::Arc::new(runtime::ports::WallClock));
    let units = match &backend {
        Ok(b) => Some(b.units()),
        Err(e) => {
            warn(&format!(
                "nix garbage will not be collected by this install: {e}"
            ));
            None
        }
    };
    build_spira_env_with(
        dry,
        home,
        root,
        tailscale,
        &run_ok,
        units.as_deref(),
        gc.as_ref(),
    )
}

use release::spira_env::{collect_nix_garbage, gc_plan, GcPlan, Runner};

fn build_spira_env_with(
    dry: bool,
    home: &str,
    root: &Path,
    tailscale: bool,
    run: Runner,
    units: Option<&dyn runtime::units::Units>,
    gc: Option<&GcPlan>,
) -> Result<(), String> {
    let out = Path::new(home).join(spira_config::SPIRA_ENV_REL);
    if dry {
        let target = release::spira_env::target(root, tailscale);
        would(&format!("run: nix build {target} -o {}", out.display()));
        would(
            "start nix-collect-garbage as a background unit once the previous spira-env is rooted",
        );
        return Ok(());
    }
    let run = |prog: &str, args: &[&str]| {
        run(prog, args).map_err(|e| {
            if prog == "nix" {
                format!("cannot build spira-env (is nix installed?): {e}")
            } else {
                e
            }
        })
    };
    let built = release::spira_env::build(
        &release::spira_env::Argv(&run),
        root,
        Path::new(home),
        tailscale,
    )?;
    if let Some(old) = built.replaced() {
        let prev = Path::new(home).join(spira_config::SPIRA_ENV_PREV_REL);
        info(&format!(
            "kept previous spira-env {} as a GC root at {}",
            old.display(),
            prev.display()
        ));
    }
    info(&format!("built spira-env at {}", out.display()));
    if let (Some(units), Some(gc)) = (units, gc) {
        match collect_nix_garbage(units, gc, &out) {
            Ok(name) => info(&format!("started nix garbage collection as {name}")),
            Err(w) => warn(&w),
        }
    }
    Ok(())
}

/// Fetch duckdb into ~/.local/bin when no duckdb is on PATH.
fn fetch_duckdb(dry: bool, bin: &Path) -> Result<(), String> {
    let have_duckdb = Command::new("timeout")
        .args([FIRST_RUN_SECS, "duckdb", "--version"])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if have_duckdb {
        skip("duckdb on PATH");
        return Ok(());
    }
    let arch = match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        other => return Err(format!("no duckdb build for architecture {other}")),
    };
    let url = format!("https://github.com/duckdb/duckdb/releases/download/v{DUCKDB_VERSION}/duckdb_cli-linux-{arch}.gz");
    let dest = bin.join("duckdb");
    if dry {
        would(&format!(
            "fetch duckdb {DUCKDB_VERSION} from {url} into {}",
            dest.display()
        ));
        return Ok(());
    }
    std::fs::create_dir_all(bin).map_err(|e| format!("cannot create {}: {e}", bin.display()))?;
    let gz = bin.join(".duckdb.download.gz");
    // batch-job: install downloads a pinned dependency once per host; bounded by curl --max-time 300.
    run_ok(
        "curl",
        &[
            "-fsSL",
            "--retry",
            "3",
            "--retry-all-errors",
            "--connect-timeout",
            "10",
            "--max-time",
            "300",
            "-o",
            &gz.to_string_lossy(),
            &url,
        ],
    )
    .map_err(|e| format!("cannot fetch duckdb from {url}: {e}"))?;
    // batch-job: unpacking the downloaded duckdb once per install; bounded at 120 s.
    let out = Command::new("timeout")
        .args(["120", "gunzip", "-c", &gz.to_string_lossy()])
        .output()
        .map_err(|e| format!("gunzip: {e}"))?;
    let _ = std::fs::remove_file(&gz);
    if !out.status.success() || out.stdout.is_empty() {
        return Err(format!("cannot unpack duckdb from {url}"));
    }
    let tmp = bin.join(".duckdb.new");
    std::fs::write(&tmp, &out.stdout)
        .map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))
        .map_err(|e| format!("chmod duckdb: {e}"))?;
    std::fs::rename(&tmp, &dest).map_err(|e| format!("cannot install {}: {e}", dest.display()))?;
    let ok = Command::new("timeout")
        .args([
            FIRST_RUN_SECS,
            dest.to_str().unwrap_or("duckdb"),
            "--version",
        ])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if !ok {
        return Err(format!("installed {} does not run", dest.display()));
    }
    info(&format!(
        "installed duckdb {DUCKDB_VERSION} at {}",
        dest.display()
    ));
    Ok(())
}

/// Fetch sccache into ~/.local/bin unless the sccache already resolvable on PATH already
/// reports the webdav backend (doctor::check_sccache's own bar — not a version comparison,
/// since that is the actual property both doctor and every build need). No `cargo` is
/// guaranteed present on a fresh box (acceptance run 37222619835 had neither cargo nor
/// sccache on PATH), so `cargo install sccache --features webdav` cannot be the
/// provisioning path install itself takes; fetch mozilla/sccache's own prebuilt release
/// binary instead, which already carries the feature (see SCCACHE_VERSION's comment).
fn fetch_sccache(dry: bool, bin: &Path) -> Result<(), String> {
    let current_help = Command::new("timeout")
        .args([FIRST_RUN_SECS, "sccache", "--help"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned());
    if current_help.as_deref().is_some_and(sccache_help_has_webdav) {
        skip("sccache on PATH with webdav backend");
        return Ok(());
    }
    let target = sccache_target(std::env::consts::ARCH)?;
    let url = sccache_url(target);
    let dest = bin.join("sccache");
    if dry {
        would(&format!(
            "fetch sccache {SCCACHE_VERSION} from {url} into {}",
            dest.display()
        ));
        return Ok(());
    }
    std::fs::create_dir_all(bin).map_err(|e| format!("cannot create {}: {e}", bin.display()))?;
    let tgz = bin.join(".sccache.download.tar.gz");
    // batch-job: install downloads a pinned dependency once per host; bounded by curl --max-time 300.
    run_ok(
        "curl",
        &[
            "-fsSL",
            "--retry",
            "3",
            "--retry-all-errors",
            "--connect-timeout",
            "10",
            "--max-time",
            "300",
            "-o",
            &tgz.to_string_lossy(),
            &url,
        ],
    )
    .map_err(|e| format!("cannot fetch sccache from {url}: {e}"))?;
    let member = sccache_tar_member(target);
    // batch-job: pulling the one binary member out of the downloaded tarball; bounded at 60 s.
    let out = Command::new("timeout")
        .args(["60", "tar", "-xzf", &tgz.to_string_lossy(), "-O", &member])
        .output()
        .map_err(|e| format!("tar: {e}"))?;
    let _ = std::fs::remove_file(&tgz);
    if !out.status.success() || out.stdout.is_empty() {
        return Err(format!("cannot unpack sccache from {url}"));
    }
    let tmp = bin.join(".sccache.new");
    std::fs::write(&tmp, &out.stdout)
        .map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))
        .map_err(|e| format!("chmod sccache: {e}"))?;
    std::fs::rename(&tmp, &dest).map_err(|e| format!("cannot install {}: {e}", dest.display()))?;
    let help = Command::new("timeout")
        .args([FIRST_RUN_SECS, dest.to_str().unwrap_or("sccache"), "--help"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
    if !sccache_help_has_webdav(&help) {
        return Err(format!(
            "installed {} does not report the webdav backend",
            dest.display()
        ));
    }
    info(&format!(
        "installed sccache {SCCACHE_VERSION} (webdav) at {}",
        dest.display()
    ));
    Ok(())
}

/// Fetch inotifywait into ~/.local/bin unless it is already on PATH. No sudo, so this
/// vendors inotify-tools' own statically-linked release binary rather than `apt install
/// inotify-tools` (see INOTIFY_TOOLS_VERSION's comment on why that binary is safe to vendor).
fn fetch_inotifywait(dry: bool, bin: &Path) -> Result<(), String> {
    if which_prog("inotifywait").is_some() {
        skip("inotifywait on PATH");
        return Ok(());
    }
    let arch = inotify_tools_arch(std::env::consts::ARCH)?;
    let url = inotify_tools_url(arch);
    let dest = bin.join("inotifywait");
    if dry {
        would(&format!(
            "fetch inotifywait {INOTIFY_TOOLS_VERSION} from {url} into {}",
            dest.display()
        ));
        return Ok(());
    }
    std::fs::create_dir_all(bin).map_err(|e| format!("cannot create {}: {e}", bin.display()))?;
    let tgz = bin.join(".inotify-tools.download.tar.gz");
    // batch-job: install downloads a pinned dependency once per host; bounded by curl --max-time 300.
    run_ok(
        "curl",
        &[
            "-fsSL",
            "--retry",
            "3",
            "--retry-all-errors",
            "--connect-timeout",
            "10",
            "--max-time",
            "300",
            "-o",
            &tgz.to_string_lossy(),
            &url,
        ],
    )
    .map_err(|e| format!("cannot fetch inotify-tools from {url}: {e}"))?;
    // batch-job: pulling the one binary member out of the downloaded tarball; bounded at 60 s.
    let out = Command::new("timeout")
        .args([
            "60",
            "tar",
            "-xzf",
            &tgz.to_string_lossy(),
            "-O",
            "usr/bin/inotifywait",
        ])
        .output()
        .map_err(|e| format!("tar: {e}"))?;
    let _ = std::fs::remove_file(&tgz);
    if !out.status.success() || out.stdout.is_empty() {
        return Err(format!("cannot unpack inotifywait from {url}"));
    }
    let tmp = bin.join(".inotifywait.new");
    std::fs::write(&tmp, &out.stdout)
        .map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))
        .map_err(|e| format!("chmod inotifywait: {e}"))?;
    std::fs::rename(&tmp, &dest).map_err(|e| format!("cannot install {}: {e}", dest.display()))?;
    // inotifywait --help exits 1 by design (inotify-tools' own release check relies on this
    // too); its first line names the binary, which is all that is worth asserting here.
    let help = Command::new("timeout")
        .args([
            FIRST_RUN_SECS,
            dest.to_str().unwrap_or("inotifywait"),
            "--help",
        ])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
    if !help.contains("inotifywait") {
        return Err(format!("installed {} does not run", dest.display()));
    }
    info(&format!(
        "installed inotifywait {INOTIFY_TOOLS_VERSION} at {}",
        dest.display()
    ));
    Ok(())
}

/// What linking the operator's commands did, one line each; an error is a command left unlinked.
fn operator_link_lines(home: &Path, releases: &Path, dry: bool) -> Result<Vec<String>, String> {
    use install::operator_links::{link, target, Linked, OPERATOR_COMMANDS};
    let mut lines = Vec::new();
    for name in OPERATOR_COMMANDS {
        if dry {
            lines.push(format!(
                "would: link ~/.local/bin/{name} -> {}",
                target(releases, name).display()
            ));
            continue;
        }
        lines.push(
            match link(home, releases, name).map_err(|e| format!("~/.local/bin/{name}: {e}"))? {
                Linked::Created => format!("linked ~/.local/bin/{name} through current"),
                Linked::Replaced(old) => format!(
                    "relinked ~/.local/bin/{name} through current (was {})",
                    old.display()
                ),
                Linked::Unchanged => {
                    format!("already done: ~/.local/bin/{name} links through current")
                }
            },
        );
    }
    Ok(lines)
}

fn link_operator_commands(dry: bool) -> Result<(), String> {
    let home = nonempty_env("HOME").ok_or("HOME is not set")?;
    let releases = spira_config::process::cfg("SPIRA_RELEASES")?;
    for l in operator_link_lines(Path::new(&home), Path::new(&releases), dry)? {
        println!("  {l}");
    }
    Ok(())
}

fn info(s: &str) {
    println!("  {s}");
}
fn skip(s: &str) {
    println!("  already done: {s}");
}
fn would(s: &str) {
    println!("  would: {s}");
}
fn warn(s: &str) {
    eprintln!("  WARN: {s}");
}

/// Run a bare-name tool, inheriting stdio, returning its exit code (127 on a spawn failure).
fn tool_status(name: &str, args: &[&str]) -> i32 {
    // batch-job: this runs whatever its caller names, as long as that takes
    Command::new(name)
        .args(args)
        .status()
        .map(|s| s.code().unwrap_or(1))
        .unwrap_or(127)
}

struct ChannelPlugin<'a> {
    ephemeral: bool,
    dry: bool,
    releases: &'a str,
    /// The client's program, when it is on `PATH`.
    claude: Option<&'a str>,
    managed: &'a Path,
    /// The config the later command has to be given.
    toml: &'a str,
    /// The plugin is all the caller asked for, so an absent client fails rather than warns.
    required: bool,
}

/// The channel plugin, then what root still has to write for the client to register it; the
/// managed file is only ever read. Whether anything changed.
fn channel_plugin_phase(it: ChannelPlugin, warn: &mut dyn FnMut(&str)) -> Result<bool, String> {
    if it.ephemeral {
        skip("channel plugin skipped (--ephemeral)");
        return Ok(false);
    }
    if it.releases.is_empty() {
        return Err("SPIRA_RELEASES is not set".into());
    }
    let mode = if it.dry {
        claude_channel::Mode::Dry
    } else {
        claude_channel::Mode::Run {
            claude_on_path: it.claude.is_some(),
        }
    };
    if let Some(warning) = claude_channel::absent_warning(mode, Path::new(it.releases), it.toml) {
        if it.required {
            return Err(format!(
                "{}; install the agent client, then run this command again",
                claude_channel::CLIENT_ABSENT
            ));
        }
        warn(&warning);
        return Ok(false);
    }
    if !it.dry {
        info("installing the spira-sub channel plugin");
    }
    let ran = claude_channel::phase(Path::new(it.releases), mode, &mut would, &mut |argv| {
        tool_status(
            it.claude.unwrap_or("claude"),
            &argv.iter().map(String::as_str).collect::<Vec<_>>(),
        )
    })?;
    let admitted = std::fs::read_to_string(it.managed)
        .is_ok_and(|text| spira_config::claude_channel::admits_spira_sub(&text).is_ok());
    if !admitted {
        warn(&spira_config::claude_channel::how_to_admit(
            &it.managed.display().to_string(),
        ));
    }
    Ok(ran)
}

/// Every `*.toml` directly inside `dir`, sorted — the operator's own fragments, composed after
/// the shipped default. An absent directory is no fragments.
fn operator_fragments(dir: &Path) -> Vec<String> {
    let mut found: Vec<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "toml"))
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    found.sort();
    found
}

fn tool_output(name: &str, args: &[&str], extra_env: &[(&str, &str)]) -> (i32, String) {
    // batch-job: this runs whatever its caller names, as long as that takes
    let mut c = Command::new(name);
    c.args(args);
    for (k, v) in extra_env {
        c.env(k, v);
    }
    match c.output() {
        Ok(o) => (
            o.status.code().unwrap_or(1),
            format!(
                "{}{}",
                String::from_utf8_lossy(&o.stdout),
                String::from_utf8_lossy(&o.stderr)
            ),
        ),
        Err(e) => (127, format!("cannot run {name}: {e}")),
    }
}

/// `spira.instance` from the config alone — `SPIRA_INSTANCE` removed from the environment it is
/// resolved against, since the override would otherwise answer for the file. `None` while no
/// config file exists yet.
fn configured_instance() -> Option<String> {
    let spec = spira_config::process::spec().ok()?;
    if !spec.split(':').any(|p| Path::new(p).is_file()) {
        return None;
    }
    let mut env: std::collections::BTreeMap<String, String> = std::env::vars().collect();
    env.remove("SPIRA_INSTANCE");
    let home = spira_config::resolve::locate_home_for_process().ok()?;
    spira_config::resolve::resolve_instance(&env, &home).ok()
}

fn refuse_instance(c: &install::guards::Conflict) -> ExitCode {
    eprintln!("install: {}", c.message);
    eprintln!("install:   remedy: {}", c.remedy);
    ExitCode::from(2)
}

/// The launcher declares `SPIRA_TOML` and `SPIRA_RELEASE`; install refuses, naming the key,
/// without either. The release's `bin/`+`spira/` go ahead of the operator's PATH, and the
/// releases directory is the config's `spira.releases`.
fn require_declared_config_and_release() -> Result<(), String> {
    let root = install::guards::require_declared(
        nonempty_env("SPIRA_TOML").as_deref(),
        nonempty_env(spira_config::RELEASE_ENV).as_deref(),
    )?;
    let path = std::env::var("PATH").unwrap_or_default();
    let bin = root.join("bin");
    if !path.split(':').any(|p| Path::new(p) == bin) {
        std::env::set_var(
            "PATH",
            format!("{}:{}:{path}", bin.display(), root.join("spira").display()),
        );
    }
    std::env::set_var(
        "SPIRA_RELEASES",
        spira_config::process::cfg("SPIRA_RELEASES")?,
    );
    Ok(())
}

fn main() -> ExitCode {
    install::telemetry::meter_to("install", run_main)
}

fn run_main() -> (ExitCode, Endpoint) {
    let opts = match parse_args_from(std::env::args().skip(1)) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("install: {e}");
            return (ExitCode::from(2), Endpoint::Process);
        }
    };
    match proc_starts_or_declared(
        opts.proc_starts,
        opts.system_user,
        require_declared_config_and_release,
    ) {
        Ok(true) => standalone_proc_starts(opts.instance.as_deref(), opts.dry),
        Ok(false) => (run_declared(opts), Endpoint::Process),
        Err(e) => {
            eprintln!("install: {e}");
            (ExitCode::from(2), Endpoint::Process)
        }
    }
}

/// What `--channel-plugin` reads from its host.
struct ChannelHost<'a> {
    home: Option<String>,
    releases: String,
    managed: &'a Path,
    toml: String,
    put_local_bin_on_path: &'a dyn Fn(&str),
    /// Asked after `put_local_bin_on_path`: the client lives in that directory.
    claude: &'a dyn Fn() -> Option<String>,
}

fn real_channel_host() -> ChannelHost<'static> {
    ChannelHost {
        home: std::env::var("HOME").ok(),
        releases: nonempty_env("SPIRA_RELEASES").unwrap_or_default(),
        managed: Path::new(system_paths::CLAUDE_MANAGED_SETTINGS),
        toml: spira_config::process::spec().unwrap_or_default(),
        put_local_bin_on_path: &|home| {
            put_local_bin_on_path(home);
        },
        claude: &|| which_prog("claude"),
    }
}

fn host_channel_plugin(
    opts: &Opts,
    host: &ChannelHost,
    required: bool,
    warn: &mut dyn FnMut(&str),
) -> Result<bool, String> {
    let claude = (host.claude)();
    let it = ChannelPlugin {
        ephemeral: opts.ephemeral,
        dry: opts.dry,
        releases: &host.releases,
        claude: claude.as_deref(),
        managed: host.managed,
        toml: &host.toml,
        required,
    };
    channel_plugin_phase(it, warn)
}

/// The hooks phase's share of the plugin: the rest of the install stands without it.
fn hooks_channel_plugin(
    opts: &Opts,
    host: &ChannelHost,
    warn: &mut dyn FnMut(&str),
) -> Result<bool, String> {
    host_channel_plugin(opts, host, false, warn)
}

/// `--channel-plugin` runs the channel plugin phase and nothing else, giving its exit code;
/// every other invocation goes to `rest`.
fn channel_plugin_or(
    opts: Opts,
    host: ChannelHost,
    warn: &mut dyn FnMut(&str),
    rest: impl FnOnce(Opts) -> u8,
) -> u8 {
    if !opts.channel_plugin {
        return rest(opts);
    }
    let Some(home) = host.home.as_deref() else {
        eprintln!("install: HOME is unset");
        return 2;
    };
    (host.put_local_bin_on_path)(home);
    match host_channel_plugin(&opts, &host, true, warn) {
        Ok(_) => 0,
        Err(why) => {
            eprintln!("install: phase channel plugin failed — {why}");
            2
        }
    }
}

/// Every mode that runs in the declared environment.
fn run_declared(opts: Opts) -> ExitCode {
    let mut full = None;
    let code = channel_plugin_or(opts, real_channel_host(), &mut warn, |opts| {
        full = Some(install_or_system_user(opts));
        0
    });
    full.unwrap_or_else(|| ExitCode::from(code))
}

fn install_or_system_user(opts: Opts) -> ExitCode {
    let requested = opts
        .instance
        .clone()
        .or_else(|| nonempty_env("SPIRA_INSTANCE"));
    let ephemeral = opts.ephemeral && requested.is_none();
    if let Some(p) = nonempty_env("CONFIGURE_PROD") {
        std::env::set_var("SPIRA_PROD", p);
    }
    let mut instance = if ephemeral {
        format!("eph-{}", std::process::id())
    } else {
        match install::guards::settle_instance(
            requested.as_deref(),
            configured_instance().as_deref(),
        ) {
            Ok(i) => i,
            Err(c) => return refuse_instance(&c),
        }
    };
    std::env::set_var("SPIRA_INSTANCE", &instance);

    if opts.system_user {
        return standalone_system_user(&instance, opts.dry);
    }
    // ---- phase -1: dependencies ----------------------------------------------------------
    // Install provides what its own doctor demands BEFORE the preflight judges the host
    // (law-install-installs-every-dependency, sp-k0n0j): a fresh host used to fail preflight on
    // two things install could have supplied — dolt's telemetry flag and duckdb.
    phase("phase -1: dependencies");
    if let Err(e) = dependencies(opts.dry) {
        eprintln!("install: {e}");
        return ExitCode::from(1);
    }

    // ---- phase 0: preflight -------------------------------------------------------------
    phase("phase 0: preflight");
    // doctor is a compiled binary now (sp-yyk47, merged on top of this crate's own
    // sp-31dm0) — was doctor.sh.
    let (rc, out) = tool_output("doctor", &[], &[("SPIRA_DOCTOR_INSTALLING", "1")]);
    for l in out.lines() {
        println!("  {l}");
    }
    if rc != 0 {
        eprintln!("\ninstall: preflight failed — see doctor output above");
        return ExitCode::from(1);
    }
    info("preflight passed");

    // ---- phase 0.5: conflicts -------------------------------------------------------------
    if nonempty_env("SPIRA_INSTALL_CONFLICT_CONSIDERED").is_none() {
        phase("phase 0.5: conflict checks");
        if let Err(c) = conflicts(&instance) {
            eprintln!("install: CONFLICT — {}", c.message);
            eprintln!("install:   remedy: {}", c.remedy);
            eprintln!("install:   override: SPIRA_INSTALL_CONFLICT_CONSIDERED=1");
            return ExitCode::from(5);
        }
        info("conflict checks clear");
    }

    if let Some(p) = nonempty_env("CONFIGURE_PROD") {
        let has_conf = Path::new(&p).join("conf.sh").is_file();
        if let Err(e) = install::guards::configure_prod_guard(&p, has_conf) {
            eprintln!("install: {e}");
            return ExitCode::from(1);
        }
    }

    // ---- phase 1: config --------------------------------------------------------------
    phase("phase 1: config");
    // The one config (per Ryan 2026-10-07): the file SPIRA_TOML names — normally
    // produced by `release install-tarball` from the operator's answers. One already there is
    // validated and used, never overwritten; a missing one is produced here (asked for on a
    // terminal; with no terminal the refusal names each missing input).
    let mut changes = 0u32;
    if opts.dry {
        would("ensure the config SPIRA_TOML names (spira-config init)");
    } else {
        let conf_d = match spira_config::resolve::locate_home_for_process() {
            Ok(h) => spira_config::resolve::default_conf_d(&h),
            Err(e) => {
                eprintln!("install: phase config failed — {e}");
                return ExitCode::from(2);
            }
        };
        match spira_config::init::ensure_from_cli(None, None, &Default::default(), &conf_d) {
            Ok(spira_config::init::Outcome::Existing(p)) => {
                skip(&format!("config exists at {}", p.display()))
            }
            Ok(spira_config::init::Outcome::Written(p)) => {
                info(&format!("wrote {}", p.display()));
                changes += 1;
            }
            Err(e) => {
                eprintln!("install: phase config failed — {e}");
                return ExitCode::from(2);
            }
        }
    }

    if !ephemeral {
        match install::guards::settle_instance(
            requested.as_deref(),
            configured_instance().as_deref(),
        ) {
            Ok(i) => {
                instance = i;
                std::env::set_var("SPIRA_INSTANCE", &instance);
            }
            Err(c) => return refuse_instance(&c),
        }
    }

    // Resolve the locations the rest of install reads, now that the config exists. They
    // were read straight from this process's environment, which a fresh host never sets,
    // so the database phase initialised "" (sp-xbxcb). install.sh used to source conf.sh here.
    for (key, required) in [
        ("SPIRA_DB", true),
        ("SPIRA_RUN", true),
        ("SPIRA_DOLT_DATA", false),
        ("SPIRA_RELEASES", false),
        (spira_config::build_dir::BASE_ENV, false),
    ] {
        if nonempty_env(key).is_some() {
            continue;
        }
        match spira_config::resolve::key_for_process(key) {
            Ok(v) if !v.trim().is_empty() => {
                info(&format!("{key} = {v} (resolved from config)"));
                std::env::set_var(key, v);
            }
            Ok(_) | Err(_) if !required => {}
            Ok(_) => {
                eprintln!("install: {key} resolved empty — refusing to continue");
                return ExitCode::from(2);
            }
            Err(e) => {
                eprintln!("install: cannot resolve {key}: {e}");
                return ExitCode::from(2);
            }
        }
    }

    // ---- phase 1.5: same-user spira_lc credential ---------------------------------------
    phase("phase 1.5: spira-lc same-user credential");
    {
        let cred = same_user_credential_path();
        for path in [cred.clone(), format!("{cred}-ro")] {
            if Path::new(&path).is_file() {
                skip(&format!("{path} already exists"));
            } else if opts.dry {
                would(&format!("would create {path} (0600)"));
            } else if let Err(e) = create_same_user_credential(&path) {
                eprintln!("install: phase credential failed — {e}");
                return ExitCode::from(2);
            } else {
                info(&format!("create {path}"));
            }
        }
    }

    // ---- phase 2: build -----------------------------------------------------------------
    phase("phase 2: build");
    if opts.skip_build || opts.ephemeral {
        skip("build skipped (--skip-build or --ephemeral)");
    } else if opts.dry {
        would("run: spira/build.sh");
    } else {
        info("running build.sh");
        if tool_status("build.sh", &[]) != 0 {
            eprintln!("install: phase build failed — build.sh exited non-zero");
            return ExitCode::from(2);
        }
    }

    // ---- phase 3: database --------------------------------------------------------------
    phase("phase 3: database");
    let db = nonempty_env("SPIRA_DB").unwrap_or_default();
    let dolt_data =
        match install::guards::require_dolt_data(nonempty_env("SPIRA_DOLT_DATA").as_deref()) {
            Ok(d) => d,
            Err(e) => {
                eprintln!("install: phase database failed — {e}");
                return ExitCode::from(2);
            }
        };
    {
        let own_remotes = git_remotes(&db.to_string());
        let ancestor_git = ancestor_git_dir(Path::new(&db).parent());
        if let Err(e) = install::guards::db_git_guard(&db, &own_remotes, ancestor_git.as_deref()) {
            eprintln!("install: {e}");
            return ExitCode::from(2);
        }
    }
    let mut dolt_bg: Option<std::process::Child> = None;
    if !Path::new(&dolt_data).is_dir() {
        if opts.dry {
            would(&format!("create Dolt data directory: {dolt_data}"));
        } else {
            info(&format!("create Dolt data directory: {dolt_data}"));
            let _ = std::fs::create_dir_all(&dolt_data);
            changes += 1;
        }
    } else {
        skip(&format!("Dolt data directory exists: {dolt_data}"));
    }
    let yaml_dest = format!("{dolt_data}/dolt-server.yaml");
    let yaml_tpl = format!("{}/dolt-server.yaml", bootstrap::templates_dir().display());
    changes += place_dolt_yaml(
        &yaml_tpl,
        &yaml_dest,
        &[("@SPIRA_DOLT_DATA@", &dolt_data)],
        opts.dry,
    );
    let dolt_port: u16 = read_yaml_port(&yaml_dest).unwrap_or(3307);
    if Path::new(&db).join(".beads").is_dir() {
        if let Ok(meta) = std::fs::read_to_string(Path::new(&db).join(".beads/metadata.json")) {
            if meta.contains("\"dolt_mode\"") && meta.contains("\"embedded\"") {
                eprintln!("install: phase database failed — existing store at {db} is embedded (one lock, all clients queue), and install serves server stores only; move {db}/.beads aside (its beads are not migrated) and re-run install to create one");
                return ExitCode::from(2);
            }
        }
        let bead_count = store_bead_count();
        skip(&format!("database exists at {db} ({bead_count} bead(s))"));
    } else {
        if opts.dry {
            would(&format!(
                "start dolt server and run: spira-lc admin-create-beads (the beads store at {db})"
            ));
        } else {
            info(&format!("initialising database at {db}"));
            let _ = std::fs::create_dir_all(&db);
            let id_prefix = match spira_config::resolve::key_for_process("SPIRA_ID_PREFIX") {
                Ok(v) if !v.trim().is_empty() => v.trim().to_string(),
                Ok(_) => {
                    eprintln!(
                        "install: spira.id_prefix resolved empty — refusing to init the database"
                    );
                    return ExitCode::from(2);
                }
                Err(e) => {
                    eprintln!("install: cannot resolve spira.id_prefix: {e}");
                    return ExitCode::from(2);
                }
            };
            let lc = match spira_store::lifecycle_row::lc_bin() {
                Ok(lc) => lc,
                Err(e) => {
                    eprintln!("install: phase database failed — {e}");
                    return ExitCode::from(2);
                }
            };
            if which_prog("dolt").is_none() {
                eprintln!("install: phase database failed — dolt is not on PATH — required to init the database");
                return ExitCode::from(2);
            }
            if !tcp_up(dolt_port) {
                info(&format!(
                    "starting dolt server on port {dolt_port} for database init"
                ));
                let yaml = format!("{dolt_data}/dolt-server.yaml");
                // batch-job: child is spawned or exec-replaced, not awaited under a deadline
                dolt_bg = Command::new("dolt")
                    .args(["sql-server", "--config", &yaml])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                    .ok();
                if !wait_tcp(dolt_port, 30) {
                    if let Some(mut c) = dolt_bg.take() {
                        let _ = c.kill();
                    }
                    eprintln!("install: phase database failed — dolt server did not start on port {dolt_port} within 30s");
                    return ExitCode::from(2);
                }
            }
            let ready_max: u64 = nonempty_env("SPIRA_INSTALL_DOLT_READY_WAIT")
                .and_then(|v| v.parse().ok())
                .unwrap_or(120);
            if !wait_dolt_query(dolt_port, ready_max) {
                if let Some(mut c) = dolt_bg.take() {
                    let _ = c.kill();
                }
                eprintln!("install: phase database failed — dolt server on port {dolt_port} did not answer queries within {ready_max}s");
                return ExitCode::from(2);
            }
            let dbname = Path::new(&db)
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            let created = install::orchestrate::create_beads(
                &HostDeps,
                &mut || create_beads_store(&lc, &id_prefix, dolt_port, &dbname),
                &mut || clean_partial_init(&db, &dbname, dolt_port),
            );
            if let Err(out) = created {
                eprint!("{out}");
                if let Some(mut c) = dolt_bg.take() {
                    let _ = c.kill();
                }
                eprintln!("install: phase database failed — spira-lc admin-create-beads failed");
                return ExitCode::from(2);
            }
            changes += 1;
        }
    }

    let metrics_off = spira_config::bounded::bounded_for("dolt", FIRST_RUN_SECS)
        .args(["config", "--global", "--get", "metrics.disabled"])
        .output()
        .map(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).trim() == "true")
        .unwrap_or(false);
    if metrics_off {
        skip("dolt metrics.disabled already true");
    } else if opts.dry {
        would("run: dolt config --global --add metrics.disabled true");
    } else if spira_config::bounded::bounded_for("dolt", FIRST_RUN_SECS)
        .args(["config", "--global", "--add", "metrics.disabled", "true"])
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
    {
        info("set dolt metrics.disabled true (dolt config --global)");
        changes += 1;
    } else {
        eprintln!("install: could not set metrics.disabled — run: dolt config --global --add metrics.disabled true");
    }

    // The server spawned for the database init gives the port back to phase 4's unit.
    if let Some(mut c) = dolt_bg.take() {
        let _ = c.kill();
        let close_wait: u64 = nonempty_env("SPIRA_INSTALL_DOLT_CLOSE_WAIT")
            .and_then(|v| v.parse().ok())
            .unwrap_or(30);
        wait_tcp_down(dolt_port, close_wait);
    }

    // ---- phase 4: units -------------------------------------------------------------------
    phase("phase 4: units");
    let prod = nonempty_env("SPIRA_PROD").unwrap_or_default();
    if nonempty_env("SPIRA_INSTALL_PROD_GIT_CONSIDERED").is_none() {
        let is_git = is_git_checkout(&prod);
        let releases = nonempty_env("SPIRA_RELEASES").unwrap_or_default();
        if let Err(e) = install::guards::prod_guard(&prod, is_git, false, &releases) {
            eprintln!("install: {e}");
            return ExitCode::from(2);
        }
    }
    if opts.dry {
        would("run: mail ensure operator");
    } else if tool_status("mail", &["ensure", "operator"]) != 0 {
        eprintln!("install: phase units failed — could not create the operator mailbox (mail ensure operator)");
        return ExitCode::from(2);
    }
    if !opts.dry {
        if let Err(e) = bootstrap::ensure_reader_mailboxes() {
            eprintln!("install: phase units failed — {e}");
            return ExitCode::from(2);
        }
    }

    let manifest = match bootstrap::manifest_from_env(&instance) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("install: {e}");
            return ExitCode::from(2);
        }
    };
    let host = match bootstrap::host_from_env(&instance) {
        Ok(h) => h,
        Err(e) => {
            eprintln!("install: {e}");
            return ExitCode::from(2);
        }
    };
    let systemctl = RealSystemctl::from_env();

    if let Err(lines) = checks::preflight_unless_forced(
        nonempty_env("SPIRA_INSTALL_FORCE").is_some(),
        &instance,
        &host,
        &systemctl,
    ) {
        for l in lines {
            eprintln!("install: {l}");
        }
        return ExitCode::from(2);
    }

    if opts.dry {
        let dir = bootstrap::unit_dir();
        let templates_dir = bootstrap::templates_dir();
        let suspended = bootstrap::suspended_set();
        let no = |s: &str| suspended.contains(s);
        let ctx = Ctx {
            unit_dir: &dir,
            templates_dir: &templates_dir,
            host: &host,
            manifest: &manifest,
            systemctl: &systemctl,
            suspended: &no,
            world_halted: bootstrap::world_halted(),
        };
        match install_units::diff(&ctx) {
            Ok(lines) if lines.is_empty() => skip("all units match what would be rendered"),
            Ok(lines) => {
                for l in lines {
                    println!("  {l}");
                }
            }
            Err(e) => println!("  {e}"),
        }
    } else {
        info(&format!("installing units for instance '{instance}'"));
        let dir = bootstrap::unit_dir();
        let _ = std::fs::create_dir_all(&dir);
        if let Some(run) = nonempty_env("SPIRA_RUN") {
            let _ = std::fs::create_dir_all(&run);
            let _ = std::fs::create_dir_all(Path::new(&run).join("watchd"));
        }
        for base in spira_config::build_dir::configured_bases()
            .iter()
            .map(|b| b.display().to_string())
        {
            // Each owned build directories' base: leases make <repo>/<n> under it.
            match std::fs::create_dir_all(&base) {
                Ok(()) => info(&format!("dwarf build base ready at {base}")),
                Err(e) => {
                    eprintln!("install: cannot create the dwarf build base {base} (dwarf_build_base): {e}");
                    return ExitCode::from(2);
                }
            }
        }
        for (from, to) in
            spira_config::build_dir::migrate_flat(&spira_config::build_dir::configured_bases())
        {
            info(&spira_config::build_dir::describe_move(
                &from,
                to.as_deref(),
            ));
        }
        match install::kit_bump::remove_retired(Path::new(&host.run)) {
            Ok(removed) => removed
                .iter()
                .for_each(|p| info(&format!("removed the retired {}", p.display()))),
            Err(e) => {
                eprintln!("install: {e}");
                return ExitCode::from(2);
            }
        }
        let templates_dir = bootstrap::templates_dir();
        let suspended = bootstrap::suspended_set();
        let no = |s: &str| suspended.contains(s);
        let adapter = bootstrap::declared(release::deploy::KEY).unwrap_or_default();
        let report = match install::orchestrate::phase_4_units(
            &dir,
            &templates_dir,
            &host,
            &manifest,
            &systemctl,
            &no,
            bootstrap::world_halted(),
            &adapter,
        ) {
            Ok(install::orchestrate::Phase4::Installed(report)) => Some(report),
            Ok(install::orchestrate::Phase4::Aside(line)) => {
                println!("{line}");
                None
            }
            Err(e) => {
                eprintln!("install: {e}");
                return ExitCode::from(2);
            }
        };
        if let Some(report) = report {
            for e in &report.errors {
                eprintln!("install: {e}");
            }
            if !report.errors.is_empty() {
                eprintln!("install: phase units failed");
                return ExitCode::from(2);
            }
            for u in &report.retired {
                println!(
                    "retired   {u} (a previous release installed it; this one does not ship it)"
                );
            }
            for u in &report.written {
                println!("installed {u}");
            }
            changes += 1;
            let bp = read_yaml_port(&format!("{dolt_data}/dolt-server.yaml")).unwrap_or(3307);
            info(&format!("waiting for dolt-beads.service on port {bp}"));
            let pwt: u64 = nonempty_env("SPIRA_INSTALL_DOLT_WAIT")
                .and_then(|v| v.parse().ok())
                .unwrap_or(60);
            if !wait_tcp(bp, pwt) {
                eprintln!("install: phase units failed — dolt-beads.service is active but not listening on {bp} after {pwt}s");
                return ExitCode::from(2);
            }
            info(&format!("dolt-beads.service listening on port {bp}"));
            let db_max = db_wait_secs();
            let answered = spira_store::lifecycle_row::lc_bin().and_then(|lc| {
            if install::orchestrate::wait_for_store(&HostDeps, &lc, db_max) {
                Ok(())
            } else {
                Err(format!("the beads store did not answer spira-lc admin-store ping within {db_max}s after dolt-beads.service started"))
            }
        });
            if let Err(e) = answered {
                eprintln!("install: phase units failed — {e}");
                return ExitCode::from(2);
            }
            info("beads store accepting connections");
        }
    }

    let (mut users_changed, mut store_changed) = (false, false);
    let stores = install::orchestrate::store_phases(
        &mut || content_reader_step(opts.dry).map(|changed| users_changed = changed),
        &mut || {
            control_store_step(opts.dry, &systemctl, Path::new(&host.run))
                .map(|changed| store_changed = changed)
        },
        &mut || {
            if opts.dry {
                would("run: spira/seed.sh (skips statutes already in force)");
                return Ok(());
            }
            seed_phase()
        },
    );
    if let Err((name, e)) = stores {
        eprintln!("install: phase {name} failed — {e}");
        return ExitCode::from(2);
    }
    changes += u32::from(users_changed) + u32::from(store_changed);

    // Certify locks of rounds that ended while nothing removed them: swept once per registered
    // repo. Never fatal: a lock left behind costs a file, not a round.
    if opts.dry {
        would("run: queue round sweep-locks --all");
    } else if nonempty_env("SPIRA_INSTALL_LC_STORE_CONSIDERED").is_some() {
        skip("certify-lock sweep: no lifecycle store to say which rounds ended");
    } else {
        let queue = match spira_config::release_env::tool("queue") {
            Ok(q) => q,
            Err(e) => {
                eprintln!("install: {e}");
                return ExitCode::from(2);
            }
        };
        let (rc, out) = tool_output(&queue, &["round", "sweep-locks", "--all"], &[]);
        print!("{out}");
        if rc != 0 {
            info(&format!(
                "certify-lock sweep exited {rc}; the next round verb removes the locks"
            ));
        }
    }

    // Linger.
    let linger_user = nonempty_env("USER").unwrap_or_else(whoami);
    let cur_linger = spira_config::bounded::bounded("loginctl")
        .args(["show-user", &linger_user, "-p", "Linger"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();
    if cur_linger == "Linger=yes" {
        skip(&format!("linger already enabled for {linger_user}"));
    } else if opts.dry {
        would(&format!("run: loginctl enable-linger {linger_user}"));
    } else {
        let _ = spira_config::bounded::bounded("loginctl")
            .args(["enable-linger", &linger_user])
            .status();
        if let Some(run) = nonempty_env("SPIRA_RUN") {
            let _ = std::fs::create_dir_all(&run);
            let _ = std::fs::write(Path::new(&run).join("install-linger-enabled"), "");
        }
        info(&format!("enabled linger for {linger_user}"));
        changes += 1;
    }

    // ---- phase 4.7: desired state ---------------------------------------------------------
    phase("phase 4.7: desired state");
    let release_root = nonempty_env("SPIRA_HOME")
        .map(|h| {
            PathBuf::from(h)
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_default()
        })
        .unwrap_or_default();
    let default_doc = release_root.join("desired-state/examples/default.toml");
    if !opts.dry && !default_doc.is_file() {
        skip(&format!(
            "no default desired state at {} — this install carries none to compose",
            default_doc.display()
        ));
    } else if opts.dry {
        would(&format!(
            "run: spira compose {} + every *.toml in SPIRA_DESIRED_FRAGMENTS_DIR",
            default_doc.display()
        ));
    } else {
        let mut docs = vec![default_doc.to_string_lossy().into_owned()];
        if let Ok(dir) = spira_config::process::cfg("SPIRA_DESIRED_FRAGMENTS_DIR") {
            docs.extend(operator_fragments(Path::new(&dir)));
        }
        let args: Vec<&str> = std::iter::once("compose")
            .chain(docs.iter().map(String::as_str))
            .collect();
        let (rc, out) = tool_output("spira", &args, &[]);
        print!("{out}");
        if rc != 0 {
            eprintln!("install: phase desired state failed — spira compose exited {rc}; the section specs were not published");
            return ExitCode::from(2);
        }
        changes += 1;
    }

    // ---- phase 4.8: round record files ----------------------------------------------------
    phase("phase 4.8: round record files");
    if let Err(e) = round_records_phase(opts.dry) {
        eprintln!("install: phase round record files failed — {e}");
        return ExitCode::from(2);
    }

    // ---- phase 4.9: funnel mapping --------------------------------------------------------
    phase("phase 4.9: funnel mapping");
    if let Err(e) = funnel_phase(opts.dry) {
        eprintln!("install: phase funnel mapping failed — {e}");
        return ExitCode::from(2);
    }

    // ---- phase 5: hooks -------------------------------------------------------------------
    phase("phase 5: hooks");
    let repo = nonempty_env("SPIRA_REPO").unwrap_or_default();
    if Path::new(&repo).join(".git").is_dir() || Path::new(&repo).join(".git").is_file() {
        if opts.dry {
            would(&format!("run: spira/exclude.sh install {repo}"));
        } else {
            let (rc, out) = tool_output("exclude.sh", &["install", &repo], &[]);
            print!("{out}");
            if rc != 0 {
                eprintln!("install: phase hooks failed — exclude.sh install failed — core.hooksPath not set");
                return ExitCode::from(2);
            }
        }
    } else {
        skip(&format!(
            "no git checkout at {repo} — no commit hooks to arm"
        ));
    }

    if opts.ephemeral || opts.no_session_hook {
        skip("session hook skipped (--ephemeral or --no-session-hook)");
    } else if opts.dry {
        would("run: release session-hook install");
    } else {
        info("installing session hook");
        if tool_status("release", &["session-hook", "install"]) != 0 {
            eprintln!("install: phase hooks failed — release session-hook install failed");
            return ExitCode::from(2);
        }
        changes += 1;
    }

    match hooks_channel_plugin(&opts, &real_channel_host(), &mut warn) {
        Ok(ran) => changes += u32::from(ran),
        Err(why) => {
            eprintln!("install: phase hooks failed — {why}");
            return ExitCode::from(2);
        }
    }

    if let Some(glob) = nonempty_env("SPIRA_ALERT_GLOB") {
        if opts.ephemeral {
            skip("alert intake skipped (--ephemeral)");
        } else if opts.dry {
            would(&format!(
                "run: release intake install (SPIRA_ALERT_GLOB={glob})"
            ));
        } else {
            info(&format!("wiring alert intake for SPIRA_ALERT_GLOB={glob}"));
            let (_, out) = tool_output("release", &["intake", "install"], &[]);
            print!("{out}");
        }
    } else {
        skip("alert intake skipped (SPIRA_ALERT_GLOB not set or --ephemeral)");
    }

    // ---- phase 6: cockpit -------------------------------------------------------------------
    phase("phase 6: cockpit");
    if which_prog("tmux").is_some()
        && spira_config::bounded::bounded("tmux")
            .args(["list-panes", "-a"])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    {
        let panel = spira_config::bounded::bounded("tmux")
            .args(["list-panes", "-a", "-F", "#{@cockpit}"])
            .output()
            .map(|o| {
                String::from_utf8_lossy(&o.stdout)
                    .lines()
                    .filter(|l| *l == "panel")
                    .count()
            })
            .unwrap_or(0);
        if panel > 0 {
            skip("cockpit panes already present");
        } else if opts.dry {
            would("run: layout up");
        } else {
            info("building cockpit panes");
            let _ = tool_status("layout", &["up"]);
            changes += 1;
        }
    } else {
        info("tmux server not reachable — build the cockpit when ready:");
        info("  layout up");
    }

    if let Err(e) = link_operator_commands(opts.dry) {
        eprintln!("install: the operator's commands were not linked: {e}");
        return ExitCode::from(1);
    }

    // ---- phase 7: verify --------------------------------------------------------------------
    phase("phase 7: verify");
    if opts.dry {
        if changes > 0 {
            info(&format!(
                "dry-run complete — {changes} change(s) would be made"
            ));
        } else {
            info("dry-run complete — no changes needed");
        }
        info("running ready.sh in read-only mode to show current state");
        let (_, out) = tool_output("ready.sh", &[], &[]);
        for l in out.lines() {
            println!("  {l}");
        }
        return ExitCode::SUCCESS;
    }

    // Every config write is behind us: restart loom so its watched baseline is the final file
    // and it cannot exit for restart mid-readiness.
    // The installed unit is instance-qualified (spira-loom-<instance>.service); a bare
    // "spira-loom.service" is "not found", so loom was never restarted here.
    let loom_unit = spira_config::unit::unit_name("loom", "service", &instance);
    // batch-job: one restart of a service during install; bounded by timeout 30.
    let _ = Command::new("timeout")
        .args(["30", "systemctl", "--user", "restart", &loom_unit])
        .status();

    println!();
    let ready_rc = tool_status("ready.sh", &[]);
    if ready_rc == 0 {
        println!("\ninstall: done — Spira is ready.");
        ExitCode::SUCCESS
    } else {
        eprintln!("\ninstall: installation complete but ready.sh exited {ready_rc} — installed but NOT ready");
        eprintln!(
            "install: see the output above for what is preventing the loop from receiving work"
        );
        ExitCode::from(3)
    }
}

fn whoami() -> String {
    spira_config::bounded::bounded("id")
        .arg("-un")
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

fn which_prog(p: &str) -> Option<String> {
    bootstrap::which(p)
}

fn is_root() -> bool {
    spira_config::bounded::bounded("id")
        .arg("-u")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim() == "0")
        .unwrap_or(false)
}

fn is_git_checkout(mut path: &str) -> bool {
    if path.is_empty() {
        return false;
    }
    loop {
        if Path::new(path).join(".git").exists() {
            return true;
        }
        let Some(parent) = Path::new(path).parent() else {
            return false;
        };
        if parent.as_os_str().is_empty() || parent == Path::new("/") {
            return false;
        }
        path = parent.to_str().unwrap_or("");
        if path.is_empty() {
            return false;
        }
    }
}

fn git_remotes(db: &str) -> Vec<String> {
    if !Path::new(db).join(".git").exists() {
        return Vec::new();
    }
    // batch-job: git history or network operation, as long as the repository is large
    Command::new("git")
        .args(["-C", db, "remote"])
        .output()
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn ancestor_git_dir(mut dir: Option<&Path>) -> Option<String> {
    while let Some(d) = dir {
        if d.join(".git").exists() {
            return Some(d.to_string_lossy().to_string());
        }
        dir = d.parent();
    }
    None
}

/// Renders a Dolt config template to `dest` unless `dest` exists (the operator tunes it).
/// Returns 1 when a file was written, else 0.
fn place_dolt_yaml(tpl_path: &str, dest: &str, subs: &[(&str, &str)], dry: bool) -> u32 {
    if Path::new(dest).is_file() || !Path::new(tpl_path).is_file() {
        skip(&format!("dolt-server.yaml already at {dest}"));
        return 0;
    }
    if dry {
        would(&format!("write dolt-server.yaml to {dest}"));
        return 0;
    }
    let Ok(mut text) = std::fs::read_to_string(tpl_path) else {
        return 0;
    };
    for (k, v) in subs {
        text = text.replace(k, v);
    }
    if std::fs::write(dest, text).is_err() {
        return 0;
    }
    info(&format!("wrote dolt-server.yaml to {dest}"));
    1
}

fn read_yaml_port(path: &str) -> Option<u16> {
    let text = std::fs::read_to_string(path).ok()?;
    for line in text.lines() {
        let t = line.trim_start();
        if let Some(rest) = t.strip_prefix("port:") {
            return rest.trim().parse().ok();
        }
    }
    None
}

fn tcp_up(port: u16) -> bool {
    std::net::TcpStream::connect_timeout(
        &std::net::SocketAddr::from(([127, 0, 0, 1], port)),
        std::time::Duration::from_secs(1),
    )
    .is_ok()
}

fn clean_partial_init(db: &str, dbname: &str, port: u16) {
    let _ = std::fs::remove_dir_all(Path::new(db).join(".beads"));
    let _ = std::fs::remove_dir_all(Path::new(db).join(".dolt"));
    if dbname
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        && !dbname.is_empty()
    {
        // batch-job: dropping the partial database; bounded at 30 s.
        match Command::new("timeout")
            .args([
                "30",
                "dolt",
                "--host",
                "127.0.0.1",
                "--port",
                &port.to_string(),
                "--no-tls",
                "--user",
                "root",
                "--password",
                "",
                "sql",
                "-q",
                &format!("DROP DATABASE IF EXISTS `{dbname}`"),
            ])
            .stdin(Stdio::null())
            .output()
        {
            Ok(o) if !o.status.success() => eprintln!(
                "install: could not drop the partial database {dbname}: {}",
                String::from_utf8_lossy(&o.stderr).trim()
            ),
            Err(e) => eprintln!("install: could not drop the partial database {dbname}: {e}"),
            _ => {}
        }
    }
}

struct HostDeps;

impl install::orchestrate::Deps for HostDeps {
    fn tool(&self, name: &str, args: &[&str], env: &[(&str, &str)]) -> Result<String, String> {
        let o = spira_config::bounded::bounded(name)
            .args(args)
            .envs(env.iter().copied())
            .stdin(Stdio::null())
            .output()
            .map_err(|e| e.to_string())?;
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        );
        if o.status.success() {
            Ok(text)
        } else {
            Err(text)
        }
    }
    fn tcp_up(&self, port: u16) -> bool {
        tcp_up(port)
    }
    fn now_secs(&self) -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    }
    fn sleep_secs(&self, n: u64) {
        std::thread::sleep(std::time::Duration::from_secs(n));
    }
}

fn wait_tcp(port: u16, max_secs: u64) -> bool {
    install::orchestrate::wait_for_tcp(&HostDeps, port, max_secs)
}

fn wait_tcp_down(port: u16, max_secs: u64) {
    install::orchestrate::wait_for_tcp_closed(&HostDeps, port, max_secs);
}

fn wait_dolt_query(port: u16, max_secs: u64) -> bool {
    let start = std::time::Instant::now();
    loop {
        let ok = spira_config::bounded::bounded("dolt")
            .args([
                "--host",
                "127.0.0.1",
                "--port",
                &port.to_string(),
                "--no-tls",
                "--user",
                "root",
                "--password",
                "",
                "sql",
                "-q",
                "select 1",
            ])
            .stdin(Stdio::null())
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        if ok {
            return true;
        }
        if start.elapsed().as_secs() >= max_secs {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
}

/// The existing store's bead count for the skip line, `?` when the store cannot be asked.
fn store_bead_count() -> String {
    let ask = || -> Option<String> {
        let lc = spira_store::lifecycle_row::lc_bin().ok()?;
        let mut child = spira_config::bounded::bounded(&lc)
            .args(["admin-store", "sql", "--json"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        child
            .stdin
            .take()?
            .write_all(b"SELECT COUNT(*) AS n FROM issues")
            .ok()?;
        let o = child.wait_with_output().ok()?;
        o.status
            .success()
            .then(|| String::from_utf8_lossy(&o.stdout).into_owned())
    };
    install::orchestrate::bead_count(&ask().unwrap_or_default())
}

/// Creating a store's schema takes far longer than a call that must merely answer.
const CREATE_BEADS_SECS: &str = "300";

fn create_beads_store(lc: &str, prefix: &str, port: u16, dbname: &str) -> (i32, String) {
    let o = spira_config::bounded::bounded_for(lc, CREATE_BEADS_SECS)
        .args([
            "admin-create-beads",
            "--prefix",
            prefix,
            "--host",
            "127.0.0.1",
            "--port",
            &port.to_string(),
            "--database",
            dbname,
        ])
        .output();
    match o {
        Ok(o) => (
            o.status.code().unwrap_or(1),
            format!(
                "{}{}",
                String::from_utf8_lossy(&o.stdout),
                String::from_utf8_lossy(&o.stderr)
            ),
        ),
        Err(e) => (127, format!("cannot run {lc}: {e}\n")),
    }
}

/// Conflict checks 1–5 (root `install.sh` phase 0.5), resolved with real `/proc`, `flock` and
/// a TCP probe, decided by [`install::guards`].
fn conflicts(instance: &str) -> Result<(), install::guards::Conflict> {
    use install::guards::*;
    let home = nonempty_env("SPIRA_HOME").unwrap_or_default();
    let unit_dir = bootstrap::unit_dir();
    let our_dir = Path::new(&home)
        .canonicalize()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or(home.clone());

    // Conflict 1: a foreign harness copy, read from the installed scheduler unit (the loop's one
    // process since the scheduler consolidation; the sentinel timer it replaced is retired).
    // Tried against SPIRA_HOME first, then against dirname(SPIRA_PROD or SPIRA_HOME)/bin — the
    // unit ExecStarts the release's bin/spira-runtime, and comparing only SPIRA_HOME refused
    // every reinstall of a cutover install as foreign: either match clears it.
    let runtime_file = unit_dir.join(format!("spira-runtime-{instance}.service"));
    let installed_exec_dir = std::fs::read_to_string(&runtime_file).ok().and_then(|t| {
        t.lines()
            .find_map(|l| l.strip_prefix("ExecStart="))
            .map(|v| v.split_whitespace().next().unwrap_or("").to_string())
            .and_then(|exe| {
                Path::new(&exe)
                    .parent()
                    .map(|p| p.to_string_lossy().to_string())
            })
            .and_then(|d| Path::new(&d).canonicalize().ok())
            .map(|p| p.to_string_lossy().to_string())
    });
    let prod = nonempty_env("SPIRA_PROD").unwrap_or_else(|| home.clone());
    let bin_dir = Path::new(&prod)
        .parent()
        .map(|p| p.join("bin"))
        .map(|p| p.to_string_lossy().to_string())
        .map(|p| {
            Path::new(&p)
                .canonicalize()
                .map(|c| c.to_string_lossy().to_string())
                .unwrap_or(p)
        })
        .unwrap_or_default();
    if conflict_foreign(instance, installed_exec_dir.as_deref(), &our_dir).is_err() {
        conflict_foreign(instance, installed_exec_dir.as_deref(), &bin_dir)?;
    }

    // Conflict 2: a live dwarf under this installation.
    live_dwarf_conflict(&home, &prod, &proc_cmdlines())?;

    // Conflict 3: the landing gate's tree lock.
    let repo_base = nonempty_env("SPIRA_REPO")
        .map(|r| {
            Path::new(&r)
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default()
        })
        .unwrap_or_default();
    let run = nonempty_env("SPIRA_RUN").unwrap_or_default();
    let lock = format!("{run}/worktree/.gate.{repo_base}.lock");
    let held = Path::new(&lock).is_file() && !flock_free(&lock);
    conflict_lock(&lock, held)?;

    // Conflict 4: instance argument / run-dir collision.
    let conf_file = nonempty_env("SPIRA_CONF_FILE").unwrap_or_default();
    let conf_instance = std::fs::read_to_string(&conf_file)
        .ok()
        .and_then(|t| {
            t.lines().find_map(|l| {
                l.trim_start()
                    .strip_prefix("SPIRA_INSTANCE")
                    .map(str::to_string)
            })
        })
        .and_then(|l| {
            l.split('=')
                .nth(1)
                .map(|v| v.trim().trim_matches('"').trim_matches('\'').to_string())
        });
    conflict_instance_arg(instance, conf_instance.as_deref(), &conf_file)?;
    let our_unit = format!("spira-runtime-{instance}.service");
    let mut others = Vec::new();
    if let Ok(rd) = std::fs::read_dir(&unit_dir) {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().to_string();
            if n.starts_with("spira-runtime-") && n.ends_with(".service") && n != our_unit {
                if let Ok(t) = std::fs::read_to_string(e.path()) {
                    if let Some(rd_line) = t.lines().find_map(|l| {
                        l.strip_prefix("StandardOutput=append:")
                            .or_else(|| l.strip_prefix("StandardError=append:"))
                    }) {
                        if let Some(dir) = Path::new(rd_line).parent() {
                            let real = dir
                                .canonicalize()
                                .map(|p| p.to_string_lossy().to_string())
                                .unwrap_or_else(|_| dir.to_string_lossy().to_string());
                            others.push((n.clone(), real));
                        }
                    }
                }
            }
        }
    }
    let run_real = Path::new(&run)
        .canonicalize()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or(run.clone());
    conflict_instance_run(
        &run_real,
        &our_unit,
        others.iter().map(|(a, b)| (a.as_str(), b.as_str())),
    )?;

    // Conflict 5: a Dolt port collision.
    let dolt_data = nonempty_env("SPIRA_DOLT_DATA").unwrap_or_default();
    let port = read_yaml_port(&format!("{dolt_data}/dolt-server.yaml")).unwrap_or(3307);
    let listening = !dolt_data.is_empty() && tcp_up(port);
    let servers = dolt_servers();
    conflict_dolt(
        &dolt_data,
        port,
        listening,
        servers.iter().map(|(a, b)| (a.as_str(), b.as_str())),
    )?;

    Ok(())
}

/// Conflict 2 over resolved names: `<releases>/current/spira` and the tag directory it names
/// are one installation, whichever of the two either side was launched with.
fn live_dwarf_conflict(
    home: &str,
    prod: &str,
    cmdlines: &[(String, String)],
) -> Result<(), install::guards::Conflict> {
    let canonical = |p: &str| {
        Path::new(p)
            .canonicalize()
            .ok()
            .map(|c| c.to_string_lossy().to_string())
    };
    let mut homes: Vec<String> = [home, prod]
        .iter()
        .flat_map(|p| [Some(p.to_string()), canonical(p)])
        .flatten()
        .collect();
    homes.sort();
    homes.dedup();
    let homes: Vec<&str> = homes.iter().map(String::as_str).collect();
    let resolved: Vec<(&str, String)> = cmdlines
        .iter()
        .map(|(pid, cmd)| {
            let mut argv: Vec<String> = cmd.split('\0').map(str::to_string).collect();
            if let Some(real) = install::guards::dwarf_home(cmd).and_then(canonical) {
                argv[2] = real;
            }
            (pid.as_str(), argv.join("\0"))
        })
        .collect();
    install::guards::conflict_dwarf(&homes, resolved.iter().map(|(p, c)| (*p, c.as_str())))
}

fn proc_cmdlines() -> Vec<(String, String)> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(system_paths::PROC) else {
        return out;
    };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if !name.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        if let Ok(cmd) = std::fs::read(e.path().join("cmdline")) {
            out.push((name, String::from_utf8_lossy(&cmd).to_string()));
        }
    }
    out
}

fn flock_free(path: &str) -> bool {
    spira_config::bounded::bounded("flock")
        .arg("-n")
        .arg(path)
        .arg("true")
        .status()
        .map(|s| s.success())
        .unwrap_or(true)
}

fn dolt_servers() -> Vec<(String, String)> {
    let mut out = Vec::new();
    for (_, cmd) in proc_cmdlines() {
        let args: Vec<&str> = cmd.split('\0').filter(|s| !s.is_empty()).collect();
        if !args.iter().any(|a| a.contains("sql-server")) {
            continue;
        }
        let mut data_dir = None;
        if let Some(i) = args.iter().position(|a| *a == "--data-dir") {
            data_dir = args.get(i + 1).map(|s| s.to_string());
        } else if let Some(i) = args.iter().position(|a| *a == "--config") {
            if let Some(cfg) = args.get(i + 1) {
                if let Ok(text) = std::fs::read_to_string(cfg) {
                    for l in text.lines() {
                        if let Some(v) = l.trim_start().strip_prefix("data_dir:") {
                            data_dir = Some(v.trim().trim_matches('"').to_string());
                        }
                    }
                }
            }
        }
        if let Some(d) = data_dir {
            let real = Path::new(&d)
                .canonicalize()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or(d);
            out.push((cmd.clone(), real));
        }
    }
    out
}

/// Phase 6.5 (design §3.6.4): the one root-requiring step — a Unix user of its own for the
/// spira-lc credential. Refuses rather than half-installing.
fn system_user_phase(host: &install::values::HostValues) -> Result<(), String> {
    let user = nonempty_env("SPIRA_LC_UNIX_USER").unwrap_or_else(|| "spira-lc".into());
    let group = nonempty_env("SPIRA_LC_UNIX_GROUP").unwrap_or_else(|| "spira".into());
    let home = host.home.as_str();

    let bin = format!("{}/bin/spira-lc", host.to_map()["SPIRA_PROD_ROOT"]);
    let group_gid = group_gid(&group);
    if let Some(dir) = install::guards::untraversable_ancestor(Path::new(&bin), group_gid) {
        return Err(format!(
            "{bin} sits under {}, which the service user {user} cannot traverse — install a release outside any home directory (or grant group {group} execute on it) before --system-user",
            dir.display()
        ));
    }

    if spira_config::bounded::bounded("getent")
        .arg("group")
        .arg(&group)
        .status()
        .map(|s| !s.success())
        .unwrap_or(true)
    {
        info(&format!("create group {group}"));
        run_ok("groupadd", &["--system", &group])?;
    }
    if spira_config::bounded::bounded("id")
        .arg("-u")
        .arg(&user)
        .status()
        .map(|s| !s.success())
        .unwrap_or(true)
    {
        info(&format!("create user {user} (system, no login, no home)"));
        run_ok(
            "useradd",
            &[
                "--system",
                "--no-create-home",
                "--shell",
                system_paths::USR_SBIN_NOLOGIN,
                "--gid",
                &group,
                &user,
            ],
        )?;
    }

    let cred_dir = format!("{}/spira-lc", system_paths::ETC);
    let cred_file = format!("{cred_dir}/credential");
    if !Path::new(&cred_file).is_file() {
        info(&format!("create {cred_dir}"));
        run_ok(
            "install",
            &["-d", "-m", "0750", "-o", &user, "-g", &group, &cred_dir],
        )?;
        write_random_credential(&cred_file, 0o600, Some((&user, &group)))?;
    } else {
        skip(&format!("{cred_file} already exists"));
    }
    let ro_file = format!("{cred_dir}/credential-ro");
    if !Path::new(&ro_file).is_file() {
        write_random_credential(&ro_file, 0o644, Some((&user, &group)))?;
    } else {
        skip(&format!("{ro_file} already exists"));
    }

    let unit = "spira-lc.service";
    let text =
        install::values::render_file(&Path::new(home).join("systemd").join(unit), host, None)?;
    let dest = format!("{}/{unit}", system_paths::ETC_SYSTEMD_SYSTEM);
    std::fs::write(format!("{dest}.tmp"), text).map_err(|e| e.to_string())?;
    run_ok("install", &["-m", "0644", &format!("{dest}.tmp"), &dest])?;
    let _ = std::fs::remove_file(format!("{dest}.tmp"));
    info(&format!("install {dest}"));
    install_dovecot_dropin(
        Path::new(home),
        Path::new(system_paths::ETC_SYSTEMD_SYSTEM),
        &[
            system_paths::LIB_SYSTEMD_SYSTEM,
            system_paths::USR_LIB_SYSTEMD_SYSTEM,
            system_paths::ETC_SYSTEMD_SYSTEM,
        ],
    )?;
    run_ok("systemctl", &["daemon-reload"])?;
    info("reload systemd");
    run_ok("systemctl", &["enable", "--now", "spira-lc.service"])?;
    info("enable spira-lc.service");
    Ok(())
}

/// Binding a tailnet address fails until tailscaled has assigned it, so a mail server that
/// listens on one needs ordering after it and a retry. Written only where dovecot is installed.
fn install_dovecot_dropin(
    home: &Path,
    unit_dir: &Path,
    unit_search: &[&str],
) -> Result<bool, String> {
    if !unit_search
        .iter()
        .any(|d| Path::new(d).join("dovecot.service").is_file())
    {
        return Ok(false);
    }
    let text = std::fs::read_to_string(home.join("systemd/dovecot-tailnet.conf"))
        .map_err(|e| e.to_string())?;
    let dir = unit_dir.join("dovecot.service.d");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let dest = dir.join("spira-tailnet.conf");
    if std::fs::read_to_string(&dest).ok().as_deref() == Some(text.as_str()) {
        return Ok(false);
    }
    std::fs::write(&dest, text).map_err(|e| e.to_string())?;
    info(&format!("install {}", dest.display()));
    Ok(true)
}

fn run_ok(prog: &str, args: &[&str]) -> Result<(), String> {
    // batch-job: this runs whatever its caller names, as long as that takes
    Command::new(prog)
        .args(args)
        .status()
        .map_err(|e| format!("cannot run {prog}: {e}"))
        .and_then(|s| {
            if s.success() {
                Ok(())
            } else {
                Err(format!("{prog} {} failed ({s})", args.join(" ")))
            }
        })
}

fn standalone_system_user(instance: &str, dry: bool) -> ExitCode {
    phase("phase 6.5: spira-lc system user");
    let host = match bootstrap::host_from_env(instance) {
        Ok(h) => h,
        Err(e) => {
            eprintln!("install: {e}");
            return ExitCode::from(1);
        }
    };
    if dry {
        would("would create the spira-lc system user, group and install spira-lc.service");
        return ExitCode::SUCCESS;
    }
    if !is_root() {
        eprintln!("install: --system-user requires root and runs only the system-user phase");
        return ExitCode::from(1);
    }
    match system_user_phase(&host) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("install: phase spira-lc failed — {e}");
            ExitCode::from(2)
        }
    }
}

/// The one root step proc-starts needs: its system unit, run as the owner of the harness home,
/// holding CAP_BPF and CAP_PERFMON and nothing else. Creates no user.
fn proc_starts_phase(
    host: &install::values::HostValues,
    user: &str,
    owner: bootstrap::Owner,
    dest_dir: &Path,
    run: RunCmd,
) -> Result<(), String> {
    let uid = owner(Path::new(&host.home))?;
    refuse_root_owner(uid, &host.home)?;
    let host = install::values::HostValues {
        unit_user: user.to_string(),
        ..host.clone()
    };
    let unit = "spira-proc-starts.service";
    let templates = bootstrap::templates_dir_from(Some(host.home.clone()), None, None);
    let text = install::values::render_file(&templates.join(unit), &host, None)?;
    let dest = dest_dir.join(unit).display().to_string();
    std::fs::write(format!("{dest}.tmp"), text).map_err(|e| e.to_string())?;
    run("install", &["-m", "0644", &format!("{dest}.tmp"), &dest])?;
    let _ = std::fs::remove_file(format!("{dest}.tmp"));
    info(&format!("install {dest}"));
    run("systemctl", &["daemon-reload"])?;
    info("reload systemd");
    run("systemctl", &["enable", "--now", unit])?;
    info(&format!("enable {unit}"));
    Ok(())
}

/// True for the standalone proc-starts mode, which never meets the declared-environment
/// check: under plain sudo it derives its own. Every other mode must pass it.
fn proc_starts_or_declared(
    proc_starts: bool,
    system_user: bool,
    declared: impl FnOnce() -> Result<(), String>,
) -> Result<bool, String> {
    if proc_starts && !system_user {
        return Ok(true);
    }
    declared().map(|()| false)
}

type RunCmd<'a> = &'a dyn Fn(&str, &[&str]) -> Result<(), String>;

const PROC_STARTS_PHASE_FAILED: &str = "phase proc-starts failed — ";

fn standalone_proc_starts(instance: Option<&str>, dry: bool) -> (ExitCode, Endpoint) {
    phase("proc-starts: system unit");
    let argv0 = bootstrap::argv0_path().unwrap_or_default();
    let env: std::collections::BTreeMap<String, String> = std::env::vars().collect();
    let pin = |home: &Path| spira_config::registry::pin_for_process(home).map(|_| ());
    let dest = Path::new(system_paths::ETC_SYSTEMD_SYSTEM);
    proc_starts_report(standalone_proc_starts_with(
        instance,
        &argv0,
        &env,
        &bootstrap::stat_owner,
        &bootstrap::getent_passwd,
        &pin,
        is_root(),
        dest,
        &run_ok,
        dry,
    ))
}

fn proc_starts_report(
    (got, endpoint): (Result<(), String>, Option<String>),
) -> (ExitCode, Endpoint) {
    let code = match got {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("install: {e}");
            ExitCode::from(proc_starts_exit(&e))
        }
    };
    (code, Endpoint::Derived(endpoint))
}

/// 2 for a phase that failed, 1 for a refusal before it.
fn proc_starts_exit(error: &str) -> u8 {
    if error.starts_with(PROC_STARTS_PHASE_FAILED) {
        2
    } else {
        1
    }
}

/// The second value is the run's metrics endpoint: `None` only when the run refused before
/// its config resolved.
#[allow(clippy::too_many_arguments)]
fn standalone_proc_starts_with(
    instance: Option<&str>,
    argv0: &Path,
    env: &std::collections::BTreeMap<String, String>,
    owner: bootstrap::Owner,
    passwd: bootstrap::Passwd,
    pin: &dyn Fn(&Path) -> Result<(), String>,
    is_root: bool,
    dest_dir: &Path,
    run: RunCmd,
    dry: bool,
) -> (Result<(), String>, Option<String>) {
    let resolve = || {
        let (env, user) = bootstrap::proc_starts_env(argv0, env, owner, passwd)?;
        pin(Path::new(&env["SPIRA_HOME"]))?;
        let (host, endpoint) = proc_starts_host(instance, &env).map_err(|e| {
            let release = &env[spira_config::RELEASE_ENV];
            let toml = &env[spira_config::process::TOML_ENV];
            format!(
                "{e}; the config is {toml}, named by the installed spira-runtime unit: as the operator fix it or re-render the units (SPIRA_TOML={toml} SPIRA_RELEASE={release} {release}/bin/units-install), then run: sudo {release}/bin/spira-install --proc-starts"
            )
        })?;
        Ok::<_, String>((host, user, endpoint))
    };
    let (host, user, endpoint) = match resolve() {
        Ok(resolved) => resolved,
        Err(e) => return (Err(e), None),
    };
    let apply = || {
        if dry {
            would("would install and start spira-proc-starts.service");
            return Ok(());
        }
        if !is_root {
            return Err(format!("--proc-starts requires root and runs only the proc-starts phase: sudo {} --proc-starts", argv0.display()));
        }
        proc_starts_phase(&host, &user, owner, dest_dir, run)
            .map_err(|e| format!("{PROC_STARTS_PHASE_FAILED}{e}"))
    };
    (apply(), Some(endpoint))
}

/// The host values and the metrics endpoint, both from the config `env` names.
fn proc_starts_host(
    instance: Option<&str>,
    env: &std::collections::BTreeMap<String, String>,
) -> Result<(install::values::HostValues, String), String> {
    let home = PathBuf::from(&env["SPIRA_HOME"]);
    let instance = match instance {
        Some(i) => i.to_string(),
        None => spira_config::resolve::resolve_instance(env, &home)?,
    };
    let resolved = spira_config::resolve::resolve_for_process(
        &home,
        &spira_config::resolve::derive_home_repo(&home, env),
        env,
    )?;
    // Not `resolve_key`: it refuses a declared-empty value, which several host keys may hold.
    let cfg = |k: &str| {
        resolved
            .values
            .get(k)
            .cloned()
            .ok_or_else(|| format!("{k} is not a registered config key — refusing"))
    };
    let path_tail = install::orchestrate::checked_tail(cfg("SPIRA_PATH")?)?;
    let host = bootstrap::host_from(
        &instance,
        env,
        &cfg,
        env[spira_config::process::TOML_ENV].clone(),
        path_tail,
    )?;
    Ok((host, cfg("SPIRA_METRICS_ENDPOINT")?))
}

fn group_gid(group: &str) -> Option<u32> {
    let out = spira_config::bounded::bounded("getent")
        .args(["group", group])
        .output()
        .ok()?;
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .split(':')
        .nth(2)?
        .parse()
        .ok()
}

/// The same-user spira_lc credential: `SPIRA_LC_PASSWORD_FILE`, else the default path under
/// the operator's config dir. Its read-only sibling is this path with `-ro` appended. Phase
/// 1.5 creates both; phase 4.5 spends them.
fn same_user_credential_path() -> String {
    nonempty_env("SPIRA_LC_PASSWORD_FILE").unwrap_or_else(|| {
        let env_map: std::collections::BTreeMap<String, String> = std::env::vars().collect();
        spira_config::resolve::lc_credential_default(&env_map)
    })
}

/// What sets the Funnel mapping, or why it cannot: the `tailscale funnel` arguments when `/github` on `funnel_port` is
/// not yet forwarded to the listener on `hook_port`, `None` when it is. Funnel is enabled per port, so a port that
/// already serves another handler is refused rather than published.
fn funnel_command(
    status: &str,
    serve: &str,
    funnel_port: u16,
    hook_port: u16,
) -> Result<FunnelPlan, String> {
    use spira_config::funnel::{judge_text, Gap, PATH};
    match judge_text(status, serve, funnel_port, hook_port) {
        Ok(()) => return Ok(FunnelPlan::Right),
        Err(Gap::Down(why)) => return Ok(FunnelPlan::Down(why)),
        Err(_) => {}
    }
    let (status, serve) = (
        serde_json::from_str::<serde_json::Value>(status).map_err(|e| e.to_string())?,
        serde_json::from_str::<serde_json::Value>(serve).map_err(|e| e.to_string())?,
    );
    let host =
        spira_config::funnel::dns_name(&status).ok_or("tailscale reports no name for this host")?;
    if let Some(others) = serve["Web"][format!("{host}:{funnel_port}")]["Handlers"].as_object() {
        let foreign: Vec<&str> = others
            .keys()
            .map(String::as_str)
            .filter(|k| *k != PATH)
            .collect();
        if !foreign.is_empty() {
            return Err(format!("port {funnel_port} already serves {}; Funnel is per port and would publish it: set spira.forge_hook_funnel_port to a port that serves only {PATH}", foreign.join(", ")));
        }
    }
    Ok(FunnelPlan::Set(
        ["funnel", "--bg", "--yes"]
            .iter()
            .map(|a| a.to_string())
            .chain([
                format!("--https={funnel_port}"),
                format!("--set-path={PATH}"),
                spira_config::funnel::proxy_target(hook_port),
            ])
            .collect(),
    ))
}

#[derive(Debug, PartialEq, Eq)]
enum FunnelPlan {
    Right,
    /// `tailscaled` is not up, so nothing can be set now.
    Down(String),
    Set(Vec<String>),
}

fn funnel_skipped_off(tailscale: bool) -> Option<&'static str> {
    (!tailscale).then_some("the Funnel phase is skipped: spira.tailscale is false")
}

fn tailscale_opted_in() -> Result<bool, String> {
    spira_config::process::cfg("SPIRA_TAILSCALE")
        .and_then(|v| spira_config::funnel::tailscale_on(&v))
}

/// Phase 4.9: the Funnel mapping from `/github` to the `forge.changed` listener's loopback port, when the listener is configured.
fn funnel_phase(dry: bool) -> Result<(), String> {
    let tailscale = tailscale_opted_in()?;
    if let Some(why) = funnel_skipped_off(tailscale) {
        skip(why);
        return Ok(());
    }
    let port = |k: &str| spira_config::process::cfg(k).map(|v| v.trim().parse::<u16>().ok());
    let (Some(hook), Some(funnel)) = (
        port("SPIRA_FORGE_HOOK_PORT")?,
        port("SPIRA_FORGE_HOOK_FUNNEL_PORT")?,
    ) else {
        skip("the forge.changed listener is not configured (spira.forge_hook_port is empty)");
        return Ok(());
    };
    let read = |args: &[&str]| match tool_output("tailscale", args, &[]) {
        (0, out) => Ok(out),
        (rc, out) => Err(format!(
            "tailscale {} exited {rc}: {}",
            args.join(" "),
            out.trim()
        )),
    };
    let documents = read(&["status", "--json"])
        .and_then(|status| Ok((status, read(&["serve", "status", "--json"])?)));
    let args = match documents
        .and_then(|(status, serve)| funnel_command(&status, &serve, funnel, hook))
    {
        Ok(FunnelPlan::Right) => {
            skip(&format!(
                "Funnel forwards /github on port {funnel} to 127.0.0.1:{hook}"
            ));
            return Ok(());
        }
        Ok(FunnelPlan::Down(why)) => {
            warn(&format!("the Funnel mapping was not set: {why}; run spira-install again once tailscale is up"));
            return Ok(());
        }
        Ok(FunnelPlan::Set(args)) => args,
        Err(e) => return Err(e),
    };
    if dry {
        would(&format!("run: tailscale {}", args.join(" ")));
        return Ok(());
    }
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    match tool_output("tailscale", &refs, &[]) {
        (0, _) => {
            info(&format!("tailscale {}", args.join(" ")));
            Ok(())
        }
        (rc, out) => Err(format!("tailscale funnel exited {rc}: {}", out.trim())),
    }
}

/// Phase 4.8: once spira-lc serves the batch machine from the control store, the queue reads
/// rounds from there and its round files are removed; refused while one names an open round.
fn round_records_phase(dry: bool) -> Result<(), String> {
    let on_store = bootstrap::declared("SPIRA_LC_STORE_PATH").is_some()
        && bootstrap::declared("SPIRA_LC_LIFECYCLE_ON_STORE")
            .is_some_and(|v| v.trim().parse::<u8>().is_ok_and(|n| n != 0));
    if !on_store {
        skip("the batch machine is not on the control store — the queue's round files are still the record of the open rounds");
        return Ok(());
    }
    let queue_dir = bootstrap::declared("SPIRA_QUEUE_DIR")
        .ok_or("SPIRA_QUEUE_DIR is declared empty — cannot find the round files")?;
    let files = install::round_records::round_files(Path::new(&queue_dir));
    if files.is_empty() {
        skip("no round files to remove");
        return Ok(());
    }
    let lc = spira_store::lifecycle_row::lc_bin()?;
    let gone = install::round_records::plan(&files, |batch| {
        // batch-job: one store read per round file; bounded at 30 s by timeout(1).
        let o = Command::new("timeout")
            .arg("30")
            .arg(&lc)
            .args(["show-batch", batch])
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("cannot run spira-lc: {e}"))?;
        let v: serde_json::Value = serde_json::from_slice(&o.stdout).map_err(|_| {
            format!(
                "spira-lc show-batch {batch} exited {:?}: {}",
                o.status.code(),
                String::from_utf8_lossy(&o.stderr).trim()
            )
        })?;
        match (o.status.code(), v.get("state").and_then(|s| s.as_str())) {
            (Some(0), Some(state)) => Ok(Some(state.to_string())),
            (Some(1), None) => Ok(None),
            (code, _) => Err(format!("spira-lc show-batch {batch} exited {code:?}: {v}")),
        }
    })?;
    for p in &gone {
        if dry {
            would(&format!("remove {}", p.display()));
        } else {
            std::fs::remove_file(p).map_err(|e| format!("{}: {e}", p.display()))?;
            info(&format!("removed {}", p.display()));
        }
    }
    Ok(())
}

/// The control store at `SPIRA_LC_STORE_PATH`, made once: no verb creates it on open.
/// Phase 4.4. Whether anything changed.
fn content_reader_step(dry: bool) -> Result<bool, String> {
    phase("phase 4.4: content reader");
    if spira_config::resolve::lc_system_mode() {
        skip("spira-lc runs as a system service (--system-user) — its credentials are under /etc/spira-lc");
    } else if nonempty_env("SPIRA_INSTALL_LC_STORE_CONSIDERED").is_some() {
        info("content reader NOT provisioned — SPIRA_INSTALL_LC_STORE_CONSIDERED is set; `spira-lc content` will not read until install runs without it");
    } else if dry {
        would("close the dolt root account onto the admin credential, create the content reader and writer users, their credential files and grants, and the window indexes (spira-lc admin-close-root, admin-provision-reader, admin-provision-writer, admin-ensure-indexes)");
    } else {
        let line = content_reader_phase()?;
        info(&line);
        return Ok(!line.contains("nothing changed"));
    }
    Ok(false)
}

/// Phase 4.5. Whether anything changed.
fn control_store_step(dry: bool, systemctl: &RealSystemctl, run: &Path) -> Result<bool, String> {
    phase("phase 4.5: control store");
    if spira_config::resolve::lc_system_mode() {
        skip("spira-lc runs as a system service (--system-user) — its credentials are under /etc/spira-lc");
    } else if nonempty_env("SPIRA_INSTALL_LC_STORE_CONSIDERED").is_some() {
        info("control store NOT built — SPIRA_INSTALL_LC_STORE_CONSIDERED is set; spira-lc will not answer until install runs without it");
    } else if dry {
        would("create the control store at SPIRA_LC_STORE_PATH if absent (spira-lc admin-create-store)");
    } else {
        control_store_phase()?;
        install::orchestrate::start_store_service(
            systemctl,
            &HostDeps,
            "lc-serve.service",
            &run.join("spira-lc.log"),
            20,
        )?;
        info("lc-serve.service active on the control store");
        return Ok(true);
    }
    Ok(false)
}

fn control_store_phase() -> Result<(), String> {
    let Some(path) = bootstrap::declared("SPIRA_LC_STORE_PATH") else {
        skip("SPIRA_LC_STORE_PATH is empty — no control store to create");
        return Ok(());
    };
    if Path::new(&path).exists() {
        skip(&format!("control store exists at {path}"));
        return Ok(());
    }
    if let Some(dir) = Path::new(&path).parent() {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    }
    let lc = spira_store::lifecycle_row::lc_bin()?;
    // batch-job: one-time creation of the control store; bounded at 60 s by timeout(1).
    let o = Command::new("timeout")
        .arg("60")
        .arg(&lc)
        .arg("admin-create-store")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("cannot run spira-lc: {e}"))?;
    if !o.status.success() {
        return Err(format!(
            "spira-lc admin-create-store exited {:?}: {}{}",
            o.status.code(),
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        ));
    }
    info(&format!("created the control store at {path}"));
    Ok(())
}

fn db_wait_secs() -> u64 {
    nonempty_env("SPIRA_INSTALL_DB_WAIT")
        .and_then(|v| v.parse().ok())
        .unwrap_or(30)
}

fn seed_phase() -> Result<(), String> {
    let lc = spira_store::lifecycle_row::lc_bin()?;
    let unit = if spira_config::resolve::lc_system_mode() {
        "spira-lc.service"
    } else {
        "lc-serve.service"
    };
    let socket = spira_config::process::cfg("SPIRA_LC_SOCKET")?;
    let service = install::orchestrate::StoreService {
        unit,
        socket: &socket,
    };
    install::orchestrate::seed_statutes(&HostDeps, &lc, &service, db_wait_secs(), &mut || {
        info("seeding statutes");
        let (rc, out) = tool_output("seed.sh", &[], &[]);
        print!("{out}");
        rc
    })
}

/// The reader `spira-lc content` logs in as, provisioned through the one door onto the store.
fn content_reader_phase() -> Result<String, String> {
    let lc = spira_store::lifecycle_row::lc_bin()?;
    let mut lines = Vec::new();
    for verb in [
        "admin-close-root",
        "admin-provision-reader",
        "admin-provision-writer",
        "admin-ensure-indexes",
    ] {
        // batch-job: one-time user and grants on the local Dolt server; bounded at 120 s by timeout(1).
        let o = Command::new("timeout")
            .arg("120")
            .arg(&lc)
            .arg(verb)
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("cannot run spira-lc: {e}"))?;
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        );
        if !o.status.success() {
            return Err(format!(
                "spira-lc {verb} exited {:?}: {}",
                o.status.code(),
                text.trim()
            ));
        }
        lines.push(text.trim().to_string());
    }
    Ok(lines.join("; "))
}

fn create_same_user_credential(path: &str) -> Result<(), String> {
    if let Some(dir) = Path::new(path).parent() {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    }
    write_random_credential(path, 0o600, None)
}

fn write_random_credential(
    path: &str,
    mode: u32,
    owner: Option<(&str, &str)>,
) -> Result<(), String> {
    let mut buf = [0u8; 32];
    std::fs::File::open(system_paths::DEV_URANDOM)
        .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut buf))
        .map_err(|e| e.to_string())?;
    let encoded = base64_no_pad(&buf);
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(mode)
        .open(path)
        .map_err(|e| e.to_string())?;
    f.write_all(encoded.as_bytes()).map_err(|e| e.to_string())?;
    if let Some((user, group)) = owner {
        run_ok("chown", &[&format!("{user}:{group}"), path])?;
    }
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode));
    Ok(())
}

fn base64_no_pad(bytes: &[u8]) -> String {
    const CHARS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(CHARS[(n >> 18 & 63) as usize] as char);
        out.push(CHARS[(n >> 12 & 63) as usize] as char);
        if chunk.len() > 1 {
            out.push(CHARS[(n >> 6 & 63) as usize] as char);
        }
        if chunk.len() > 2 {
            out.push(CHARS[(n & 63) as usize] as char);
        }
    }
    out
}

#[cfg(test)]
mod dependency_fetch_tests {
    use super::*;

    #[test_id(tm868ki)]
    #[test]
    fn sccache_target_maps_known_arches_to_mozillas_release_triples() {
        assert_eq!(
            sccache_target("x86_64").unwrap(),
            "x86_64-unknown-linux-musl"
        );
        assert_eq!(
            sccache_target("aarch64").unwrap(),
            "aarch64-unknown-linux-musl"
        );
        assert!(sccache_target("riscv64").is_err());
    }

    #[test_id(tgr0m4q)]
    #[test]
    fn inotify_tools_arch_maps_known_arches_to_the_bare_label() {
        assert_eq!(inotify_tools_arch("x86_64").unwrap(), "x86_64");
        assert_eq!(inotify_tools_arch("aarch64").unwrap(), "aarch64");
        assert!(inotify_tools_arch("riscv64").is_err());
    }

    #[test_id(tfag5yu)]
    #[test]
    fn sccache_url_names_the_pinned_version_and_asset() {
        let url = sccache_url("x86_64-unknown-linux-musl");
        assert_eq!(url, "https://github.com/mozilla/sccache/releases/download/v0.18.0/sccache-v0.18.0-x86_64-unknown-linux-musl.tar.gz");
    }

    #[test_id(t3k2q6d)]
    #[test]
    fn inotify_tools_url_names_the_pinned_version_and_asset() {
        let url = inotify_tools_url("aarch64");
        assert_eq!(url, "https://github.com/inotify-tools/inotify-tools/releases/download/4.26.262/inotify-tools-4.26.262-aarch64-linux.tar.gz");
    }

    #[test_id(t05rbsf)]
    #[test]
    fn sccache_tar_member_is_the_versioned_directory_the_release_asset_actually_contains() {
        // mozilla/sccache's release.yml packs the binary at <dirname>/sccache where
        // <dirname> is the same string the published .tar.gz's own filename is built
        // from — not just "sccache" at the tarball root.
        assert_eq!(
            sccache_tar_member("x86_64-unknown-linux-musl"),
            "sccache-v0.18.0-x86_64-unknown-linux-musl/sccache"
        );
    }

    /// The exact text of sccache 0.18.0's own "Enabled features" block (captured live,
    /// built with `--features webdav`) — doctor/src/real.rs's REAL_SCCACHE_018_HELP pins
    /// this same text independently; kept in sync by inspection, not by sharing code.
    const REAL_SCCACHE_018_HELP_WEBDAV_TRUE: &str = "Enabled features:\n    S3:        false\n    Redis:     false\n    Memcached: false\n    GCS:       false\n    GHA:       false\n    Azure:     false\n    WebDAV:    true\n    OSS:       false\n    COS:       false\n";

    #[test_id(t87tnqt)]
    #[test]
    fn sccache_help_has_webdav_true_passes() {
        assert!(sccache_help_has_webdav(REAL_SCCACHE_018_HELP_WEBDAV_TRUE));
    }

    #[test_id(trptfa9)]
    #[test]
    fn sccache_help_has_webdav_false_fails() {
        let help = REAL_SCCACHE_018_HELP_WEBDAV_TRUE.replace("WebDAV:    true", "WebDAV:    false");
        assert!(!sccache_help_has_webdav(&help));
    }

    #[test_id(tvsdbyy)]
    #[test]
    fn sccache_help_has_webdav_missing_line_fails() {
        assert!(!sccache_help_has_webdav(
            "sccache: error: no such option --help\n"
        ));
    }
    #[test_id(t208dyl)]
    #[test]
    fn the_dependency_phase_completes_on_a_release_with_no_vendored_mail_client() {
        let td = testkit::TempDir::new("deps-no-mail-client");
        let (release, home) = (td.path().join("release"), td.path().join("home"));
        std::fs::create_dir_all(release.join("bin")).unwrap();
        std::fs::create_dir_all(release.join("spira")).unwrap();
        std::fs::write(release.join("spira/conf.sh"), "").unwrap();
        std::fs::create_dir_all(&home).unwrap();
        let _env = testkit::env(&[
            ("HOME", home.to_str()),
            (spira_config::RELEASE_ENV, release.to_str()),
        ]);
        dependencies(true)
            .expect("a release carrying no vendor/ directory installs its dependencies");
        let retired = [concat!("ae", "rc"), concat!("spira-", "sendmail")];
        let named = |n: &str| retired.iter().any(|w| n.contains(w));
        let find = || {
            walk(&home)
                .into_iter()
                .filter(|p| p.file_name().is_some_and(|n| named(&n.to_string_lossy())))
                .collect::<Vec<_>>()
        };
        assert!(find().is_empty(), "{:?}", find());
        std::fs::create_dir_all(home.join(".local/bin")).unwrap();
        std::fs::write(home.join(".local/bin").join(retired[0]), "").unwrap();
        assert_eq!(find().len(), 1, "the walk finds a planted retired name");
    }

    fn walk(dir: &Path) -> Vec<PathBuf> {
        let Ok(rd) = std::fs::read_dir(dir) else {
            return Vec::new();
        };
        rd.flatten()
            .flat_map(|e| {
                let p = e.path();
                let mut v = vec![p.clone()];
                if p.is_dir() {
                    v.extend(walk(&p));
                }
                v
            })
            .collect()
    }
}

#[cfg(test)]
mod dovecot_dropin_tests {
    use super::*;

    #[test_id(t6nh127)]
    #[test]
    fn the_dropin_orders_after_tailscaled_and_retries_and_is_written_only_where_dovecot_exists() {
        let td = testkit::TempDir::new("dovecot-dropin");
        let root = td.path().to_path_buf();
        let home = spira_config::resolve::checkout_root_for_process().unwrap();
        let units = root.join("etc");
        let lib = root.join("lib");
        std::fs::create_dir_all(&lib).unwrap();
        let search = [lib.to_str().unwrap()];
        assert_eq!(install_dovecot_dropin(&home, &units, &search), Ok(false));
        assert!(
            !units.join("dovecot.service.d").exists(),
            "no dovecot, no drop-in"
        );
        std::fs::write(lib.join("dovecot.service"), "[Service]\n").unwrap();
        assert_eq!(install_dovecot_dropin(&home, &units, &search), Ok(true));
        let out =
            std::fs::read_to_string(units.join("dovecot.service.d/spira-tailnet.conf")).unwrap();
        assert!(
            out.contains("After=tailscaled.service network-online.target"),
            "{out}"
        );
        assert!(
            out.contains("Restart=on-failure") && out.contains("StartLimitIntervalSec=0"),
            "{out}"
        );
        assert_eq!(
            install_dovecot_dropin(&home, &units, &search),
            Ok(false),
            "a rerun changes nothing"
        );
    }
}

#[cfg(test)]
mod dolt_yaml_tests {
    use super::*;

    #[test_id(tlrs8u5)]
    #[test]
    fn dolt_template_renders_with_the_data_dir() {
        let td = testkit::TempDir::new("dolt-yaml");
        let root = td.path().to_path_buf();
        let tpl = spira_config::resolve::checkout_root_for_process()
            .unwrap()
            .join("systemd/dolt-server.yaml");
        let dest = root.join("dolt-server.yaml");
        let dest = dest.to_str().unwrap();
        let data = root.to_str().unwrap();
        assert_eq!(
            place_dolt_yaml(
                tpl.to_str().unwrap(),
                dest,
                &[("@SPIRA_DOLT_DATA@", data)],
                false
            ),
            1
        );
        let out = std::fs::read_to_string(dest).unwrap();
        assert!(out.contains(&format!("data_dir: \"{data}\"")), "{out}");
        assert!(!out.contains("@SPIRA_"), "{out}");
        assert_eq!(place_dolt_yaml(tpl.to_str().unwrap(), dest, &[], false), 0);
    }
}

#[cfg(test)]
mod dolt_metrics_tests {
    use super::*;

    #[test_id(tmz8fsg)]
    #[test]
    fn metrics_disabled_is_written_without_running_dolt_and_keeps_other_keys() {
        let td = testkit::TempDir::new("dolt-metrics");
        let path = td.path().join(".dolt/config_global.json");
        assert!(!dolt_metrics_disabled(&path));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, r#"{"user.name":"x"}"#).unwrap();
        set_dolt_metrics_disabled(&path).unwrap();
        assert!(dolt_metrics_disabled(&path));
        assert!(std::fs::read_to_string(&path)
            .unwrap()
            .contains("user.name"));
    }

    #[test_id(tbsh42d)]
    #[test]
    fn unwritable_or_corrupt_config_fails() {
        let td = testkit::TempDir::new("dolt-metrics-bad");
        let path = td.path().join("config_global.json");
        std::fs::write(&path, "not json").unwrap();
        assert!(set_dolt_metrics_disabled(&path).is_err());
    }
}

#[cfg(test)]
mod nix_gc_tests {
    use super::*;
    use runtime::units::{ScriptedUnits, Units};
    use std::cell::RefCell;
    use std::sync::Arc;

    struct Fixture {
        td: testkit::TempDir,
        root: PathBuf,
        units: Arc<ScriptedUnits>,
        gc: GcPlan,
    }

    fn fixture() -> Fixture {
        let td = testkit::TempDir::new("nix-gc");
        let root = td.path().join("spira-rel");
        std::fs::create_dir_all(&root).unwrap();
        for f in ["flake.nix", "flake.lock"] {
            std::fs::write(root.join(f), "{}\n").unwrap();
        }
        let profile = td.path().join("profile/bin");
        std::fs::create_dir_all(&profile).unwrap();
        let bin = profile.join("nix-collect-garbage");
        testkit::write_exe(&bin, "#!/bin/sh\n");
        let units = Arc::new(ScriptedUnits::new(Arc::new(
            runtime::ports::VirtualClock::new(0),
        )));
        units.script(
            install::NIX_GC_UNIT_TASK,
            1_000,
            runtime::units::Exit::Code(0),
        );
        let gc = GcPlan {
            profile_bin: profile,
            log: td.path().join("run/nix-gc.log"),
            key: "rel1".into(),
        };
        Fixture {
            td,
            root,
            units,
            gc,
        }
    }

    /// A `nix build` that repoints the env link at `store/<n>`, and a `nix-store` that records its call.
    fn runner<'a>(
        f: &'a Fixture,
        next: &'a str,
        calls: &'a RefCell<Vec<String>>,
        root_fails: bool,
    ) -> impl Fn(&str, &[&str]) -> Result<(), String> + 'a {
        move |prog, args| {
            calls.borrow_mut().push(prog.to_string());
            if prog == "nix" {
                let out = args[args.iter().position(|a| *a == "-o").unwrap() + 1];
                let dest = f.td.path().join("store").join(next);
                std::fs::create_dir_all(dest.join("bin")).unwrap();
                let _ = std::fs::remove_file(out);
                std::os::unix::fs::symlink(&dest, out).unwrap();
                return Ok(());
            }
            if root_fails {
                Err("no root".into())
            } else {
                Ok(())
            }
        }
    }

    fn home_with_env(f: &Fixture) -> String {
        let home = f.td.path().join("home");
        let out = home.join(spira_config::SPIRA_ENV_REL);
        std::fs::create_dir_all(out.parent().unwrap()).unwrap();
        let old = f.td.path().join("store/old");
        std::fs::create_dir_all(old.join("bin")).unwrap();
        std::os::unix::fs::symlink(&old, &out).unwrap();
        home.display().to_string()
    }

    #[test_id(t6y1y9n)]
    #[test]
    fn a_switched_env_link_is_rooted_then_collected_by_one_background_unit_under_the_idle_limits() {
        let f = fixture();
        let home = home_with_env(&f);
        let calls = RefCell::new(vec![]);
        build_spira_env_with(
            false,
            &home,
            &f.root,
            false,
            &runner(&f, "new", &calls, false),
            Some(&*f.units as &dyn Units),
            Some(&f.gc),
        )
        .unwrap();
        assert_eq!(*calls.borrow(), ["nix", "nix-store"]);
        let started = f.units.calls();
        assert_eq!(started.len(), 1, "{started:?}");
        let name = runtime::units::UnitHandle::of(install::NIX_GC_UNIT_TASK, "rel1")
            .unwrap()
            .name;
        assert!(started[0].contains(&name), "{started:?}");
        let props = f.units.props(&name);
        assert_eq!(
            (
                props.cpu_quota_pct,
                props.nice,
                props.io_class.as_deref(),
                props.runtime_max_ms
            ),
            (Some(20), Some(10), Some("idle"), Some(1_800_000))
        );
        assert_eq!(props.output_append, Some(f.gc.log.clone()));
    }

    #[test_id(thyvcek)]
    #[test]
    fn an_unchanged_env_link_still_collects() {
        let f = fixture();
        let home = home_with_env(&f);
        let calls = RefCell::new(vec![]);
        build_spira_env_with(
            false,
            &home,
            &f.root,
            false,
            &runner(&f, "old", &calls, false),
            Some(&*f.units as &dyn Units),
            Some(&f.gc),
        )
        .unwrap();
        assert_eq!(*calls.borrow(), ["nix"]);
        assert_eq!(f.units.calls().len(), 1);
    }

    #[test_id(t64w7cu)]
    #[test]
    fn the_plan_takes_the_profile_bin_the_run_dir_and_the_release_name_and_refuses_what_does_not_resolve(
    ) {
        let td = testkit::TempDir::new("nix-gc-plan");
        let root = td.path().join("spira-rel9");
        std::fs::create_dir_all(&root).unwrap();
        let (bin, run) = (td.path().join("p/bin"), td.path().join("r"));
        let g = gc_plan(
            Ok(bin.display().to_string()),
            Ok(run.display().to_string()),
            &root,
        )
        .unwrap();
        assert_eq!(
            (g.profile_bin, g.log, g.key),
            (
                bin.clone(),
                run.join("nix-gc.log"),
                "spira-rel9".to_string()
            )
        );
        assert_eq!(
            gc_plan(
                Err("no profile".into()),
                Ok(run.display().to_string()),
                &root
            )
            .err()
            .as_deref(),
            Some("no profile")
        );
        assert_eq!(
            gc_plan(Ok(bin.display().to_string()), Err("no run".into()), &root)
                .err()
                .as_deref(),
            Some("no run")
        );
    }

    #[test_id(tsfe9w7)]
    #[test]
    fn a_dry_run_starts_nothing() {
        let f = fixture();
        let home = home_with_env(&f);
        let calls = RefCell::new(vec![]);
        build_spira_env_with(
            true,
            &home,
            &f.root,
            false,
            &runner(&f, "new", &calls, false),
            Some(&*f.units as &dyn Units),
            Some(&f.gc),
        )
        .unwrap();
        assert!(calls.borrow().is_empty());
        assert!(f.units.calls().is_empty());
    }

    #[test_id(tc0iyep)]
    #[test]
    fn a_failed_previous_env_root_returns_the_error_and_starts_nothing() {
        let f = fixture();
        let home = home_with_env(&f);
        let calls = RefCell::new(vec![]);
        let err = build_spira_env_with(
            false,
            &home,
            &f.root,
            false,
            &runner(&f, "new", &calls, true),
            Some(&*f.units as &dyn Units),
            Some(&f.gc),
        )
        .unwrap_err();
        assert!(err.contains("cannot root the previous spira-env"), "{err}");
        assert!(f.units.calls().is_empty());
    }

    #[test_id(ts5fyab)]
    #[test]
    fn a_unit_the_manager_refuses_leaves_the_install_succeeding() {
        let f = fixture();
        let home = home_with_env(&f);
        let calls = RefCell::new(vec![]);
        let unscripted = ScriptedUnits::new(Arc::new(runtime::ports::VirtualClock::new(0)));
        build_spira_env_with(
            false,
            &home,
            &f.root,
            false,
            &runner(&f, "new", &calls, false),
            Some(&unscripted as &dyn Units),
            Some(&f.gc),
        )
        .unwrap();
        assert!(unscripted.calls().is_empty());
    }

    #[test_id(tb7tarb)]
    #[test]
    fn a_missing_binary_starts_no_unit_and_leaves_the_install_succeeding() {
        let f = fixture();
        let home = home_with_env(&f);
        let calls = RefCell::new(vec![]);
        let mut gc = GcPlan {
            profile_bin: f.gc.profile_bin.clone(),
            log: f.gc.log.clone(),
            key: f.gc.key.clone(),
        };
        gc.profile_bin = f.td.path().join("nowhere");
        build_spira_env_with(
            false,
            &home,
            &f.root,
            false,
            &runner(&f, "new", &calls, false),
            Some(&*f.units as &dyn Units),
            Some(&gc),
        )
        .unwrap();
        assert!(f.units.calls().is_empty(), "no binary, no unit");
    }

    #[test_id(t5ryp44)]
    #[test]
    fn the_env_built_carries_tailscale_only_where_spira_tailscale_is_true() {
        let f = fixture();
        let home = home_with_env(&f);
        let built = |tailscale: bool| {
            let targets = RefCell::new(vec![]);
            let run = |prog: &str, args: &[&str]| {
                if prog == "nix" {
                    targets.borrow_mut().push(args[3].to_string());
                    let out = args[args.iter().position(|a| *a == "-o").unwrap() + 1];
                    let dest = f.td.path().join("store/new");
                    std::fs::create_dir_all(dest.join("bin")).unwrap();
                    let _ = std::fs::remove_file(out);
                    std::os::unix::fs::symlink(&dest, out).unwrap();
                }
                Ok(())
            };
            build_spira_env_with(false, &home, &f.root, tailscale, &run, None, None).unwrap();
            targets.into_inner()
        };
        let [off] = &built(false)[..] else {
            panic!("one build")
        };
        let [on] = &built(true)[..] else {
            panic!("one build")
        };
        assert!(off.ends_with("#spira-env"), "{off}");
        assert!(on.ends_with("#spira-env-tailscale"), "{on}");
    }

    #[test_id(tn0vvay)]
    #[test]
    fn a_flake_release_without_nix_is_refused_at_phase_minus_one() {
        let err = spira_env_plan(true, None, "h").unwrap_err();
        assert!(err.contains("nix") && err.contains("spira-env"), "{err}");
        assert!(err.contains("h/"), "{err}");
        assert_eq!(spira_env_plan(false, None, "h"), Ok(false));
        assert_eq!(spira_env_plan(false, Some("bin/nix"), "h"), Ok(false));
        assert_eq!(spira_env_plan(true, Some("bin/nix"), "h"), Ok(true));
    }
}

#[cfg(test)]
mod proc_starts_phase_tests {
    use super::*;

    #[test_id(trkxi50)]
    #[test]
    fn a_harness_home_owned_by_root_is_refused_and_one_owned_by_a_user_is_not() {
        assert!(refuse_root_owner(0, "h")
            .unwrap_err()
            .contains("owned by root"));
        assert_eq!(refuse_root_owner(1000, "h"), Ok(()));
    }

    #[test_id(t318uqy)]
    #[test]
    fn a_home_that_cannot_be_read_is_refused() {
        let td = testkit::TempDir::new("proc-starts-phase");
        let host = install::values::HostValues {
            home: td.path().join("absent").display().to_string(),
            ..Default::default()
        };
        let none = |_: &str, _: &[&str]| Ok(());
        assert!(
            proc_starts_phase(&host, "operator", &bootstrap::stat_owner, td.path(), &none)
                .unwrap_err()
                .contains("cannot stat")
        );
    }

    #[test_id(ttsyx67)]
    #[test]
    fn only_the_proc_starts_mode_skips_the_declared_environment_check() {
        let unset = || Err("SPIRA_TOML is not set".to_string());
        assert_eq!(proc_starts_or_declared(true, false, unset), Ok(true));
        for (proc_starts, system_user) in [(false, false), (false, true), (true, true)] {
            assert_eq!(
                proc_starts_or_declared(proc_starts, system_user, unset),
                unset().map(|()| false)
            );
            assert_eq!(
                proc_starts_or_declared(proc_starts, system_user, || Ok(())),
                Ok(false)
            );
        }
    }

    #[derive(Default)]
    struct Case {
        dry: bool,
        not_root: bool,
        failing_program: Option<&'static str>,
        metrics_endpoint: Option<String>,
    }

    fn plain_sudo(case: Case) -> (testkit::TempDir, Vec<String>, String, Result<(), String>) {
        let (td, calls, unit, (got, _)) = plain_sudo_metered(case);
        (td, calls, unit, got)
    }

    /// What `standalone_proc_starts_with` returns.
    type Ran = (Result<(), String>, Option<String>);

    fn plain_sudo_metered(case: Case) -> (testkit::TempDir, Vec<String>, String, Ran) {
        let td = testkit::TempDir::new("proc-starts-sudo");
        let release = spira_config::process::fixture_release(td.path(), true);
        std::fs::create_dir_all(release.join("systemd")).unwrap();
        let template = spira_config::resolve::checkout_root_for_process()
            .unwrap()
            .join("systemd/spira-proc-starts.service");
        std::fs::copy(template, release.join("systemd/spira-proc-starts.service")).unwrap();
        let (run_dir, prod) = (
            td.path().join("run").display().to_string(),
            release.join("spira").display().to_string(),
        );
        let workspaces = td.path().display().to_string();
        // An empty cache root is a declared value, not a missing one.
        let mut declare = vec![
            ("SPIRA_RUN", run_dir.as_str()),
            ("SPIRA_PROD", &prod),
            ("SPIRA_WORKSPACES", &workspaces),
            ("SPIRA_SCCACHE_DAV_ROOT", ""),
        ];
        declare.extend(
            case.metrics_endpoint
                .as_deref()
                .map(|e| ("SPIRA_METRICS_ENDPOINT", e)),
        );
        let toml = spira_config::process::fixture_toml(td.path(), &declare);
        let home = td.path().join("operator-home");
        std::fs::create_dir_all(home.join(".config/systemd/user")).unwrap();
        std::fs::write(
            home.join(".config/systemd/user/spira-runtime-prod.service"),
            format!(
                "[Service]\nEnvironment=SPIRA_TOML={}\nExecStart={}/bin/spira-runtime serve\n",
                toml.display(),
                release.display()
            ),
        )
        .unwrap();
        let dest = td.path().join("etc");
        std::fs::create_dir_all(&dest).unwrap();
        let env = std::collections::BTreeMap::from([(
            "PATH".to_string(),
            format!("{}:{}", system_paths::USR_BIN, system_paths::BIN),
        )]);
        let passwd = move |_: u32| Ok(("operator".to_string(), home.clone()));
        let calls = std::cell::RefCell::new(Vec::new());
        let rendered = std::cell::RefCell::new(String::new());
        let run = |prog: &str, args: &[&str]| {
            if prog == "install" {
                *rendered.borrow_mut() = std::fs::read_to_string(args[2]).unwrap();
            }
            calls
                .borrow_mut()
                .push(format!("{prog} {}", args.join(" ")));
            match case.failing_program {
                Some(p) if p == prog => Err(format!("{prog} failed")),
                _ => Ok(()),
            }
        };
        let pinned = std::cell::RefCell::new(None);
        let pin = |home: &Path| {
            *pinned.borrow_mut() = Some(home.to_path_buf());
            Ok(())
        };
        let owner = |_: &Path| Ok(1000);
        let got = standalone_proc_starts_with(
            None,
            &release.join("bin/spira-install"),
            &env,
            &owner,
            &passwd,
            &pin,
            !case.not_root,
            &dest,
            &run,
            case.dry,
        );
        assert_eq!(pinned.into_inner(), Some(release.join("spira")));
        (td, calls.into_inner(), rendered.into_inner(), got)
    }

    /// The push of one plain-sudo run, metered as `main` meters it.
    fn plain_sudo_push(case: Case) -> String {
        let (addr, sink) = spira_otel::metrics::fixture::fixture_sink_settled();
        install::telemetry::meter_to("install", || {
            let (_td, _, _, ran) = plain_sudo_metered(Case {
                metrics_endpoint: Some(addr),
                ..case
            });
            proc_starts_report(ran)
        });
        let body = sink.settle().expect("no push reached the fixture sink");
        for want in [
            "spira_component_invocations",
            "spira_component_duration_seconds",
            "install",
        ] {
            assert!(body.contains(want), "{want} missing from the push");
        }
        body
    }

    #[test_id(ttyki5d)]
    #[test]
    fn under_plain_sudo_the_run_pushes_to_the_endpoint_of_the_derived_config() {
        assert!(plain_sudo_push(Case {
            dry: true,
            ..Case::default()
        })
        .contains("ok"));
    }

    #[test_id(tttj7jo)]
    #[test]
    fn a_refusal_after_the_config_resolved_pushes_an_error() {
        assert!(plain_sudo_push(Case {
            not_root: true,
            ..Case::default()
        })
        .contains("error"));
    }

    #[test_id(t1jlih1)]
    #[test]
    fn under_plain_sudo_the_unit_is_rendered_for_the_operator_installed_and_started() {
        let (td, calls, unit, got) = plain_sudo(Case::default());
        assert_eq!(got, Ok(()));
        let at = |p: &str| td.path().join(p).display().to_string();
        let dest = at("etc/spira-proc-starts.service");
        assert_eq!(
            calls,
            [
                format!("install -m 0644 {dest}.tmp {dest}"),
                "systemctl daemon-reload".to_string(),
                "systemctl enable --now spira-proc-starts.service".to_string()
            ]
        );
        let lines: Vec<&str> = unit.lines().map(str::trim).collect();
        for want in [
            format!("ExecStart={}/bin/proc-starts", at("release")),
            format!("Environment=SPIRA_TOML={}", at(spira_config::FILE_NAME)),
            "User=operator".to_string(),
            format!("StandardOutput=append:{}/proc-starts.log", at("run")),
        ] {
            assert!(lines.contains(&want.as_str()), "{want} missing:\n{unit}");
        }
        let path = lines
            .iter()
            .find(|l| l.starts_with("Environment=PATH="))
            .unwrap();
        assert!(
            path.contains(&at("operator-home/.local/lib/spira-env/bin")) && !path.contains("/root"),
            "{path}"
        );
    }

    #[test_id(t4iqu4l)]
    #[test]
    fn a_dry_run_says_what_it_would_do_and_runs_nothing() {
        let (_td, calls, _, got) = plain_sudo(Case {
            dry: true,
            ..Case::default()
        });
        assert_eq!(got, Ok(()));
        assert!(calls.is_empty(), "{calls:?}");
    }

    #[test_id(thpxvo5)]
    #[test]
    fn without_root_it_refuses_with_the_sudo_command_and_runs_nothing() {
        let (td, calls, _, got) = plain_sudo(Case {
            not_root: true,
            ..Case::default()
        });
        let e = got.unwrap_err();
        assert!(
            e.contains(&format!(
                "sudo {}/release/bin/spira-install --proc-starts",
                td.path().display()
            )),
            "{e}"
        );
        assert_eq!(proc_starts_exit(&e), 1);
        assert!(calls.is_empty(), "{calls:?}");
    }

    #[test_id(tfohatf)]
    #[test]
    fn a_command_that_fails_in_the_phase_exits_as_a_phase_failure() {
        let (_td, calls, _, got) = plain_sudo(Case {
            failing_program: Some("systemctl"),
            ..Case::default()
        });
        let e = got.unwrap_err();
        assert!(e.contains("systemctl failed"), "{e}");
        assert_eq!(proc_starts_exit(&e), 2);
        assert_eq!(calls.len(), 2, "nothing runs after the failure: {calls:?}");
    }
}

#[cfg(test)]
mod live_dwarf_tests {
    use super::*;

    fn dwarf_of(home: &Path) -> Vec<(String, String)> {
        vec![(
            "77".into(),
            format!("rels/t1/bin/dwarf\0--home\0{}\0builder\0", home.display()),
        )]
    }

    #[test_id(t241n3c)]
    #[test]
    fn a_dwarf_is_this_installations_however_either_side_spells_the_home() {
        let td = testkit::TempDir::new("live-dwarf");
        let root = td.path().canonicalize().unwrap();
        let (tag, current, other) = (root.join("tag"), root.join("current"), root.join("other"));
        std::fs::create_dir_all(&tag).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        std::os::unix::fs::symlink(&tag, &current).unwrap();
        let spelt = |p: &Path| p.display().to_string();
        let refuses = |home: &Path, prod: &Path, dwarf: &Path| {
            live_dwarf_conflict(&spelt(home), &spelt(prod), &dwarf_of(dwarf)).is_err()
        };
        assert!(
            refuses(&current, &current, &tag),
            "SPIRA_HOME a symlink, the dwarf names its target"
        );
        assert!(
            refuses(&tag, &tag, &current),
            "the dwarf names a symlink to SPIRA_HOME"
        );
        assert!(
            refuses(&other, &current, &tag),
            "the dwarf's home is SPIRA_PROD"
        );
        assert!(
            !refuses(&current, &current, &other),
            "another installation's dwarf"
        );
    }
}

#[cfg(test)]
mod channel_plugin_tests {
    use super::*;

    /// The phase against a `claude` that records each call and exits `rc`: its result, what the
    /// client was asked, and what was warned.
    fn ran(
        ephemeral: bool,
        rc: u8,
        managed: Option<&str>,
    ) -> (Result<bool, String>, String, String) {
        let td = testkit::TempDir::new("channel-phase");
        let (stub, calls, file) = (
            td.path().join("claude"),
            td.path().join("calls"),
            td.path().join("managed.json"),
        );
        testkit::write_exe(
            &stub,
            &format!(
                "#!/bin/sh\necho \"$*\" >> '{}'\nexit {rc}\n",
                calls.display()
            ),
        );
        if let Some(text) = managed {
            std::fs::write(&file, text).unwrap();
        }
        let mut warned = String::new();
        let it = ChannelPlugin {
            ephemeral,
            dry: false,
            releases: "releases",
            claude: stub.to_str(),
            managed: &file,
            toml: "config.toml",
            required: false,
        };
        let result = channel_plugin_phase(it, &mut |line| warned.push_str(line));
        (
            result,
            std::fs::read_to_string(calls).unwrap_or_default(),
            warned,
        )
    }

    /// `flags` as a caller spells them, through the dispatch `run_declared` uses, against a
    /// `claude` that records and exits `rc` and is found only once `~/.local/bin` is on `PATH`:
    /// the exit code, what the client was asked, and whether the rest of install ran.
    fn standalone(flags: &[&str], rc: u8) -> (u8, String, bool) {
        let td = testkit::TempDir::new("channel-mode");
        let (stub, calls) = (td.path().join("claude"), td.path().join("calls"));
        testkit::write_exe(
            &stub,
            &format!(
                "#!/bin/sh\necho \"$*\" >> '{}'\nexit {rc}\n",
                calls.display()
            ),
        );
        let opts = parse_args_from(flags.iter().map(|f| f.to_string())).unwrap();
        let on_path = std::cell::RefCell::new(None);
        let host = ChannelHost {
            home: Some("home".into()),
            releases: "releases".into(),
            managed: &td.path().join("managed.json"),
            toml: "config.toml".into(),
            put_local_bin_on_path: &|home| *on_path.borrow_mut() = Some(home.to_string()),
            claude: &|| {
                (on_path.borrow().as_deref() == Some("home")).then(|| stub.display().to_string())
            },
        };
        let mut rest = false;
        let code = channel_plugin_or(opts, host, &mut |_| {}, |_| {
            rest = true;
            0
        });
        (
            code,
            std::fs::read_to_string(calls).unwrap_or_default(),
            rest,
        )
    }

    fn clientless_host() -> ChannelHost<'static> {
        ChannelHost {
            home: Some("home".into()),
            releases: "releases".into(),
            managed: Path::new("managed.json"),
            toml: "config.toml".into(),
            put_local_bin_on_path: &|_| {},
            claude: &|| None,
        }
    }

    #[test_id(td110qu)]
    #[test]
    fn an_install_with_no_client_succeeds_with_one_warning_naming_the_later_command() {
        let opts = parse_args_from([]).unwrap();
        let mut warned = Vec::new();
        let result = hooks_channel_plugin(&opts, &clientless_host(), &mut |line| {
            warned.push(line.to_string())
        });
        assert_eq!(result, Ok(false));
        assert!(
            matches!(&warned[..], [one] if one.contains("spira-install --channel-plugin")),
            "{warned:?}"
        );
    }

    #[test_id(tr04b2s)]
    #[test]
    fn the_standalone_mode_fails_naming_the_absent_client() {
        let opts = parse_args_from(["--channel-plugin".to_string()]).unwrap();
        let why = host_channel_plugin(&opts, &clientless_host(), true, &mut |_| {}).unwrap_err();
        assert!(
            why.contains("claude is not on PATH") && why.contains("install the agent client"),
            "{why}"
        );
        let code = channel_plugin_or(opts, clientless_host(), &mut |_| {}, |_| {
            panic!("the rest of install ran")
        });
        assert_eq!(code, 2);
    }

    #[test_id(tz52gji)]
    #[test]
    fn the_standalone_mode_asks_the_client_the_three_commands_and_exits_2_when_it_refuses() {
        let want: Vec<String> = claude_channel::commands(Path::new("releases"))
            .iter()
            .map(|argv| argv.join(" "))
            .collect();
        let (code, calls, rest) = standalone(&["--channel-plugin"], 0);
        assert_eq!(
            (code, calls.lines().collect::<Vec<_>>(), rest),
            (0, want.iter().map(String::as_str).collect(), false)
        );
        assert_eq!(standalone(&["--channel-plugin"], 1).0, 2);
        assert_eq!(
            standalone(&["--channel-plugin", "--dry"], 1),
            (0, String::new(), false)
        );
        assert_eq!(standalone(&[], 0), (0, String::new(), true));
    }

    #[test_id(tw8873k)]
    #[test]
    fn the_client_is_asked_all_three_and_an_unadmitting_file_is_answered_with_the_command() {
        let (result, calls, warned) = ran(false, 0, None);
        assert_eq!(result, Ok(true));
        let want: Vec<String> = claude_channel::commands(Path::new("releases"))
            .iter()
            .map(|argv| argv.join(" "))
            .collect();
        assert_eq!(calls.lines().collect::<Vec<_>>(), want);
        assert!(
            warned.contains("sudo install") && warned.contains("\"channelsEnabled\": true"),
            "{warned}"
        );
        let (_, _, quiet) = ran(
            false,
            0,
            Some(spira_config::claude_channel::MANAGED_SETTINGS_JSON),
        );
        assert_eq!(quiet, "");
    }

    #[test_id(t1d85fp)]
    #[test]
    fn a_refusing_client_fails_the_phase_and_an_ephemeral_install_asks_it_nothing() {
        let (result, calls, _) = ran(false, 1, None);
        assert!(result.unwrap_err().contains("plugin marketplace add"));
        assert_eq!(calls.lines().count(), 1, "{calls}");
        assert_eq!(
            ran(true, 0, None),
            (Ok(false), String::new(), String::new())
        );
    }
}

#[cfg(test)]
mod funnel_tests {
    use super::*;

    const STATUS: &str = r#"{"BackendState":"Running","Self":{"DNSName":"box.tail.ts.net.","CapMap":{"funnel":null}}}"#;

    #[test_id(t2uxuau)]
    #[test]
    fn the_funnel_phase_is_skipped_with_one_line_when_tailscale_is_off_and_not_otherwise() {
        let said = funnel_skipped_off(false).expect("off skips");
        assert!(!said.contains('\n') && said.contains("skipped"), "{said}");
        assert_eq!(funnel_skipped_off(true), None);
    }

    #[test_id(tkb4w2q)]
    #[test]
    fn the_mapping_is_set_where_absent_left_where_right_and_refused_on_a_port_that_serves_something_else(
    ) {
        let FunnelPlan::Set(set) = funnel_command(STATUS, "{}", 8443, 9123).unwrap() else {
            panic!("a mapping to set")
        };
        assert_eq!(
            set,
            [
                "funnel",
                "--bg",
                "--yes",
                "--https=8443",
                "--set-path=/github",
                "http://127.0.0.1:9123/github"
            ]
        );
        let right = r#"{"TCP":{"8443":{"HTTPS":true}},"Web":{"box.tail.ts.net:8443":{"Handlers":{"/github":{"Proxy":"http://127.0.0.1:9123/github"}}}},"AllowFunnel":{"box.tail.ts.net:8443":true}}"#;
        assert_eq!(
            funnel_command(STATUS, right, 8443, 9123),
            Ok(FunnelPlan::Right)
        );
        let bare = right.replace("9123/github", "9123");
        let FunnelPlan::Set(reset) = funnel_command(STATUS, &bare, 8443, 9123).unwrap() else {
            panic!("a bare target is set again")
        };
        assert_eq!(
            reset.last().map(String::as_str),
            Some("http://127.0.0.1:9123/github")
        );
        let shared = r#"{"TCP":{"443":{"HTTPS":true}},"Web":{"box.tail.ts.net:443":{"Handlers":{"/":{"Proxy":"http://127.0.0.1:8788"}}}}}"#;
        let refused = funnel_command(STATUS, shared, 443, 9123).unwrap_err();
        assert!(
            refused.contains("already serves /") && refused.contains("would publish it"),
            "{refused}"
        );
        let stopped = STATUS.replace("Running", "Stopped");
        assert!(
            matches!(funnel_command(&stopped, "{}", 8443, 9123), Ok(FunnelPlan::Down(why)) if why.contains("Stopped"))
        );
    }
}

#[cfg(test)]
mod operator_link_tests {
    use super::*;

    // covers: UC-operator-launchers-13
    #[test_id(ttkeivj)]
    #[test]
    fn the_install_step_links_each_operator_command_and_a_dry_run_changes_nothing() {
        let dir = testkit::TempDir::new("install-operator-links");
        let (home, releases) = (dir.join("home"), dir.join("releases"));
        std::fs::create_dir_all(releases.join("one/bin")).unwrap();
        std::os::unix::fs::symlink("one", releases.join("current")).unwrap();

        let dry = operator_link_lines(&home, &releases, true).unwrap();
        assert!(
            dry[0].contains("would: link") && dry[0].contains("ensure-cockpit"),
            "{dry:?}"
        );
        assert!(!home.join(".local").exists(), "a dry run links nothing");

        let first = operator_link_lines(&home, &releases, false).unwrap();
        assert!(first[0].starts_with("linked"), "{first:?}");
        let again = operator_link_lines(&home, &releases, false).unwrap();
        assert!(again[0].starts_with("already done"), "{again:?}");
        assert_eq!(
            std::fs::read_link(home.join(".local/bin/ensure-cockpit")).unwrap(),
            releases.join("current/bin/ensure-cockpit")
        );

        std::fs::remove_file(home.join(".local/bin/ensure-cockpit")).unwrap();
        std::fs::write(home.join(".local/bin/ensure-cockpit"), "hand-made").unwrap();
        assert!(
            operator_link_lines(&home, &releases, false).is_err(),
            "a file that is not a link stops the install"
        );
    }

    // covers: UC-operator-launchers-14
    #[test_id(t6gab5n)]
    #[test]
    fn cockpit_remote_is_linked_through_current_and_a_link_elsewhere_is_replaced_and_reported() {
        let dir = testkit::TempDir::new("install-cockpit-remote");
        let (home, releases) = (dir.join("home"), dir.join("releases"));
        std::fs::create_dir_all(releases.join("one/bin")).unwrap();
        std::os::unix::fs::symlink("one", releases.join("current")).unwrap();
        let path = home.join(".local/bin/cockpit-remote");
        let line = |lines: Vec<String>| {
            lines
                .into_iter()
                .find(|l| l.contains("cockpit-remote"))
                .unwrap()
        };

        let first = line(operator_link_lines(&home, &releases, false).unwrap());
        assert!(first.starts_with("linked"), "{first}");
        assert_eq!(
            std::fs::read_link(&path).unwrap(),
            releases.join("current/bin/cockpit-remote")
        );
        let again = line(operator_link_lines(&home, &releases, false).unwrap());
        assert!(again.starts_with("already done"), "{again}");

        let hand = dir.join("elsewhere/bin/cockpit-remote");
        std::fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(&hand, &path).unwrap();
        let moved = line(operator_link_lines(&home, &releases, false).unwrap());
        assert!(
            moved.starts_with("relinked") && moved.contains(&hand.display().to_string()),
            "{moved}"
        );
        assert_eq!(
            std::fs::read_link(&path).unwrap(),
            releases.join("current/bin/cockpit-remote")
        );
    }
}
