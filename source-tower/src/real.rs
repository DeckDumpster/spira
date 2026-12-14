//! The program's host: the readings of this machine and the requests run against its intake.

use std::collections::BTreeMap;
use std::io::Write;
use std::sync::Mutex;
use std::time::Duration;

use runtime::ports::{Proc, ProcSpec, SysProc};
use tower_readings::{LogLine, SweepData};
use watchtower::cpu_throttle::Sample;

use crate::gather::{self, Part};
use crate::Host;

/// The CPU counters of the last report, which the next reading's interval is taken from.
#[derive(Default)]
pub struct Real {
    cpu: Mutex<BTreeMap<String, Sample>>,
}

impl Real {
    fn carried(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, Sample>> {
        self.cpu.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Host for Real {
    fn reading(&self, part: Part, now_s: i64) -> Result<String, String> {
        let cfg = watchtower::process::sweep_cfg()?;
        let prev = self.carried().clone();
        let data: SweepData = gather::collect(now_s, &cfg, part, &prev);
        if part == Part::Report {
            *self.carried() = data
                .cpu_throttle_samples
                .iter()
                .map(|(u, s)| {
                    (
                        u.clone(),
                        Sample {
                            periods: s.periods,
                            throttled: s.throttled,
                        },
                    )
                })
                .collect();
        }
        serde_json::to_string(&data).map_err(|e| e.to_string())
    }

    fn alarm(&self, finding: &str) -> Result<String, String> {
        watchtower::incident::alarm_said(finding)
    }

    fn clear(&self, reference: &str) -> Result<String, String> {
        watchtower::incident::clear_said(reference)
    }

    fn drain_check(&self, deadline_ms: u64) -> Result<String, String> {
        let spec = ProcSpec {
            prog: "world".into(),
            args: vec!["drain-check".into()],
            stdin: vec![],
            deadline: Duration::from_millis(deadline_ms),
        };
        match SysProc.run(&spec)? {
            o if o.code == Some(0) => Ok("drain checked".into()),
            o => Err(format!(
                "world drain-check exited {:?}: {}",
                o.code,
                String::from_utf8_lossy(&o.stderr).trim()
            )),
        }
    }

    fn log(&self, input: &str) -> Result<String, String> {
        let line: LogLine = serde_json::from_str(input).map_err(|e| format!("log: {e}"))?;
        let path =
            std::path::Path::new(&spira_config::process::cfg("SPIRA_RUN")?).join("watchtower.log");
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        writeln!(f, "{} spira: {}", watchtower::log::now_iso(), line.text)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        if let Some(m) = &line.lapsed_now {
            let marker = watchtower::process::sweep_cfg()?.lapsed_marker();
            std::fs::write(&marker, format!("{m}\n"))
                .map_err(|e| format!("{}: {e}", marker.display()))?;
        }
        Ok(path.display().to_string())
    }
}
