use crate::bead_sweep::{self, Bead, Files, Repair, Repaired, Reservation, Stop};
use crate::world::Watched;
use serde_json::Value;
use spira_config::nonwork::{is_open, status_args, status_of, Kind, Which};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;
use task_kernel::world::{lc_call, map_rows, strings};

/// A live content bead as the sweep is given it. A bead the sweep reads as rowless is an ask or
/// work bead with no lifecycle row, so its bd status is read through the non-work scope.
fn sweep_bead(b: &Value) -> Option<Bead> {
    Some(Bead {
        id: b["id"].as_str()?.to_string(),
        labels: strings(&b["labels"]),
        issue_type: b["issue_type"].as_str().map(str::to_string),
        open: is_open(Kind::Ask, status_of(Kind::Ask, b)),
        priority: b["priority"].as_i64().unwrap_or(2),
        title: b["title"].as_str().unwrap_or("").to_string(),
    })
}

/// The live content beads `content list` printed.
pub fn live_beads(printed: &str) -> Result<Vec<Bead>, String> {
    let list: Value =
        serde_json::from_str(printed.trim()).map_err(|e| format!("content unparsed: {e}"))?;
    Ok(list
        .as_array()
        .ok_or("content is not an array")?
        .iter()
        .filter_map(sweep_bead)
        .collect())
}

impl Watched<'_> {
    /// What the sweep decides from that the store's lifecycle reads do not hold: the live content
    /// beads, and what lies in files (scoped stops and reservations, each repository's open
    /// integrations, and the repositories that land by pull request).
    pub fn sweep_files(&self) -> Result<String, String> {
        let content = self.content()?;
        let (stops, reserved) = self.scoped_stops();
        let pr_repos = fs::read_to_string(&self.repo_map)
            .map(|t| map_rows(&t))
            .unwrap_or_default()
            .into_iter()
            .filter(|r| r.land == "pr")
            .map(|r| r.name)
            .collect();
        serde_json::to_string(&Files {
            content,
            stops,
            reserved,
            carried: self.integrations(),
            pr_repos,
        })
        .map_err(|e| e.to_string())
    }

    /// The store's part of the sweep, read again by the repair: the live rows and beads, and the
    /// terminal rows of the beads they name without a live row.
    fn store_snapshot(&self) -> Result<bead_sweep::Snapshot, String> {
        let rows = self.lc_named(&["list", "--state", bead_sweep::SWEPT_STATES])?;
        let content = self.content()?;
        let rows = bead_sweep::store_part(&self.ask_label, &rows, &content)?;
        let ids: Vec<String> = bead_sweep::unrowed(&rows, &content).into_iter().collect();
        let mut terminal = Vec::new();
        for chunk in ids.chunks(100) {
            let out = lc_call(&self.lc_socket, &["list", "--ids", &chunk.join(",")])
                .map_err(|e| e.to_string())?; // BDQ_READ_CONSIDERED="LcClient is the spira-lc door; no bdq"
            terminal.extend(bead_sweep::terminal_of(&out)?);
        }
        Ok(bead_sweep::Snapshot {
            rows,
            content,
            terminal,
            ..Default::default()
        })
    }

    fn content(&self) -> Result<Vec<Bead>, String> {
        let [flag, filter] = status_args(Kind::Ask, Which::Live);
        live_beads(&self.lc_named(&["content", "list", &flag, &filter, "--json", "--limit", "0"])?)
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
        let snap = self.store_snapshot()?;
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
