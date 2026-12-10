//! The Host section's ports on the real box: the config for `certify_par`, `target-reap`'s dry
//! run for the stale counts, the store's socket for the section, and the statvfs and `/proc/pressure`
//! reads the sample is made of.

use std::path::{Path, PathBuf};

use reconciler_engine::lc::Socket;

use crate::host_section::{self as hs, Cfg, Config, Ports, Reaper, Stale};

/// The filesystem root, where the host section measures the root role.
pub const ROOT_PATH: &str = system_paths::ROOT;
const DEFAULT_PSI_DIR: &str = system_paths::PROC_PRESSURE;

/// The config as it is on disk now.
pub struct SpiraConfig;

impl Config for SpiraConfig {
    fn get(&self, key: &str) -> Result<u64, String> {
        let name = key.to_ascii_uppercase().replace('.', "_");
        let v = spira_config::process::fresh(std::slice::from_ref(&name))?
            .remove(&name)
            .ok_or_else(|| format!("{key} is not declared"))?;
        v.parse()
            .map_err(|_| format!("{key} is {v:?}, not a whole number"))
    }
}

/// `target-reap`'s dry run over the worktrees directory, which counts what is stale.
pub struct TargetReap {
    pub worktrees: PathBuf,
}

/// The count after `verb` (`would remove` / `removed`) on the first line that carries one.
pub fn count_after(out: &str, verb: &str) -> Option<u64> {
    out.lines().find_map(|l| {
        let rest = l.split_once(&format!("{verb} "))?.1;
        rest.split_whitespace().next()?.parse().ok()
    })
}

impl TargetReap {
    fn count_in_process(&self, what: Stale) -> Result<String, String> {
        let mut args: Vec<String> = ["--dry-run", "--fraction", "1"].map(String::from).to_vec();
        if what == Stale::Scratch {
            args.push("--scratch".into());
        }
        args.extend(["--worktrees".into(), self.worktrees.display().to_string()]);
        let (mut out, mut err) = (Vec::new(), Vec::new());
        match testenv::target_reap::run(&args, &mut out, &mut err) {
            0 => Ok(String::from_utf8_lossy(&out).into_owned()),
            code => Err(format!(
                "target-reap exited {code}: {}",
                String::from_utf8_lossy(&err).trim()
            )),
        }
    }
}

impl Reaper for TargetReap {
    fn stale(&self, what: Stale) -> Result<u64, String> {
        let out = self.count_in_process(what)?;
        count_after(&out, "would remove")
            .ok_or_else(|| format!("target-reap said no count: {out:?}"))
    }
}

/// The paths the roles are measured at: `scratch` and `psi_dir` are the probes' own, as the
/// caller resolved them, and the worktrees sit under the run directory at the declared subdir.
pub fn cfg_of(run: &Path, scratch: Option<String>, psi_dir: Option<String>) -> Result<Cfg, String> {
    Ok(Cfg {
        scratch: scratch.unwrap_or_else(|| system_paths::TMP.to_string()),
        worktrees: run
            .join(spira_config::process::cfg("SPIRA_HOST_WORKTREE_SUBDIR")?)
            .to_string_lossy()
            .into_owned(),
        root: ROOT_PATH.to_string(),
        psi_dir: psi_dir.unwrap_or_else(|| DEFAULT_PSI_DIR.to_string()),
    })
}

/// One watchtower pass over the section, at the real box.
pub fn pass(now: u64, cfg: &Cfg) -> Result<String, String> {
    let reaper = TargetReap {
        worktrees: PathBuf::from(&cfg.worktrees),
    };
    let lc = Socket(spira_store::lc_call::LcClient::configured()?);
    let sample = hs::sample(cfg, &|p| crate::fsstat::usage(p), &|p| {
        std::fs::read_to_string(p).ok()
    });
    let r = hs::run(
        &Ports {
            lc: &lc,
            config: &SpiraConfig,
            reaper: &reaper,
        },
        now,
        &sample,
    )?;
    let unreadable = if r.unreadable.is_empty() {
        String::new()
    } else {
        format!(", not published: cannot read {}", r.unreadable.join(" "))
    };
    Ok(format!(
        "watchtower: host section{}{unreadable}",
        if r.published {
            " — published"
        } else {
            " — unchanged"
        }
    ))
}

/// The pressure band published, then one pass over the host section, as the sentinel's
/// conditions check ran them after its probes.
pub fn publish(run: &Path, now: u64) -> Result<String, String> {
    let getenv = crate::process::getenv;
    let psi_dir = getenv("SPIRA_PSI_DIR");
    let pressure_dir = psi_dir.clone().unwrap_or_else(|| DEFAULT_PSI_DIR.into());
    if let Some(line) = publish_pressure(now, run, Path::new(&pressure_dir)) {
        crate::log::log(&line);
    }
    cfg_of(run, getenv("SPIRA_TMP_PROBE_PATH"), psi_dir).and_then(|c| pass(now, &c))
}

/// This process outlives its passes, so it keeps one publisher: it stays connected and
/// republishes the recorded band to a broker that comes back.
fn publish_pressure(now: u64, run: &Path, psi_dir: &Path) -> Option<String> {
    use crate::pressure_topic::{run_pass, Pressure};
    static PRESSURE: std::sync::OnceLock<Result<Pressure, String>> = std::sync::OnceLock::new();
    let held = PRESSURE.get_or_init(|| {
        Pressure::configured(
            run,
            &crate::process::getenv("SPIRA_CGROUP_ROOT")
                .unwrap_or_else(|| system_paths::SYS_FS_CGROUP.to_string()),
        )
        .inspect(Pressure::reconnect_recorded)
    });
    run_pass(held.as_ref(), psi_dir, &spira_config::process::cfg, now)
}
