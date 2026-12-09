use crate::bead_sweep::{self, Bead, Repair, Repaired, Reservation, Row, Stop};
use crate::world::Watched;
use bead::hold_review::manual_hold_of;
use serde_json::Value;
use spira_config::nonwork::{status_args, Kind, Which};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;
use task_kernel::world::{lc_call, map_rows, strings};

/// A JSON number, or a string of digits, as a float; anything else is zero.
fn as_num(v: &Value) -> f64 {
    v.as_f64()
        .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
        .unwrap_or(0.0)
}

fn sweep_row(r: &Value) -> Option<Row> {
    let since = [&r["since"], &r["updated_at"]]
        .into_iter()
        .map(as_num)
        .find(|n| *n != 0.0);
    Some(Row {
        id: r["bead_id"].as_str()?.to_string(),
        state: r["state"].as_str().unwrap_or("").to_string(),
        holds: strings(&r["holds"]),
        since,
        blocked_by: strings(&r["blocked_by"]),
        reason: r["reason"].as_str().unwrap_or("").to_string(),
        lease_until: as_num(&r["lease_until"]),
        holder: match &r["holder"] {
            Value::Null => None,
            Value::String(s) => Some(s.clone()),
            other => Some(other.to_string()),
        },
        hold_review: None,
        held_at: None,
        claim: r["claim_view"]["verdict"].as_str().map(str::to_string),
        claim_unset: r["claim"].is_null(),
        claim_why: claim_why(&r["claim_view"]),
        express: spira_store::lc_state::express(r.get("express")).unwrap_or(false),
    })
}

fn claim_why(view: &Value) -> Option<String> {
    let missing = strings(&view["missing"]);
    if missing.is_empty() {
        return view["error"].as_str().map(str::to_string);
    }
    Some(
        missing
            .iter()
            .map(|m| format!("no {m}"))
            .collect::<Vec<_>>()
            .join(", "),
    )
}

fn sweep_bead(b: &Value) -> Option<Bead> {
    Some(Bead {
        id: b["id"].as_str()?.to_string(),
        labels: strings(&b["labels"]),
        issue_type: b["issue_type"].as_str().map(str::to_string),
        status: b["status"].as_str().unwrap_or("").to_string(),
        priority: b["priority"].as_i64().unwrap_or(2),
        title: b["title"].as_str().unwrap_or("").to_string(),
    })
}

