//! The runner of `sweep.pool.run`: the one program that measures, trims and evicts the build pool.

use std::path::PathBuf;
use std::time::SystemTime;

use spira_config::build_dir::{self as bd, pool};
use spira_config::shares;

use crate::env::Env;

pub fn run(env: &Env) -> Result<String, String> {
    let bases = bd::parse_bases(&env.pin(bd::BASE_ENV)?);
    let number = |key: &str| -> Result<u64, String> {
        let raw = env.pin(key)?;
        raw.trim()
            .parse()
            .map_err(|_| format!("{key} is not a number: {raw:?}"))
    };
    // Stated before anything that can defer: a session cannot start without it.
    if let Some(first) = bases.first() {
        shares::publish(first, &shares::of(&inputs(env)?))
            .map_err(|e| format!("cannot state the shares under {}: {e}", first.display()))?;
    }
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

/// This machine, and what the configuration asks of it: the one reading of cores and memory a
/// session's numbers come from.
fn inputs(env: &Env) -> Result<shares::Inputs, String> {
    fn parsed<T: std::str::FromStr>(env: &Env, key: &str) -> Result<Option<T>, String> {
        let raw = env.pin(key)?;
        match raw.trim() {
            "" => Ok(None),
            v => v
                .parse()
                .map(Some)
                .map_err(|_| format!("{key} is not a number: {raw:?}")),
        }
    }
    let need = |key: &str| parsed::<u64>(env, key)?.ok_or_else(|| format!("{key} is not set"));
    let mem_avail_mib = match parsed(env, "SPIRA_BATCH_MEM_AVAIL_MIB")? {
        Some(n) => n,
        None => {
            spira_config::proc_table::memory_available_kib()
                .ok_or("cannot read the memory available")?
                / 1024
        }
    };
    Ok(shares::Inputs {
        cores: std::thread::available_parallelism()
            .map_err(|e| format!("cannot read the core count: {e}"))?
            .get() as u32,
        mem_avail_mib,
        mem_reserve_mib: need("SPIRA_BATCH_MEM_RESERVE_MIB")?,
        mem_per_suite_mib: need("SPIRA_BATCH_MEM_PER_SUITE_MIB")?,
        ceiling: parsed(env, "SPIRA_BATCH_MAXPAR_CEILING")?,
        requested: parsed(env, "SPIRA_BATCH_MAXPAR")?,
    })
}
