//! batcher-cut as a library: the IO seam (git, the round VM, the queue's round verbs, the forge,
//! the bead store) and the per-repo pacing the `batcher` binary drives, so a scheduler task can
//! call the same seam in its own process instead of forking `batcher rounds-*`. The binary
//! (`src/main.rs`) is the old one-shot driver over this library; the pure decisions stay in the
//! `batcher` crate.

pub use batcher_pure::attribute;
pub mod claim;
#[allow(dead_code)]
pub mod endpass;
pub mod expired;
pub mod gitport;
pub mod handed;
pub mod io;
pub mod judge;
pub mod opts;
pub mod pace;
pub mod pairs;
pub mod redtip;
pub mod replay;
pub mod replay_run;
pub mod resolution;
pub mod screen;
pub mod seeds;
pub mod tree_reads;
pub mod vm;
pub mod watchdog;

use std::collections::BTreeMap;
use std::path::PathBuf;

use io::{Env, Land, Repo};
use spira_config::process::{cfg, cfg_parse};

/// The repo's land mode, root and land ref, from the registry (`spira_config::repos`) — the
/// one source of those facts; a second source for them is what law-schema-over-code forbids.
///
/// `repo_land` already normalizes the `queue.forge` alias to `queue`, so only `queue` and
/// `queue.local` are ever seen here (sp-o1jm6, epic sp-hq9x8).
pub fn find_repo(env_: &Env, name: &str) -> Result<Repo, String> {
    // spira_config::repos (sp-k6lku, "wave 4.13") in-process, instead of three separate
    // repo_land/repo_root/spira_landref bash seam calls.
    let reg = io::registry(env_);
    let mode = reg.land(name);
    let land = match mode.as_str() {
        "queue" => Land::Forge,
        "queue.local" => Land::Local,
        other => {
            return Err(format!(
                "{name}: mode is {other:?}, not queue or queue.local"
            ))
        }
    };
    let path = reg.root(name).unwrap_or_default();
    if path.is_empty() {
        return Err(format!(
            "{name}: repo_root returned nothing — the registry has no row for it"
        ));
    }
    let base = spira_config::repos::landref(&reg, name).unwrap_or_default();
    if base.is_empty() {
        return Err(format!(
            "{name}: spira_landref could not resolve a base ref"
        ));
    }
    // SPIRA_FORGE, resolved once at the top level into `env_.forge` — not re-read here; the
    // bare-`forge` default lives in spira/conf.d/SPIRA_FORGE, the one source (sp-yv4b3).
    let forge = env_.forge.clone();
    Ok(Repo {
        name: name.to_string(),
        path: PathBuf::from(path),
        base,
        forge,
        land,
    })
}

/// `round-vm` from the declared release, unless the caller names another.
fn default_round_vm() -> Result<PathBuf, String> {
    spira_config::release_env::tool("round-vm").map(PathBuf::from)
}

fn manifest_field(field: &str) -> Result<String, String> {
    let root = spira_config::release_env::release_root_for_process()?;
    spira_config::resolve::read_manifest_field(&root, field)
        .filter(|v| !v.is_empty())
        .ok_or_else(|| format!("{}/MANIFEST has no `{field}`", root.display()))
}

