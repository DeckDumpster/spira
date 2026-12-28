//! The runner of `sweep.pool.run`: the one program that measures, trims and evicts the build pool.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use spira_config::build_dir::{self as bd, pool};

use crate::env::Env;

/// A landing round holds the host's build slot, or a release build of one holds a pool folder.
fn round_building(state_dir: &Path, bases: &[PathBuf]) -> bool {
    pool::lock_held(&state_dir.join(deciders::gate_worker::HOST_SLOT_FILE))
        || pool::release_build_running(bases)
}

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
    let building = || round_building(&state_dir, &bases);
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
        &building,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(th4v9ks)]
    #[test]
    fn a_round_is_building_while_it_holds_the_host_slot_or_a_release_builds_in_the_pool() {
        let d = testkit::TempDir::new("sweep-pool-round");
        let state = d.path().join("round-vm");
        let bases = [d.path().join("base")];
        assert!(!round_building(&state, &bases));
        let slot =
            spira_config::admission::Mutex::lock(&state, deciders::gate_worker::HOST_SLOT_FILE)
                .unwrap();
        assert!(round_building(&state, &bases));
        drop(slot);
        assert!(!round_building(&state, &bases));
        let lease = bd::lease_for(&bases, "round", "spira", 1, bd::HolderKind::Queue).unwrap();
        assert!(round_building(&state, &bases));
        lease.release();
        assert!(!round_building(&state, &bases));
    }
}
