//! The batcher's use of the `sift` screen. `sift_repo` screens the proto-round on its own pass;
//! `cut_pool` is all a cut does with it: take what already has a pass at its current tip, before the round is selected from it.

use std::collections::BTreeMap;

use batcher::core::Member;
use sift::{Acts, Candidate, FileStore, GitProbe};
use spira_config::process::cfg;

use crate::io::{self, Env, OpenBatch, Repo};

struct Live<'a> {
    env: &'a Env,
    sifted: BTreeMap<String, String>,
}

impl Acts for Live<'_> {
    fn note(&mut self, id: &str, text: &str) -> Result<(), String> {
        io::bead_note(self.env, id, text)
    }
    fn gate_red(&mut self, id: &str, tip: &str, reason: &str) -> Result<(), String> {
        let lc =
            |a: &[String]| io::lcq(self.env, &a.iter().map(String::as_str).collect::<Vec<_>>());
        if let Err(e) = spira_config::ejection::keep_sift(&lc, &self.env.run, id, reason) {
            eprintln!("batcher: sift: {id} send-back logs not kept: {e}");
        }
        io::lc_gate_red(self.env, id, tip, reason)
    }
    fn send_back(&mut self, id: &str, tip: &str, text: &str) -> Result<(), String> {
        io::lc_send_back(self.env, id, tip, text, "sift")
    }
    fn supersede(&mut self, id: &str, keeper: &str) -> Result<(), String> {
        io::lc_supersede(self.env, id, keeper)
    }
    fn pass(&mut self, id: &str, tip: &str) -> Result<(), String> {
        if self.sifted.get(id).map(String::as_str) == Some(tip) {
            return Ok(());
        }
        io::lc_sifted(self.env, id, tip)
    }
    fn tell(&mut self, msg: &str) {
        println!("batcher: {msg}");
    }
}

/// The members whose current tip carries a pass. A bead with none is not yet screened and waits
/// for the next cut.
pub fn cut_pool(pool: Vec<Member>, sifted: &BTreeMap<String, String>) -> Vec<Member> {
    pool.into_iter()
        .filter(|m| sifted.get(&m.id).map(String::as_str) == Some(m.tip.as_str()))
        .collect()
}

/// `cut_pool`, after screening on the spot the unscreened members that change a file a screened
/// member changes. `screen` takes their ids and returns the sifted tips as they stand after.
pub fn cut_pool_screening_latecomers(
    pool: Vec<Member>,
    sifted: BTreeMap<String, String>,
    changed: &BTreeMap<String, Vec<String>>,
    screen: impl FnOnce(&[String]) -> Result<BTreeMap<String, String>, String>,
) -> Result<Vec<Member>, String> {
    let late = batcher::core::same_file_latecomers(&pool, &sifted, changed);
    let sifted = if late.is_empty() {
        sifted
    } else {
        screen(&late)?
    };
    Ok(cut_pool(pool, &sifted))
}

/// Screens every SUBMITTED and CERTIFIED bead of `repo` (only those in `only`, when given),
/// recording a pass or sending the bead back.
pub fn sift_repo(
    env: &Env,
    repo: &Repo,
    open: Option<&OpenBatch>,
    only: Option<&[String]>,
) -> Result<sift::Outcome, String> {
    let pool = io::certified_pool(env, repo)?;
    if pool.is_empty() {
        return Ok(sift::Outcome::default());
    }
    io::fetch_base(repo).map_err(|e| format!("base not fetched ({e})"))?;
    let work = env.run.join("sift");
    let probe_env = env.clone();
    let probe = GitProbe {
        repo: repo.path.clone(),
        name: repo.name.clone(),
        registered: io::registry(env).names(),
        wiki: cfg("SPIRA_WIKI").unwrap_or_default(),
        identity_projects: cfg("SPIRA_IDENTITY_PROJECTS").unwrap_or_default(),
        base_ref: repo.base.clone(),
        work: work.clone(),
        state: Box::new(move |id| io::lc_state(&probe_env, id)),
        shown: Box::new({
            let env = env.clone();
            move |id| io::bd_show_text(&env, id)
        }),
    };
    let candidates: Vec<Candidate> = pool
        .iter()
        .filter(|m| only.is_none_or(|ids| ids.contains(&m.id)))
        .map(|m| Candidate {
            id: m.id.clone(),
            tip: m.tip.clone(),
        })
        .collect();
    let open_round: Vec<Candidate> = open
        .map(|o| {
            o.members
                .iter()
                .map(|(id, tip)| Candidate {
                    id: id.clone(),
                    tip: tip.clone(),
                })
                .collect()
        })
        .unwrap_or_default();
    let mut live = Live {
        env,
        sifted: io::sifted_tips(env)?,
    };
    let out = sift::screen(
        &probe,
        &FileStore::new(work),
        &mut live,
        &candidates,
        &open_round,
    );
    for e in &out.errors {
        eprintln!("batcher {}: {e}", repo.name);
    }
    Ok(out)
}