/// Every field sourced from a registered `spira/conf.d` key is read exactly once here, through
/// `spira_config::process::cfg`/`cfg_parse` — THE ONE DOOR (per Ryan 2026-10-05: one source of
/// config) — and handed down as a plain field from here on; nothing downstream re-reads the
/// environment. A key that cannot be resolved is a refusal naming it, never a Rust-level
/// default standing in for it. `SPIRA_BATCHER_ROUND_SLOTS`/`SPIRA_BATCHER_POLL_SECS`/
/// `SPIRA_VERDICTS`/`SPIRA_BATCHER_LAND_LOCK_ATTEMPTS`/`SPIRA_BATCHER_LAND_LOCK_WAIT`/
/// `SPIRA_BATCHER_LAND_UNPAUSE` (a pause-file path; unset = off) are NOT registered keys (`ls
/// spira/conf.d/` does not name them) — they stay bare `env::var` reads with their existing
/// defaults.
pub fn env_from_cfg(home: PathBuf, run: PathBuf, round_vm: Option<PathBuf>) -> Result<Env, String> {
    let var = |k: &str| std::env::var(k).ok();
    Ok(Env {
        lc_rows: Default::default(),
        lc_handed: Default::default(),
        handed: Default::default(),
        home: home.clone(),
        run: run.clone(),
        queue_dir: PathBuf::from(cfg("SPIRA_QUEUE_DIR")?),
        forge: PathBuf::from(cfg("SPIRA_FORGE")?),
        // Every harness tool from the declared release.
        tsd_bin: Some(PathBuf::from(spira_config::release_env::tool("tsd-write")?)),
        round_vm: match round_vm {
            Some(r) => r,
            None => default_round_vm()?,
        },
        queue_bin: PathBuf::from(spira_config::release_env::tool("queue")?),
        rebase_stale_bin: PathBuf::from(spira_config::release_env::tool("rebase-stale")?),
        testenv_bin: PathBuf::from(spira_config::release_env::tool("testenv")?),
        gate_bin: PathBuf::from(spira_config::release_env::tool("gate")?),
        test_registry_bin: spira_config::release_env::tool("test-registry")
            .ok()
            .map(PathBuf::from),
        round_slots: var("SPIRA_BATCHER_ROUND_SLOTS")
            .and_then(|v| v.trim().parse().ok())
            .filter(|n: &u32| *n > 0),
        hypervisor: io::Hypervisor {
            host_mib: cfg_parse::<u64>("SPIRA_HYPERVISOR_MEM_MIB")?,
            round_vm_mib: cfg_parse::<u64>("SPIRA_ROUND_VM_MEM_MIB")?,
            runner_mib: cfg_parse::<u64>("SPIRA_CI_RUNNER_MEM_MIB")?,
        },
        poll: poll_interval(var("SPIRA_BATCHER_POLL_SECS").as_deref()),
        // Batcher-parity (sp-myi6w): the Concierge's own proven values, not testenv-batch.sh's
        // own hardware-derived or unpinned defaults — see io::run_suites.
        maxpar: cfg_parse::<u32>("SPIRA_BATCH_MAXPAR")?,
        wall_secs: cfg_parse::<u64>("SPIRA_BATCHER_WALL_SECS")?,
        stall_secs: cfg_parse::<u64>("SPIRA_BATCHER_STALL_SECS")?,
        git_name: cfg("SPIRA_GIT_NAME")?,
        git_email: cfg("SPIRA_GIT_EMAIL")?,
        lc_bin: Some(PathBuf::from(spira_store::lifecycle_row::lc_bin()?)),
        lc_timeout: cfg_parse::<u64>("SPIRA_LC_TIMEOUT")?,
        verdicts: gate::cert::verdicts_dir(var("SPIRA_VERDICTS").as_deref(), &run),
        land_lock_attempts: var("SPIRA_BATCHER_LAND_LOCK_ATTEMPTS")
            .and_then(|v| v.parse().ok())
            .unwrap_or(10),
        land_lock_wait: std::time::Duration::from_secs(
            var("SPIRA_BATCHER_LAND_LOCK_WAIT")
                .and_then(|v| v.parse().ok())
                .unwrap_or(30),
        ),
        land_lock_deadline: std::time::Duration::from_secs(cfg_parse::<u64>(
            "SPIRA_BATCHER_LAND_LOCK_DEADLINE",
        )?),
        orphan_redrive_after: cfg_parse::<u64>("SPIRA_BATCHER_ORPHAN_REDRIVE_SECS")?,
        pause_lift_after: cfg_parse::<u64>("SPIRA_BATCHER_PAUSE_LIFT_SECS")?,
        round_slack: cfg_parse::<u64>("SPIRA_BATCHER_ROUND_SLACK_SECS")?,
        results_retention: spira_config::results_retention::Retention::from_config()?,
        home_repo: io::registry_of(&home).home_repo().to_string(),
        home_ships_release: spira_config::process::home_repo_ships_release(),
        commit: manifest_field("commit"),
        repo: manifest_field("repo"),
        bus: spira_pub::report::Bus::Configured,
        land_unpause: var("SPIRA_BATCHER_LAND_UNPAUSE")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from),
    })
}

/// `SPIRA_BATCHER_POLL_SECS` as the gap between polls: seconds, fractions allowed;
/// 2 s when unset or unreadable.
pub fn poll_interval(secs: Option<&str>) -> std::time::Duration {
    let s = secs
        .and_then(|v| v.trim().parse::<f64>().ok())
        .filter(|s| s.is_finite())
        .unwrap_or(2.0);
    std::time::Duration::from_secs_f64(s.clamp(0.05, 3600.0))
}

/// The most members one cut may write within the store's limits (`cap_round`'s bound).
pub use cut_limits::MAX_CUT_MEMBERS;

/// Whether a round tree declares its own testenv (`gate::own`), which certifies it with no suites.
pub use gate::own::declares_own_testenv;

/// Why a forge round's PR was not opened.
#[derive(Debug, Default)]
pub struct OpenError {
    pub why: String,
    /// The same batch would meet it again; otherwise it can pass by itself.
    pub recurs: bool,
    /// Each member whose branch brings non-members' commits, with those beads.
    pub carriers: BTreeMap<String, Vec<String>>,
}

