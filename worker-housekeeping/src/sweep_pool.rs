//! The runner of `sweep.pool.run`: the one program that measures, trims and evicts the build pool.

use std::path::PathBuf;
use std::time::SystemTime;

use spira_config::build_dir::{self as bd, pool};

use crate::env::Env;

pub fn run(env: &Env) -> Result<String, String> {
    let bases = bd::parse_bases(&env.pin(bd::BASE_ENV)?);
    let number = |key: &str| -> Result<u64, String> {
        let raw = env.pin(key)?;
        raw.trim()
            .parse()
            .map_err(|_| format!("{key} is not a number: {raw:?}"))
    };
    let state_dir = Some(env.pin(deciders::sweep_pool::STATE_DIR_KEY)?)
        .filter(|d| !d.is_empty())
        .map_or_else(|| env.run_dir().join("round-vm"), PathBuf::from);
    let building = pool::lock_held(&state_dir.join(deciders::gate_worker::HOST_SLOT_FILE))
        || pool::release_build_running(&bases);
    let registry = spira_config::repos::Registry::from_env(
        std::env::vars().collect(),
        &spira_config::resolve::locate_home_for_process()?,
    );
    let limits = pool::Limits {
        budget_bytes: number(bd::BUDGET_ENV)?.saturating_mul(1 << 30),
        floor_pct: number("SPIRA_DISK_FLOOR_PCT")?,
        registry: &registry,
    };
    let pass = pool::sweep(
        &bases,
        &limits,
        building,
        SystemTime::now(),
        &pool::statvfs,
        &spira_config::build::size_of,
    );
    bd::push(
        &spira_config::process::metrics_sink("build-dir"),
        &pass.samples,
    );
    if pass.deferred {
        return Ok("deferred: a landing round is building".into());
    }
    let said: Vec<String> = pass
        .trimmed
        .iter()
        .map(|(dir, t)| format!("trimmed {}: {t}", dir.display()))
        .chain(pass.deleted.iter().map(ToString::to_string))
        .chain(pass.notes)
        .chain(pass.no_room.map(|why| format!("no room: {why}")))
        .collect();
    said.iter().for_each(|l| eprintln!("sweep.pool: {l}"));
    Ok(said.join("\n"))
}
