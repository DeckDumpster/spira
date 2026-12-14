//! The program's host: the readings of this machine and the requests run against its intake.

use std::time::Duration;

use runtime::ports::{Proc, ProcSpec, SysProc};
use tower_readings::SweepData;

use crate::gather::{self, Part};
use crate::Host;

pub struct Real;

impl Host for Real {
    fn reading(&self, part: Part, now_s: i64) -> Result<String, String> {
        let cfg = watchtower::process::sweep_cfg()?;
        let data: SweepData = gather::collect(now_s, &cfg, part, &Default::default());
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
}