impl Watched<'_> {
    pub fn sweep_snapshot(&self) -> Result<String, String> {
        let list = |states: &str| self.lc_json(&["list", "--state", states]);
        let rows = list("READY,REWORK,SUBMITTED,CERTIFIED,WORKING,OPEN,IN_DELIVERY")?;
        let [flag, filter] = status_args(Kind::Ask, Which::Live);
        let content =
            self.lc_json(&["content", "list", &flag, &filter, "--json", "--limit", "0"])?;
        let beads: Vec<Bead> = content
            .as_array()
            .ok_or("content list is not an array")?
            .iter()
            .filter_map(sweep_bead)
            .collect();
        let labels_of: BTreeMap<&str, &Vec<String>> =
            beads.iter().map(|b| (b.id.as_str(), &b.labels)).collect();
        let mut rows_out: Vec<Row> = Vec::new();
        for raw in rows.as_array().ok_or("list is not an array")? {
            let Some(mut r) = sweep_row(raw) else {
                continue;
            };
            let ours = r.holds.iter().any(|h| h == "manual")
                && !r.holds.iter().any(|h| h == "poison" || h == "ask")
                && !labels_of
                    .get(r.id.as_str())
                    .is_some_and(|l| l.contains(&self.ask_label));
            if ours && bead_sweep::review(&r.reason).is_none() {
                let raise = manual_hold_of(raw).ok_or_else(|| format!("{}: held manual but its record has no manual_hold; the store has not applied the manual_hold migration", r.id))?;
                if let Some(at) = raise["at"].as_f64() {
                    r.held_at = Some(at);
                    r.hold_review = raise["detail"]
                        .as_str()
                        .filter(|d| bead_sweep::review(d).is_some())
                        .map(str::to_string);
                }
            }
            rows_out.push(r);
        }
        let rows = rows_out;
        let terminal = self.terminal_among(
            beads.iter().map(|b| b.id.as_str()).chain(
                rows.iter()
                    .flat_map(|r| r.blocked_by.iter().map(String::as_str)),
            ),
            &rows,
        )?;
        let (stops, reserved) = self.scoped_stops();
        let pr_repos = fs::read_to_string(&self.repo_map)
            .map(|t| map_rows(&t))
            .unwrap_or_default()
            .into_iter()
            .filter(|r| r.land == "pr")
            .map(|r| r.name)
            .collect();
        let snap = bead_sweep::Snapshot {
            rows,
            content: beads,
            terminal,
            stops,
            reserved,
            carried: self.integrations(),
            pr_repos,
        };
        serde_json::to_string(&snap).map_err(|e| e.to_string())
    }

    /// The terminal rows among the beads the sweep names that hold no live row. The projection holds
    /// live rows only, so these ask the store, by id, once.
    fn terminal_among<'a>(
        &self,
        named: impl Iterator<Item = &'a str>,
        live: &[Row],
    ) -> Result<Vec<(String, String)>, String> {
        let live: BTreeSet<&str> = live.iter().map(|r| r.id.as_str()).collect();
        let ids: BTreeSet<&str> = named.filter(|i| !live.contains(i)).collect();
        if ids.is_empty() {
            return Ok(vec![]);
        }
        let ids: Vec<&str> = ids.into_iter().collect();
        let mut terminal = Vec::new();
        for chunk in ids.chunks(100) {
            let out = lc_call(&self.lc_socket, &["list", "--ids", &chunk.join(",")])
                .map_err(|e| e.to_string())?; // BDQ_READ_CONSIDERED="LcClient is the spira-lc door; no bdq"
            let rows: Value =
                serde_json::from_str(&out).map_err(|e| format!("list unparsed: {e}"))?;
            terminal.extend(
                rows.as_array()
                    .ok_or("list is not an array")?
                    .iter()
                    .filter_map(|r| {
                        Some((
                            r["bead_id"].as_str()?.to_string(),
                            r["state"].as_str()?.to_string(),
                        ))
                    })
                    .filter(|(_, st)| spira_store::lc_state::is_terminal(st)),
            );
        }
        Ok(terminal)
    }

    fn scoped_stops(&self) -> (Vec<Stop>, Vec<Reservation>) {
        let dir = self.run_dir.join("scoped-stops");
        let mut files: Vec<PathBuf> = fs::read_dir(&dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "json"))
            .collect();
        files.sort();
        let (mut stops, mut reserved): (Vec<Stop>, Vec<Reservation>) = (vec![], vec![]);
        for f in files {
            let name = f.file_name().and_then(|n| n.to_str()).unwrap_or("");
            let Some(v) = fs::read_to_string(&f)
                .ok()
                .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            else {
                continue;
            };
            let text = |k: &str| v[k].as_str().unwrap_or("").to_string();
            let since = v["since"].as_f64().unwrap_or(0.0);
            if name.starts_with("repo-") {
                let lanes = v["lanes"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|l| l.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default();
                let s = Stop {
                    repo: text("repo"),
                    lanes,
                    owner: text("owner"),
                    until: text("until"),
                    since,
                };
                match stops.iter().position(|o| o.repo == s.repo) {
                    Some(i) => stops[i] = s,
                    None => stops.push(s),
                }
            } else if name.starts_with("reserve-") {
                let r = Reservation {
                    bead: text("bead"),
                    owner: text("owner"),
                    reason: text("reason"),
                    until: text("until"),
                    since,
                };
                match reserved.iter().position(|o| o.bead == r.bead) {
                    Some(i) => reserved[i] = r,
                    None => reserved.push(r),
                }
            }
        }
        (stops, reserved)
    }

    /// Each repo's open integrations: a record line is the integration's id then its members.
    fn integrations(&self) -> Vec<(String, Vec<String>)> {
        let mut dirs: Vec<PathBuf> = fs::read_dir(&self.queue_dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .collect();
        dirs.sort();
        let mut out: Vec<(String, Vec<String>)> = vec![];
        for d in dirs {
            for line in fs::read_to_string(d.join("integrations"))
                .unwrap_or_default()
                .lines()
            {
                let mut f = line.split_whitespace().map(str::to_string);
                let Some(id) = f.next() else { continue };
                let members: Vec<String> = f.collect();
                match out.iter().position(|(o, _)| *o == id) {
                    Some(i) => out[i].1 = members,
                    None => out.push((id, members)),
                }
            }
        }
        out
    }

    /// Mirrors the `blocks` edges the content bead carries into the lifecycle store; the edges, or why not all of them were.
    fn mirror_blocks(&self, id: &str) -> Result<Vec<String>, String> {
        let listed = lc_call(
            &self.lc_socket,
            &["content", "dep", "list", id, "--type", "blocks", "--json"],
        )
        .map_err(|e| format!("edges unreadable: {e}"))?;
        let targets = bead::parse_blocks_targets(&listed);
        for t in &targets {
            let argv = bead::lc::dep_argv("dep-add", id, t, Some("blocks"));
            lc_call(
                &self.lc_socket,
                &argv.iter().map(String::as_str).collect::<Vec<_>>(),
            )
            .map_err(|e| format!("edge {id} -> {t} not mirrored: {e}"))?;
        }
        Ok(targets)
    }

    /// Gives each rowless bead the row it lacks, OPEN, then its edges, then promotes it; `create-bead` ignores a bead that already has one.
    /// Nothing is created while `skew-check` refuses: after a restore bd can be hours behind the
    /// control plane, and its open beads may be ones the control plane already closed.
    pub fn sweep_repair(&self, input: &str) -> Result<String, String> {
        let Repair { ids: asked, claims } =
            serde_json::from_str(input).map_err(|e| e.to_string())?;
        if let Err(e) = lc_call(&self.lc_socket, &["skew-check"]) {
            eprintln!("bead-sweep: the rowless repair is refused: {e}");
            return serde_json::to_string(&Repaired::default()).map_err(|e| e.to_string());
        }
        let snap: bead_sweep::Snapshot =
            serde_json::from_str(&self.sweep_snapshot()?).map_err(|e| e.to_string())?;
        let todo: Vec<_> = bead_sweep::repairable(&self.ask_label, &snap)
            .into_iter()
            .filter(|r| asked.contains(&r.id))
            .collect();
        let has_row: BTreeSet<&str> = snap.rows.iter().map(|r| r.id.as_str()).collect();
        let mut edges = BTreeMap::new();
        let mut ids = vec![];
        for r in &todo {
            if !has_row.contains(r.id.as_str()) {
                let mut argv = vec!["create-bead", &r.id];
                if let Some(repo) = &r.repo {
                    argv.extend(["--repo", repo]);
                }
                if self.lc(&argv).is_none() {
                    continue;
                }
            }
            match self.mirror_blocks(&r.id) {
                Ok(mirrored) => {
                    if self.lc(&["promote-filed", &r.id]).is_some() {
                        edges.insert(r.id.clone(), mirrored);
                        ids.push(r.id.clone());
                    }
                }
                Err(e) => eprintln!(
                    "bead-sweep: {} keeps its OPEN row, its edges are retried next pass: {e}",
                    r.id
                ),
            }
        }
        let todo_claims: Vec<String> = bead_sweep::claim_unset(&snap)
            .into_iter()
            .filter(|id| claims.contains(id))
            .collect();
        let claimed = todo_claims
            .into_iter()
            .filter(|id| {
                match lc_call(
                    &self.lc_socket,
                    &["sync-claim-inputs", "--only-if-unset", id],
                ) {
                    Ok(out) => !out.contains(&format!("kept {id}:")),
                    Err(e) => {
                        eprintln!("bead-sweep: claim inputs of {id} not written: {e}");
                        false
                    }
                }
            })
            .collect();
        serde_json::to_string(&Repaired {
            ids,
            edges,
            claimed,
        })
        .map_err(|e| e.to_string())
    }
}
