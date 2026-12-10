//! The reconciler's duty rows over this process: each looks at the world afresh through the
//! same readers the structural pass's checks used, and steps through the remedy the check named.

use std::panic::AssertUnwindSafe;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use reconciler::rows::fleet_row_over;
use reconciler::rows::world::{duties, World};
use reconciler::{Config, Memo, Seams};
use reconciler_engine::table::Row;
use task_kernel::world::World as Host;

use crate::reconcile_host::{live_dwarves_now, RuntimeHost};
use crate::reconciler_config::Reconciler;
use crate::row_host::{Links, RowSource};

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// The rows the engine runs in the service. Refuses what the structural pass would refuse, naming it.
pub fn source(
    r: &Reconciler,
    host: &Host,
    run_dir: &std::path::Path,
    backstop_ms: u64,
) -> Result<RowSource, String> {
    let r = r.clone();
    let pinned = |k: &str| {
        r.values
            .get(k)
            .cloned()
            .ok_or_else(|| format!("{k} unknown"))
    };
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
    let (world, run_dir, home, values) = (
        host.clone(),
        run_dir.to_path_buf(),
        r.home.clone(),
        r.values.clone(),
    );
    let judge_after_ms = backstop_ms;
    let memo: Arc<Mutex<Memo>> = Arc::default();
    let config_with = move |seams: fn() -> Result<Seams, String>| -> Arc<dyn Fn() -> Result<Config, String> + Send + Sync> {
        let (world, home, values, run_dir, memo) = (world.clone(), home.clone(), values.clone(), run_dir.clone(), memo.clone());
        Arc::new(move || -> Result<Config, String> {
        let at = now_secs();
        let host = RuntimeHost::new(world.clone(), None);
        let get = |k: &str| values.get(k).cloned().ok_or_else(|| format!("{k} unknown"));
        Ok(Config::from_lookup(&get, seams()?, run_dir.clone(), home.clone(), at, reconciler_engine::clock::iso_of(at))?.with_host(Arc::new(host)).with_memo(memo.clone()))
        })
    };
    let described = move |config: Arc<dyn Fn() -> Result<Config, String> + Send + Sync>,
                          links: &Links|
          -> Result<Vec<Box<dyn Row>>, String> {
        let world = World { config };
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
