//! `bead-sweep.observe` and `bead-sweep.repair`: what lies in files the sweep decides from
//! (scoped stops and reservations, each repository's open integrations, the repositories that land
//! by pull request), and the repair of the rowless beads and unwritten claims it asks for.

use deciders::bead_sweep::{self, Bead, Files, Repair, Repaired, Reservation, StackWait, Stop};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::ops::Deref;
use std::path::PathBuf;
use task_kernel::world::{lc_call, map_rows, World};

/// The world a sweep read is asked through.
pub struct Sweep<'a>(pub &'a World);

impl Deref for Sweep<'_> {
    type Target = World;

    fn deref(&self) -> &World {
        self.0
    }
}

impl Sweep<'_> {
    fn lc(&self, argv: &[&str]) -> Option<String> {
        lc_call(&self.lc_socket, argv).ok()
    }

    /// What the sweep decides from that no declared read holds: what lies in files (scoped stops
    /// and reservations, each repository's open integrations, and the repositories that land by
    /// pull request).
    pub fn sweep_files(&self) -> Result<String, String> {
        let (stops, reserved) = self.scoped_stops();
        let pr_repos = fs::read_to_string(&self.repo_map)
            .map(|t| map_rows(&t))
            .unwrap_or_default()
            .into_iter()
            .filter(|r| r.land == "pr")
            .map(|r| r.name)
            .collect();
        serde_json::to_string(&Files {
            concierge: crate::concierge_mail::looked(&self.lc_socket, &self.mail),
            stops,
            reserved,
            carried: self.integrations(),
            pr_repos,
            waits: spira_config::stack_conflict::waits(&self.run_dir)
                .into_iter()
                .map(|w| StackWait {
                    text: w.describe(),
                    parties: w.parties,
                })
                .collect(),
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
        let argv = bead_sweep::content_argv();
        bead_sweep::live_beads(
            &self.lc_named(&argv.iter().map(String::as_str).collect::<Vec<_>>())?,
        )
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tx01iv4)]
    #[test]
    fn the_deciders_copies_answer_as_the_crates_they_were_taken_from() {
        let holds = vec!["manual".to_string()];
        for reason in [
            "review-by:2026-12-31 look again",
            "review-by:2026-02-29 not a day",
            "review-by:2026-12-31T24:00:00Z no",
            "review-by:tomorrow",
            "plain words",
        ] {
            for raised in [None, Some("review-by:2027-01-01 raised")] {
                assert_eq!(
                    bead_sweep::hold_review_of(&holds, reason, raised),
                    bead::hold_review::hold_review_of(&holds, reason, raised),
                    "{reason}"
                );
            }
        }
        let rows = r#"[{"bead_id":"a","state":"LANDED"},{"bead_id":"b","state":"SUPERSEDED"},
            {"bead_id":"c","state":"DROPPED"},{"bead_id":"d","state":"DONE"},
            {"bead_id":"e","state":"READY"}]"#;
        let ours: Vec<String> = bead_sweep::terminal_of(rows)
            .unwrap()
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        let theirs: Vec<&str> = ["a", "b", "c", "d", "e"]
            .into_iter()
            .zip(["LANDED", "SUPERSEDED", "DROPPED", "DONE", "READY"])
            .filter(|(_, state)| spira_store::lc_state::is_terminal(state))
            .map(|(id, _)| id)
            .collect();
        assert_eq!(ours, theirs);
        for (flag, set) in [("1", true), ("true", true), ("0", false), ("", false)] {
            let listed = format!(r#"[{{"bead_id":"x","express":{flag:?}}}]"#);
            let rows = bead_sweep::store_part("ask", &listed, &[]).unwrap();
            assert_eq!(rows[0].express, set, "{flag}");
            assert_eq!(
                spira_store::lc_state::express(Some(&serde_json::json!(flag))),
                Ok(set)
            );
        }
    }

    #[test_id(t2iwxfr)]
    #[test]
    fn a_live_beads_open_is_judged_by_the_non_work_scope_and_the_call_named_is_the_sentinels() {
        use spira_config::nonwork::{is_open, Kind};
        let printed = r#"[{"id":"a","status":"open","labels":["repo:x"]},
            {"id":"b","status":"in_progress"},{"id":"c","status":"blocked"}]"#;
        let beads = bead_sweep::live_beads(printed).unwrap();
        for (bead, status) in beads.iter().zip(["open", "in_progress", "blocked"]) {
            assert_eq!(bead.open, is_open(Kind::Ask, status), "{status}");
        }
        assert_eq!(
            bead_sweep::CALL,
            task_kernel::shape::SENTINEL_CALL_STREAM
                .strip_prefix("task.")
                .unwrap()
        );
    }
}
