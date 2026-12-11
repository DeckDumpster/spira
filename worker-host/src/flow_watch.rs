//! `flow.watch.observe` and `flow.watch.status`: the flow series read from the store, the series
//! families and the metrics, and each verdict recorded as a `reconciler-status` row.

use bead::hold_review::manual_raises;
use deciders::flow_watch::{FlowSnapshot, Params, RepoVelocity, Slots, Stage, Statuses};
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

/// Each repository's landings from a `dwell` answer, with the unheld work waiting on it.
fn velocity_of_dwell(
    answer: &Value,
    live: &[spira_store::lc_state::Row],
    p: &Params,
) -> (Vec<RepoVelocity>, Option<u64>) {
    use ::reconciler_flow::io as flow;
    let baseline_s = (p.baseline_hours * 3600.0) as u64;
    let window_s = (p.window_hours * 3600.0) as u64;
    let baseline_start = p.now.saturating_sub(baseline_s);
    let window_start = p.now.saturating_sub(window_s);
    let mut repos: BTreeMap<String, RepoVelocity> = BTreeMap::new();
    fn entry<'a>(
        repos: &'a mut BTreeMap<String, RepoVelocity>,
        repo: &str,
    ) -> &'a mut RepoVelocity {
        repos
            .entry(repo.to_string())
            .or_insert_with(|| RepoVelocity {
                repo: repo.to_string(),
                landed: 0,
                landed_baseline: 0,
                waiting: 0,
            })
    }
    let mut counted = vec![];
    for (repo, landings) in answer["landed_after"].as_object().into_iter().flatten() {
        for at in landings
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|l| l["at"].as_u64())
        {
            if at >= baseline_start && at <= p.now {
                counted.push(at);
                entry(&mut repos, repo).landed_baseline += 1;
                if at >= window_start {
                    entry(&mut repos, repo).landed += 1;
                }
            }
        }
    }
    let repo_of: BTreeMap<&str, &str> = answer["beads"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|b| Some((b["id"].as_str()?, b["repo"].as_str()?)))
        .collect();
    for row in live.iter().filter(|r| flow::is_waiting_unheld(r)) {
        entry(
            &mut repos,
            repo_of.get(row.bead_id.as_str()).copied().unwrap_or("-"),
        )
        .waiting += 1;
    }
    (
        repos.into_values().collect(),
        flow::ages_out_next(p.now, counted, &[window_s, baseline_s]),
    )
}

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

    /// Each repository's landings from the lifecycle's own landing record, with the unheld work waiting on it.
    fn flow_velocity(
        &self,
        live: &[spira_store::lc_state::Row],
        p: &Params,
    ) -> Result<(Vec<RepoVelocity>, Option<u64>), String> {
        let baseline_s = (p.baseline_hours * 3600.0) as u64;
        let baseline_start = p.now.saturating_sub(baseline_s);
        let answer = self.lc_json(&[
            "dwell",
            "--window",
            &baseline_s.to_string(),
            "--landed-after",
            &baseline_start.to_string(),
        ])?;
        if answer["complete"].as_bool() != Some(true) {
            return Err(format!(
                "lifecycle landing index reaches only {}, not {baseline_start}",
                answer["horizon"]
            ));
        }
        Ok(velocity_of_dwell(&answer, live, p))
    }

    pub fn flow_snapshot(&self, input: &str) -> Result<String, String> {
        use ::reconciler_flow::io as flow;
        let p: Params =
            serde_json::from_str(input).map_err(|e| format!("flow.watch params unparsed: {e}"))?;
        if self.run_dir.join("world.halted").exists() {
            return serde_json::to_string(&FlowSnapshot::halted(p.now)).map_err(|e| e.to_string());
        }
        let export = self.flow_export();
        let (velocity_floor, dwell_limit) = (self.velocity_floor, self.dwell_limit);
        let baseline = flow::backlog_baseline_in_process(&self.run_dir, p.now, p.baseline_hours);
        let live = self.flow_live(p.now);
        let (velocity, velocity_ages) = match live
            .as_ref()
            .map_err(String::clone)
            .and_then(|(rows, _)| self.flow_velocity(rows, &p))
        {
            Ok((repos, ages)) => (Ok(repos), ages),
            Err(e) => (Err(e), None),
        };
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
        let mut backlog_turns = None;
        if let Ok(count) = &backlog {
            let _ = flow::record_backlog_in_process(
                &self.run_dir,
                p.now,
                *count,
                (p.baseline_hours * 1800.0) as u64,
            );
            backlog_turns = flow::backlog_turns_at(&self.run_dir, p.now, p.baseline_hours, *count)
                .ok()
                .flatten();
        }
        let endpoint = self.metrics_endpoint.as_deref();
        let mut stage_ages = None;
        let stage = flow::stage_rows(endpoint)
            .inspect(|rows| {
                stage_ages = flow::stage_ages_next(
                    rows,
                    p.now,
                    p.window_hours,
                    p.baseline_hours,
                    p.rework_window_hours,
                )
            })
            .map(|rows| Stage {
                dwell: flow::dwell_metrics(&rows, p.now, p.window_hours, p.baseline_hours),
                round_health: flow::round_health_metrics(
                    &rows,
                    p.now,
                    p.window_hours,
                    p.baseline_hours,
                ),
                rework: flow::rework_metrics(&rows, p.now, p.rework_window_hours),
                regression: flow::dwell_regression_metrics(
                    &rows,
                    p.now,
                    p.window_hours,
                    p.baseline_hours,
                ),
            });
        let cadence =
            spira_config::process::cfg(task_kernel::world::SLOTS_CADENCE_KEY).and_then(|v| {
                v.parse::<u64>()
                    .map_err(|e| format!("the slots sampling cadence: {e}"))
            });
        let slots_settle = cadence
            .as_ref()
            .ok()
            .and_then(|c| flow::slots_settle_at(&self.run_dir, p.now, *c));
        let slots = cadence
            .and_then(|c| flow::slots_samples_in_process(&self.run_dir, p.now, c))
            .map(|(prev, cur)| (Slots::from(prev), Slots::from(cur)));
        let next_change = [
            velocity_ages,
            backlog_turns,
            hold_falls_due,
            stage_ages,
            slots_settle,
        ]
        .into_iter()
        .flatten()
        .min();
        serde_json::to_string(&FlowSnapshot {
            now: p.now,
            halted: false,
            export,
            velocity_floor,
            dwell_limit,
            backlog,
            baseline,
            velocity,
            stage,
            slots,
            next_change,
        })
        .map_err(|e| e.to_string())
    }

    /// Records each verdict as a `reconciler-status` row; a row the store refuses is dropped, as the pass always did.
    pub fn flow_status(&self, input: &str) -> Result<String, String> {
        let s: Statuses = serde_json::from_str(input)
            .map_err(|e| format!("flow.watch statuses unparsed: {e}"))?;
        let store = tsd::store::Pusher::new(self.metrics_endpoint.clone());
        for row in &s.rows {
            reconciler_engine::io::push(&store, reconciler_engine::io::STATUS_FAMILY, &s.ts, row);
        }
        Ok(format!("{} rows", s.rows.len()))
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

    const NOW: u64 = 1_796_798_000;

    fn params() -> Params {
        Params {
            now: NOW,
            window_hours: 0.5,
            baseline_hours: 24.0,
            rework_window_hours: 1.0,
        }
    }

    fn waiting_rows() -> Vec<spira_store::lc_state::Row> {
        let rows: Vec<Value> = (0..12)
            .map(|i| serde_json::json!({"bead_id": format!("sp-w{i}"), "state": "SUBMITTED"}))
            .collect();
        spira_store::lc_state::parse_rows(&Value::Array(rows).to_string()).unwrap()
    }

    fn dwell_answer(landed_at: &[u64]) -> Value {
        let beads: Vec<Value> = (0..12)
            .map(|i| serde_json::json!({"id": format!("sp-w{i}"), "repo": "spira"}))
            .collect();
        let landed: Vec<Value> = landed_at
            .iter()
            .map(|at| serde_json::json!({"at": at, "commit": ""}))
            .collect();
        serde_json::json!({"complete": true, "beads": beads, "landed_after": {"spira": landed}})
    }

    /// The `flow:velocity:queue` status row the decider judges for a `dwell` answer.
    fn velocity_status(answer: &Value) -> Value {
        let (repos, _) = velocity_of_dwell(answer, &waiting_rows(), &params());
        let mut snap = FlowSnapshot::halted(NOW);
        snap.velocity_floor = Some(1.0);
        snap.velocity = Ok(repos);
        let cfg = deciders::flow_watch::Config {
            look_gap_ms: 0,
            window_hours: 0.5,
            baseline_hours: 24.0,
            grace_secs: 0,
            unobservable_grace_secs: 0,
            rework_window_hours: 1.0,
            shadow_kinds: vec![],
        };
        let pass = deciders::flow_watch::judge(&cfg, NOW, &Default::default(), &snap, None, None);
        pass.statuses
            .into_iter()
            .find(|r| r["key"] == "flow:velocity:queue")
            .expect("the velocity invariant is judged")
    }

    #[test_id(txsj7br)]
    #[test]
    fn six_arrivals_in_landed_inside_the_window_send_no_velocity_note() {
        let at = NOW - 600;
        let row = velocity_status(&dwell_answer(&[at, at, at, at + 1, at + 1, at + 1]));
        assert_eq!(row["status"], "satisfied", "{row}");
    }

    #[test_id(ttsr81w)]
    #[test]
    fn no_arrival_in_the_window_with_work_waiting_still_reports_the_gap_and_its_note() {
        let row = velocity_status(&dwell_answer(&[NOW - 7_200]));
        assert_eq!(row["status"], "gap", "{row}");
        assert_eq!(
            row["observed"], "spira: 0 landed since 2026-12-09T06:03:20Z (0.00/h) with 12 waiting",
            "{row}"
        );
    }
}
