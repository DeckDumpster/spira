//! The reconciler's duty rows over this process: each looks at the world afresh through the
//! same readers the structural pass's checks used, and steps through the remedy the check named.

use std::panic::AssertUnwindSafe;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use reconciler::rows::fleet_row_over;
use reconciler::rows::transitions::transition_row;
use reconciler::rows::world::{duties, World};
use reconciler::{Config, Memo, Seams};
use reconciler_engine::table::Row;
use spira_store::lc_call::LcClient;
use task_kernel::world::World as Host;

use crate::forge::Forge;
use crate::reconcile_host::{live_dwarves_now, Landrefs, RuntimeHost};
use crate::reconciler_config::Reconciler;
use crate::row_host::{Links, RowSource};

/// The runtime's own unit, which its reconciler must not treat as a subject.
pub fn own_skip_units(instance: &str) -> Vec<String> {
    vec![spira_config::unit::unit_name(
        "runtime", "service", instance,
    )]
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// The retained bead states on the broker `cfg` names, subscribed to on the first read, so
/// describing the rows connects to nothing. Only that read waits for them: the engine's lock is
/// held across a pass, so a lost broker is answered at once.
pub fn bead_states<C>(
    cfg: C,
) -> impl Fn() -> Result<spira_pub::Values, String> + Send + Sync + Clone
where
    C: Fn(&str) -> Result<String, String> + Send + Sync + Clone,
{
    let mirror: Arc<OnceLock<Result<spira_pub::Retained, String>>> = Arc::default();
    move || {
        let mut wait = Duration::ZERO;
        let open = || {
            wait = spira_pub::CONNECT_DEADLINE;
            spira_pub::Retained::configured(
                spira_pub::topics::BEAD_STATES,
                "spira-runtime-states",
                &cfg,
            )
        };
        mirror
            .get_or_init(open)
            .as_ref()
            .map_err(String::clone)?
            .values(wait)
    }
}

/// The rows the engine runs in the service. Refuses what the structural pass would refuse, naming it.
pub fn source(
    r: &Reconciler,
    host: &Host,
    forge: &Forge,
    run_dir: &std::path::Path,
    lc_socket: &std::path::Path,
    backstop_ms: u64,
) -> Result<RowSource, String> {
    let r = r.clone();
    let pinned = |k: &str| {
        r.values
            .get(k)
            .cloned()
            .ok_or_else(|| format!("{k} unknown"))
    };
    let instance = pinned("SPIRA_INSTANCE")?;
    let runes = pinned("SPIRA_RUNES")?;
    let min_age: u64 = pinned("SPIRA_STRANDED_RUNNER_MIN_AGE")?
        .trim()
        .parse()
        .map_err(|_| "SPIRA_STRANDED_RUNNER_MIN_AGE must be a number of seconds".to_string())?;
    let ceiling = Config::from_lookup(
        &pinned,
        Seams::bare(),
        run_dir.to_path_buf(),
        r.home.clone(),
        0,
        String::new(),
    )?
    .max_live_dwarves
    .unwrap_or(i64::MAX);
    let enabled = install::bootstrap::manifest_from_env(&instance)
        .map(|m| m.enable(&instance).join("\n"))
        .unwrap_or_default();
    let (world, forge, run_dir, home, values) = (
        host.clone(),
        forge.clone(),
        run_dir.to_path_buf(),
        r.home.clone(),
        r.values.clone(),
    );
    let judge_after_ms = backstop_ms;
    let (states, lc_socket) = (
        bead_states(spira_config::process::cfg),
        lc_socket.to_path_buf(),
    );
    let (memo, landrefs): (Arc<Mutex<Memo>>, Arc<Landrefs>) = Default::default();
    let skip = own_skip_units(&instance);
    let config_with = move |seams: fn() -> Result<Seams, String>| -> Arc<dyn Fn() -> Result<Config, String> + Send + Sync> {
        let (world, forge, home, runes, enabled, landrefs, values, run_dir, memo, skip) = (world.clone(), forge.clone(), home.clone(), runes.clone(), enabled.clone(), landrefs.clone(), values.clone(), run_dir.clone(), memo.clone(), skip.clone());
        Arc::new(move || -> Result<Config, String> {
        let at = now_secs();
        let host = RuntimeHost::new(world.clone(), forge.clone(), None, home.clone().into(), runes.clone(), min_age, at, enabled.clone(), landrefs.clone());
        let get = |k: &str| values.get(k).cloned().ok_or_else(|| format!("{k} unknown"));
        let mut cfg = Config::from_lookup(&get, seams()?, run_dir.clone(), home.clone(), at, reconciler_engine::clock::iso_of(at))?.with_host(Arc::new(host)).with_memo(memo.clone());
        cfg.skip_units = skip.clone();
        Ok(cfg)
        })
    };
    let described = move |config: Arc<dyn Fn() -> Result<Config, String> + Send + Sync>,
                          links: &Links|
          -> Result<Vec<Box<dyn Row>>, String> {
        let stranded = links.stranded.clone();
        let world = World {
            config,
            stranded_due: Arc::new(move || {
                stranded.lock().unwrap_or_else(|p| p.into_inner()).clone()
            }),
        };
        let mut rows = duties(&world, judge_after_ms)?
            .into_iter()
            .map(|parts| parts.build().map_err(|e| e.to_string()))
            .collect::<Result<Vec<_>, _>>()?;
        let calls = links.calls.clone();
        let fleet = fleet_row_over(
            store_view::shared,
            ceiling,
            || live_dwarves_now(None),
            move |_| {
                calls.fetch_add(1, Ordering::SeqCst);
            },
            judge_after_ms,
        );
        rows.push(fleet.build().map_err(|e| e.to_string())?);
        let transitions = transition_row(
            store_view::shared,
            states.clone(),
            LcClient::socket(&lc_socket),
            || now_secs() as i64,
        );
        rows.push(transitions.build().map_err(|e| e.to_string())?);
        Ok(rows)
    };
    described(config_with(|| Ok(Seams::bare())), &Default::default())
        .map_err(|e| format!("the duty rows cannot be described: {e}"))?;
    let described = AssertUnwindSafe((described, config_with(Seams::production)));
    Ok(RowSource::linked(move |links| {
        let d = &described;
        (d.0 .0)(d.0 .1.clone(), links).unwrap_or_else(|e| {
            eprintln!("spira-runtime: the duty rows cannot be described: {e}");
            Vec::new()
        })
    }))
}
