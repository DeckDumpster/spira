//! The program's host: the readings of this machine and the requests run against its intake.

use std::collections::BTreeMap;
use std::io::Write;
use std::sync::Mutex;
use std::time::Duration;

use runtime::ports::{Proc, ProcSpec, SysProc};
use spira_pub::persona::{self, Pass};
use tower_readings::{Prompt, SweepData};
use watchtower::cpu_throttle::Sample;

use crate::gather::{self, Part};
use crate::Host;

const NOMINAL: &str = "SWEEP:NOMINAL";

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
        let f: tower_readings::Finding =
            serde_json::from_str(finding).map_err(|e| format!("alarm: {e}"))?;
        match watchtower::incident::alarm_outcome(&f) {
            watchtower::incident::AlarmOutcome::Noted => Ok(format!("noted {}", f.title)),
            watchtower::incident::AlarmOutcome::Deduped => Ok(format!("deduped {}", f.title)),
            watchtower::incident::AlarmOutcome::Failed => {
                Err(format!("incident alarm failed for {}", f.title))
            }
        }
    }

    fn clear(&self, reference: &str) -> Result<String, String> {
        watchtower::incident::clear(reference).map(|()| format!("cleared {reference}"))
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

    fn prompt(&self, prompt: &str) -> Result<String, String> {
        let p: Prompt = serde_json::from_str(prompt).map_err(|e| format!("prompt: {e}"))?;
        let at = spira_config::vtime::now_epoch();
        let pass = if p.text.starts_with(NOMINAL) {
            Pass::Nominal { at }
        } else {
            Pass::Wanted { at, prompt: p.text }
        };
        spira_pub::Publisher::new(crate::NAME)
            .and_then(|publisher| persona::say(&publisher, persona::OPS, &pass))
            .map_err(|e| format!("prompt: {e}"))?;
        if let Some(m) = &p.lapsed_now {
            let marker = watchtower::process::sweep_cfg()?.lapsed_marker();
            std::fs::write(&marker, format!("{m}\n"))
                .map_err(|e| format!("{}: {e}", marker.display()))?;
        }
        Ok(persona::OPS_TOPIC.to_string())
    }

    fn log(&self, line: &str) -> Result<String, String> {
        let path =
            std::path::Path::new(&spira_config::process::cfg("SPIRA_RUN")?).join("watchtower.log");
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        writeln!(f, "{} spira: {line}", watchtower::log::now_iso())
            .map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(path.display().to_string())
    }
}