impl From<String> for OpenError {
    fn from(why: String) -> Self {
        OpenError {
            why,
            ..OpenError::default()
        }
    }
}

impl From<OpenError> for String {
    fn from(e: OpenError) -> Self {
        e.why
    }
}

/// The base a forge round's PR opens on: re-confirmed, and refused when the head carries a
/// non-member's commits.
pub fn round_pr_base(
    repo: &Repo,
    merged: &[batcher::core::Member],
    batch_head: &str,
) -> Result<String, OpenError> {
    let base_sha = io::confirm_base(repo, batch_head)?;
    let ids: Vec<String> = merged.iter().map(|m| m.id.clone()).collect();
    let foreign = io::foreign_beads(repo, &base_sha, batch_head, &ids)?;
    if !foreign.is_empty() {
        let mut carriers = BTreeMap::new();
        for m in merged {
            let mut brought = io::foreign_beads(repo, &base_sha, &m.tip, &ids)?;
            brought.retain(|id| foreign.contains(id));
            if !brought.is_empty() {
                carriers.insert(m.id.clone(), brought);
            }
        }
        return Err(OpenError {
            why: format!(
                "round head carries commits of non-member bead(s) {} — refusing to open",
                foreign.join(", ")
            ),
            recurs: true,
            carriers,
        });
    }
    Ok(base_sha)
}

/// [`round_pr_base`], then [`open_round_pr_on`] it.
#[allow(clippy::too_many_arguments)]
pub fn open_round_pr(
    env_: &Env,
    repo: &Repo,
    merged: &[batcher::core::Member],
    batch_head: &str,
    shots: &str,
    round_start: u64,
    attribution_seconds: Option<u64>,
    regreen_seconds: Option<u64>,
    deny: Option<&vm::DenySnapshot>,
) -> Result<(String, Result<(), String>), OpenError> {
    let base_sha = round_pr_base(repo, merged, batch_head)?;
    open_round_pr_on(
        env_,
        repo,
        merged,
        batch_head,
        &base_sha,
        shots,
        round_start,
        attribution_seconds,
        regreen_seconds,
        deny,
    )
}

/// A forge round's PR on a base [`round_pr_base`] answered: `queue batch open` with the
/// members' titles and `shots` appended, the verdict green, the round metric. The PR number,
/// and whether auto-merge was armed.
#[allow(clippy::too_many_arguments)]
pub fn open_round_pr_on(
    env_: &Env,
    repo: &Repo,
    merged: &[batcher::core::Member],
    batch_head: &str,
    base_sha: &str,
    shots: &str,
    round_start: u64,
    attribution_seconds: Option<u64>,
    regreen_seconds: Option<u64>,
    deny: Option<&vm::DenySnapshot>,
) -> Result<(String, Result<(), String>), OpenError> {
    let prr = batcher::core::pr_record(merged);
    let base_branch = repo
        .base
        .rsplit('/')
        .next()
        .unwrap_or(&repo.base)
        .to_string();
    let body = format!(
        "Merge-queue batch: {} beads for {}, onto {}.\n\n{}\n{shots}",
        merged.len(),
        repo.name,
        base_branch,
        prr.body
    );
    // queue batch open records the batch before the PR exists, refuses while one is open, and
    // arms auto-merge; the PR title is its own, `queue: <n> beads for <repo>`.
    let member_pairs: Vec<(String, String)> = merged
        .iter()
        .map(|m| (m.id.clone(), m.tip.clone()))
        .collect();
    let (pr_n, armed) = io::batch_open(env_, repo, &member_pairs, batch_head, &body)?;
    io::write_local_verdict(env_, &repo.name, "green", "");
    println!("{}", batcher::core::opened_event(&prr).text);
    println!(
        "batcher {}: PR {} opened — {} member(s)",
        repo.name,
        pr_n,
        merged.len()
    );

    let pr_n_out = pr_n.clone();
    let mut fields = vec![
        ("repo", repo.name.clone()),
        ("verdict", "green".to_string()),
        ("members", merged.len().to_string()),
        ("pr", pr_n.clone()),
        (
            "duration_ms",
            ((spira_config::vtime::now_epoch() - round_start) * 1000).to_string(),
        ),
        ("base", base_sha.to_string()),
    ];
    if let Some(a) = attribution_seconds {
        fields.push(("attribution_seconds", a.to_string()));
    }
    if let Some(r) = regreen_seconds {
        fields.push(("regreen_seconds", r.to_string()));
    }
    for (k, v) in deny.into_iter().flat_map(|d| d.fields()) {
        fields.push((k, v));
    }
    io::tsd_append_round(env_, &fields);
    Ok((pr_n_out, armed))
}
