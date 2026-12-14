//! `flow.watch.observe`: the `bead-stage` family brought up to the lifecycle log and the backlog
//! recorded in its family.

use bead::hold_review::manual_raises;
use deciders::flow_watch::{FlowSnapshot, Params};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::ops::Deref;
use std::process::Stdio;
use task_kernel::world::{strings, World};

/// The world a flow read is asked through.
pub struct Flow<'a>(pub &'a World);

impl Deref for Flow<'_> {
    type Target = World;

    fn deref(&self) -> &World {
        self.0
    }
}

/// The `items` of the `{watermark, items}` object a `spira-lc plan items` door printed, skipping
/// any notice lines the store printed before it.
fn plan_items(out: &str) -> Option<Vec<Value>> {
    out.char_indices()
        .filter(|&(i, c)| c == '{' && (i == 0 || out.as_bytes()[i - 1] == b'\n'))
        .find_map(|(i, _)| {
            match serde_json::from_str::<Value>(&out[i..])
                .ok()?
                .get_mut("items")?
                .take()
            {
                Value::Array(list) => Some(list),
                _ => None,
            }
        })
}

/// One `<exporter> <mode>` run, bounded (`lifecycle` brings the `bead-stage` family up to the
/// lifecycle log); a failed run names its exit code and what it said on stderr.
fn exporter_run(bin: &str, mode: &str) -> Result<(), String> {
    let out = spira_config::bounded::bounded(bin)
        .arg(mode)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("{bin}: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    Err(format!(
        "{bin} {mode}: exit {}: {}",
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stderr).trim()
    ))
}

/// Ids per `plan items` call when the flow pass reads the live beads' type and labels.
const FLOW_CONTENT_CHUNK: usize = 200;

