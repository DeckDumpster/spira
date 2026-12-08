// tsd-lifecycle-export — the one writer of run/tsd/'s `bead-stage` family (design
// reconciler-time-series-2026-09-27 §2/§2a):
//
//   tsd-lifecycle-export lifecycle    the control store's event log
//
// It tracks its progress in $SPIRA_RUN/tsd/.bead-stage-checkpoint-lifecycle.json, so
// re-running it exports nothing new. Rows are pushed to the metrics store in batches from
// this process; no child program is started.

use std::path::{Path, PathBuf};

use tsd_lifecycle_export::{drain, lifecycle_batch, LifecycleCheckpoint, StageRow};

fn main() {
    if let Err(e) = spira_config::release_env::ensure_release_path() {
        eprintln!("tsd-lifecycle-export: {e}");
        std::process::exit(2);
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mode = args.first().map(String::as_str);
    let sink = spira_otel::metrics::MetricsSink::for_component(
        spira_config::process::cfg("SPIRA_METRICS_ENDPOINT")
            .ok()
            .as_deref(),
        "spira-tsd-lifecycle-export",
    );
    let metered =
        spira_otel::metrics::Run::on(sink, "tsd-lifecycle-export", mode.unwrap_or("none"));
    let result = match mode {
        Some("lifecycle") => run_lifecycle(),
        _ => Err("usage: tsd-lifecycle-export lifecycle".to_string()),
    };
    metered.finish(i32::from(result.is_err()));
    if let Err(e) = result {
        eprintln!("tsd-lifecycle-export: {e}");
        std::process::exit(1);
    }
}

fn spira_run() -> Result<PathBuf, String> {
    Ok(PathBuf::from(spira_config::process::cfg("SPIRA_RUN")?))
}

fn write_checkpoint<T: serde::Serialize>(path: &Path, cp: &T) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let text = serde_json::to_string(cp).map_err(|e| e.to_string())?;
    std::fs::write(path, text).map_err(|e| format!("{}: {e}", path.display()))
}

// ── lifecycle: the control store's event log ─────────────────────────────────────────────

fn read_checkpoint<T: Default + serde::de::DeserializeOwned>(path: &Path) -> T {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn run_lifecycle() -> Result<(), String> {
    let run = spira_run()?;
    let cp_path = tsd::query::stage_checkpoint(&run);
    let cp: LifecycleCheckpoint = read_checkpoint(&cp_path);
    let lc = spira_store::lc_call::LcClient::configured()?;
    drain(
        cp,
        |after| lifecycle_batch(&lc, after),
        write_rows,
        |cp| write_checkpoint(&cp_path, cp),
    )
    .map(|_| ())
}

// ── the write path: rows go to the metrics store from this process ───────────────────────

fn write_rows(rows: &[StageRow]) -> Result<(), String> {
    let endpoint = spira_config::process::cfg("SPIRA_METRICS_ENDPOINT")?;
    tsd_lifecycle_export::push_stage_rows(&endpoint, rows)
}