impl Flow<'_> {
    /// The beads still in the backlog: every work bead carrying the scope label whose lifecycle
    /// row is not terminal, the set `bd list --exclude-type epic,event --label <scope>` selected.
    /// The label is not the repository: a bead filed for another repository carries the scope
    /// label too, and a live epic has a lifecycle row, so the content store decides both.
    fn flow_backlog(&self, rows: Vec<spira_store::lc_state::Row>) -> Result<u64, String> {
        let live: Vec<&str> = rows
            .iter()
            .filter(|r| !r.terminal())
            .map(|r| r.bead_id.as_str())
            .collect();
        let mut ids = vec![];
        for chunk in live.chunks(FLOW_CONTENT_CHUNK) {
            let argv = ["plan", "items", "--ids", &chunk.join(",")];
            let out = self.lc_named(&argv)?;
            let found = plan_items(&out).ok_or_else(|| {
                format!(
                    "spira-lc plan items printed no item list: {:?}",
                    out.chars().take(200).collect::<String>()
                )
            })?;
            ids.extend(
                found
                    .iter()
                    .filter(|r| self.in_flow_backlog(r))
                    .filter_map(|r| r["id"].as_str().map(str::to_string)),
            );
        }
        Ok(::reconciler_flow::io::backlog_of(
            &ids,
            &spira_store::lc_state::index(rows),
        ))
    }

    fn in_flow_backlog(&self, content: &Value) -> bool {
        let work = !matches!(content["issue_type"].as_str(), Some("epic" | "event"));
        let scoped = self.scope_label.is_empty()
            || content["labels"].as_array().is_some_and(|l| {
                l.iter()
                    .any(|x| x.as_str() == Some(self.scope_label.as_str()))
            });
        work && scoped
    }

    /// Brings `bead-stage` up to the lifecycle log. A pass that runs the exporter takes its verdict:
    /// exit 0 means it drained the log, and the store may not yet show those rows. Only a pass with
    /// nothing to export asks the store whether the family trails the log.
    fn flow_export(&self) -> Result<(), String> {
        let logged = self.lc_json(&["event-seq", "--head"])?["seq"]
            .as_u64()
            .ok_or("event-seq: no seq")?;
        let checkpoint = self
            .run_dir
            .join("tsd")
            .join(".bead-stage-checkpoint-lifecycle.json");
        let exported = fs::read_to_string(checkpoint)
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            .and_then(|v| v["last_seq"].as_u64())
            .unwrap_or(0);
        let bin = self.export_bin.as_str();
        if bin.is_empty() {
            return if logged <= exported {
                Ok(())
            } else {
                Err("bead-stage is behind the lifecycle log and no exporter is configured".into())
            };
        }
        if logged > exported {
            return exporter_run(bin, "lifecycle");
        }
        let mut lc = spira_store::lc_call::LcClient::socket(&self.lc_socket);
        let mut metrics = spira_otel::query::Store::new(self.metrics_endpoint.as_deref())
            .map_err(|e| e.to_string())?;
        if let Some((began, total)) = self.observe_bound {
            let left = total.saturating_sub(self.time.since(began));
            if left.is_zero() {
                return Err(format!("store unavailable: tried for {} s, the observe's bound, before the bead-stage check", total.as_secs()));
            }
            lc = lc.at_most(left);
            metrics = metrics.with_deadline(left);
        }
        tsd_lifecycle_export::check(&lc, &metrics)
    }

    /// The live rows, and when each one parked inside its review time at `now` falls due.
    fn flow_live(
        &self,
        now: u64,
    ) -> Result<(Vec<spira_store::lc_state::Row>, BTreeMap<String, i64>), String> {
        let listed = self.lc_listed(&["list", "--live"])?;
        let rows = spira_store::lc_state::parse_rows(&listed)
            .map_err(|e| format!("lifecycle state unreadable: {e}"))?;
        let raw: Vec<Value> = serde_json::from_str(listed.trim())
            .map_err(|e| format!("lifecycle state unreadable: {e}"))?;
        let raised = manual_raises(&listed);
        let parked = raw.iter().filter_map(|r| {
            let id = r["bead_id"].as_str()?;
            let until = bead::hold_review::parked_until(
                &strings(&r["holds"]),
                r["reason"].as_str().unwrap_or(""),
                raised.get(id).map(String::as_str),
                now as f64,
            )?;
            Some((id.to_string(), until))
        });
        Ok((rows, parked.collect()))
    }

    pub fn flow_snapshot(&self, input: &str) -> Result<String, String> {
        use ::reconciler_flow::io as flow;
        let p: Params =
            serde_json::from_str(input).map_err(|e| format!("flow.watch params unparsed: {e}"))?;
        if self.run_dir.join("world.halted").exists() {
            return serde_json::to_string(&FlowSnapshot::halted(p.now)).map_err(|e| e.to_string());
        }
        let export = self.flow_export();
        let live = self.flow_live(p.now);
        let hold_falls_due = live
            .as_ref()
            .ok()
            .and_then(|(_, parked)| parked.values().min())
            .map(|at| *at as u64);
        let backlog = live.and_then(|(rows, parked)| {
            self.flow_backlog(
                rows.into_iter()
                    .filter(|r| !parked.contains_key(&r.bead_id))
                    .collect(),
            )
        });
        if let Ok(count) = &backlog {
            let _ = flow::record_backlog_in_process(
                &self.run_dir,
                p.now,
                *count,
                (p.baseline_hours * 1800.0) as u64,
            );
        }
        serde_json::to_string(&FlowSnapshot {
            now: p.now,
            halted: false,
            export,
            backlog,
            next_change: hold_falls_due,
        })
        .map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(t4v705h)]
    #[test]
    fn the_default_answer_reads_as_the_halted_snapshot_of_the_epoch() {
        let declared = runtime::programs::declared(&testkit::manifest_dir().join("..")).unwrap();
        let ours = declared
            .iter()
            .find(|d| d.program == crate::NAME)
            .expect("the program declares its effects");
        let answer = &ours.default_answers[deciders::flow_watch::OBSERVE];
        let snap: FlowSnapshot = serde_json::from_str(answer).unwrap();
        assert_eq!(snap, FlowSnapshot::halted(0));
    }
}
