//! `queue round mended|return|environment|flaky|unsure|triage-ended|await-ask <batch> <failure>`: a
//! mender's outcome for one failed suite. The verbs only record; the batcher decides the next
//! pass from the recorded outcomes. Everything that bounds a mender (deadline, caps, the
//! escalation check, one writer per branch) is enforced by spira-lc, not here.

use std::collections::BTreeMap;
use std::path::Path;

use lifecycle::mending::{self, FileChange, MendFacts};

use super::round::load_failed_batch;
use super::{
    actor, czar_ok, idents, read_text, repo_path, require_lc, resolve, World, FAIL, OK, USAGE,
};
use crate::cli::Text;
use crate::model::Member;

/// Repo-relative list of gate and fence paths a mend may touch only with an ask attached.
const FENCE_LIST: &str = "spira/mend-fences";
const SUITE_GLOB: &str = "**/test-*.sh";

/// `--by`, `--evidence` and `--evidence-tip` of `round mended`: the person who put the tip on the
/// branch, answering for it the way a resubmit does.
pub struct HandArgs {
    pub by: String,
    pub evidence: Text,
    pub evidence_tip: String,
}

#[allow(clippy::too_many_arguments)]
pub fn run(
    w: &World,
    outcome: &str,
    batch: &str,
    suite: &str,
    repo: Option<&str>,
    tips: &str,
    checked: &str,
    ask: Option<&str>,
    reason: &Text,
    members: &Text,
    hand: HandArgs,
) -> i32 {
    let label = format!("round {outcome}");
    if !czar_ok(w) {
        return FAIL;
    }
    let Ok(c) = resolve(w, &label, repo) else {
        return FAIL;
    };
    let Ok(path) = repo_path(w, &label, &c) else {
        return FAIL;
    };
    if idents(w, &label, &[("batch id", batch), ("suite", suite)]).is_err()
        || require_lc(w, &label).is_err()
    {
        return FAIL;
    }
    let Ok(kv) = load_failed_batch(w, &label, &c, batch) else {
        return FAIL;
    };
    let Some((pass, _)) = w.lc.batch_pass(batch) else {
        w.err(format!(
            "queue {label}: spira-lc cannot say which pass {batch} is on"
        ));
        return FAIL;
    };
    let text = read_text(w, reason).unwrap_or_default();
    let diagnosis = text.trim();
    let hand_by = hand.by.trim().to_string();
    if !hand_by.is_empty() && !(outcome == "mended" && mending::may_settle_unpicked(&hand_by)) {
        w.err(format!(
            "queue {label}: --by is for a hand-built `round mended` and names concierge or operator"
        ));
        return USAGE;
    }
    if !hand_by.is_empty()
        && (hand.evidence_tip.trim().is_empty()
            || read_text(w, &hand.evidence).unwrap_or_default().trim().is_empty()
            || diagnosis.is_empty())
    {
        w.err(format!(
            "queue {label}: --by needs --reason, --evidence and --evidence-tip, as a resubmit does"
        ));
        return USAGE;
    }
    let merge_of = mending::merge_member(suite);
    if merge_of.is_some() && matches!(outcome, "environment" | "flaky") {
        w.err(format!(
            "queue {label}: {suite} is a member's merge conflict, which is neither environment nor flaky: mend it, return it, or say unsure"
        ));
        return USAGE;
    }
    let by = if hand_by.is_empty() { actor(w) } else { hand_by.clone() };
    let send = |kind: serde_json::Value| {
        w.lc.mending_event(batch, pass, suite, &kind.to_string(), &by)
    };
    let report = |r: Result<(), (i32, String)>, did: &str| match r {
        Ok(()) => {
            w.out(format!(
                "queue {label}: {did} for {suite} in pass {pass} of {batch}"
            ));
            OK
        }
        Err((rc, out)) => {
            w.err(format!(
                "queue {label}: spira-lc refused for {suite} (rc={rc}): {out}"
            ));
            FAIL
        }
    };
    let now = || w.clock.now() as i64;
    let write_diagnosis = || {
        if !diagnosis.is_empty() {
            let _ = send(serde_json::json!({"Diagnosis": {"text": diagnosis}}));
        }
    };
    match outcome {
        "triage-ended" => report(
            send(serde_json::json!({"TriageEnded": {"at": now()}})),
            "triage ended",
        ),
        "await-ask" => {
            let Some(a) = ask else {
                w.err(format!(
                    "queue {label}: --ask <id> is required: the open ask the mend waits on"
                ));
                return USAGE;
            };
            if idents(w, &label, &[("ask id", a)]).is_err() {
                return FAIL;
            }
            report(
                send(serde_json::json!({"Await": {"ask": a}})),
                "awaiting its ask",
            )
        }
        "return" => {
            if diagnosis.is_empty() {
                w.err(format!(
                    "queue {label}: --reason is required: a return carries its diagnosis"
                ));
                return USAGE;
            }
            let named: Vec<String> = match merge_of {
                Some(id) => vec![id.to_string()],
                None => read_text(w, members)
                    .unwrap_or_default()
                    .split(',')
                    .map(|m| m.trim().to_string())
                    .filter(|m| !m.is_empty())
                    .collect(),
            };
            let round: Vec<String> = kv.members().into_iter().map(|m| m.id).collect();
            let strangers: Vec<&String> = named.iter().filter(|m| !round.contains(m)).collect();
            if named.is_empty() || !strangers.is_empty() {
                w.err(format!(
                    "queue {label}: --members <id,...> must name the member(s) the return sends back, each one of round {batch}: {}",
                    round.join(", ")
                ));
                return USAGE;
            }
            stamp_triage(&send, now());
            report(
                send(serde_json::json!({"Return": {"at": now(), "diagnosis": diagnosis, "members": named}})),
                "returned",
            )
        }
        "environment" | "flaky" | "unsure" => {
            write_diagnosis();
            stamp_triage(&send, now());
            let (name, did) = match outcome {
                "environment" => ("Environment", "recorded as the environment"),
                "flaky" => ("Flaky", "recorded as flaky"),
                _ => ("Unsure", "recorded as unsure"),
            };
            let r = send(serde_json::json!({ name: {"at": now()} }));
            report(r, did)
        }
        _ => {
            let hand_fix = (!hand_by.is_empty()).then(|| mending::HandFix {
                reason: diagnosis.to_string(),
                evidence: read_text(w, &hand.evidence).unwrap_or_default().trim().to_string(),
                evidence_tip: hand.evidence_tip.clone(),
            });
            let rc = mended(
                w, &label, &path, &kv, batch, pass, suite, tips, checked, ask, diagnosis, &by,
                hand_fix,
            );
            if rc == OK && !hand_by.is_empty() {
                super::round::retire_failure_mender(
                    w,
                    &c,
                    batch,
                    pass,
                    suite,
                    &format!("{suite} of {batch} was mended by hand ({hand_by}); the failure this mender bead was filed for is settled."),
                );
            }
            rc
        }
    }
}

fn stamp_triage(send: &dyn Fn(serde_json::Value) -> Result<(), (i32, String)>, at: i64) {
    let _ = send(serde_json::json!({"TriageEnded": {"at": at}}));
}

#[allow(clippy::too_many_arguments)]
fn mended(
    w: &World,
    label: &str,
    path: &Path,
    kv: &crate::records::Kv,
    batch: &str,
    pass: u32,
    suite: &str,
    tips: &str,
    checked: &str,
    ask: Option<&str>,
    diagnosis: &str,
    by: &str,
    hand: Option<mending::HandFix>,
) -> i32 {
    let wanted: Vec<(String, String)> = tips
        .split(',')
        .filter(|t| !t.is_empty())
        .filter_map(|t| {
            t.split_once(':')
                .map(|(b, tip)| (b.to_string(), tip.to_string()))
        })
        .collect();
    if wanted.is_empty() {
        w.err(format!(
            "queue {label}: --tips <bead:tip,...> is required: the mended tips"
        ));
        return USAGE;
    }
    if wanted
        .iter()
        .try_for_each(|(b, t)| idents(w, label, &[("bead id", b), ("tip", t)]))
        .is_err()
    {
        return FAIL;
    }
    if let Some(a) = ask {
        if idents(w, label, &[("ask id", a)]).is_err() {
            return FAIL;
        }
    }
    let members: Vec<Member> = kv.members();
    let base = kv.get("base").unwrap_or("").to_string();
    let beads: Vec<String> = wanted.iter().map(|(b, _)| b.clone()).collect();
    let recorded: BTreeMap<String, String> = match w.lc.mend_tips(batch, &beads) {
        Ok(t) => t,
        Err(e) => {
            w.err(format!(
                "queue {label}: cannot read the recorded mends: {e}"
            ));
            return FAIL;
        }
    };
    let giveup = |why: &str| {
        let _ = w.lc.mending_event(
            batch,
            pass,
            suite,
            &serde_json::json!({"Return": {"at": 0, "diagnosis": why, "members": []}}).to_string(),
            by,
        );
        w.err(format!(
            "queue {label}: {why} — the failure is returned with that diagnosis"
        ));
        FAIL
    };

    let mut moves = Vec::new();
    let mut changes: BTreeMap<String, (u32, u32)> = BTreeMap::new();
    let mut required: Vec<String> = Vec::new();
    for (bead, tip) in &wanted {
        let Some(m) = members.iter().find(|m| m.id == *bead) else {
            w.err(format!(
                "queue {label}: {bead} is not a member of round {batch}"
            ));
            return FAIL;
        };
        if !w.git.commit_exists(path, tip) {
            w.err(format!(
                "queue {label}: {tip} is not a commit in {}",
                path.display()
            ));
            return FAIL;
        }
        let current = recorded.get(bead).cloned().unwrap_or_else(|| m.tip.clone());
        if current == *tip {
            w.err(format!(
                "queue {label}: {bead} at {tip} is not changed by this mend"
            ));
            return FAIL;
        }
        if !w.git.is_ancestor(path, &current, tip) {
            return giveup(&format!("fix no longer applies: {tip} for {bead} is not built on the branch's current tip {current}"));
        }
        let stat = match w.git.numstat(path, &current, tip) {
            Ok(s) => s,
            Err(e) => {
                w.err(format!(
                    "queue {label}: cannot diff {bead} {current}..{tip}: {e}"
                ));
                return FAIL;
            }
        };
        if let Some(id) = mending::merge_member(suite) {
            if id != bead {
                return giveup(&format!("{suite} is {id}'s merge conflict; a mend of it moves {id} alone, not {bead}"));
            }
            match resolution_refusal(w, path, &current, tip) {
                Ok(()) => {
                    moves.push(format!("{bead}:{current}:{tip}"));
                    continue;
                }
                Err(why) => return giveup(&why),
            }
        }
        let paths: Vec<String> = stat.iter().map(|(p, _, _)| p.clone()).collect();
        for (p, a, d) in stat {
            let e = changes.entry(p).or_default();
            e.0 += a;
            e.1 += d;
        }
        required.extend(mending::required_checks(
            &paths,
            |p| crate_dir(w, path, tip, p),
            |p| {
                let name = p.rsplit('/').next().unwrap_or(p);
                w.git.grep_files(path, tip, name, SUITE_GLOB).unwrap_or_default()
            },
        ));
        moves.push(format!("{bead}:{current}:{tip}"));
    }
    required.sort();
    required.dedup();

    let mut member_files: Vec<String> = Vec::new();
    for m in &members {
        match w.git.numstat(path, &base, &m.tip) {
            Ok(s) => member_files.extend(s.into_iter().map(|(p, _, _)| p)),
            Err(e) => {
                w.err(format!(
                    "queue {label}: cannot diff the member {} against the base: {e}",
                    m.id
                ));
                return FAIL;
            }
        }
    }
    let Some(fences) = w.git.file_at(path, &base, FENCE_LIST) else {
        w.err(format!("queue {label}: {FENCE_LIST} is not at the round's base — a mend cannot be assessed without the fence list, refused"));
        return FAIL;
    };
    let fences: Vec<String> = fences
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(String::from)
        .collect();
    let facts = MendFacts {
        changes: changes
            .into_iter()
            .map(|(path, (added, deleted))| FileChange {
                path,
                added,
                deleted,
            })
            .collect(),
        member_files,
        required_checks: required,
        checked: checked
            .split(',')
            .filter(|c| !c.is_empty())
            .map(String::from)
            .collect(),
        ask: ask.map(String::from),
        hand,
        dropped: vec![],
    };
    if !diagnosis.is_empty() {
        let _ = w.lc.mending_event(
            batch,
            pass,
            suite,
            &serde_json::json!({"Diagnosis": {"text": diagnosis}}).to_string(),
            by,
        );
    }
    let _ = w.lc.mending_event(
        batch,
        pass,
        suite,
        &serde_json::json!({"TriageEnded": {"at": w.clock.now() as i64}}).to_string(),
        by,
    );
    let facts_json = serde_json::to_string(&facts).unwrap_or_default();
    let fences_json = serde_json::to_string(&fences).unwrap_or_default();
    match w.lc.mend(
        batch,
        pass,
        suite,
        &moves.join(","),
        &facts_json,
        &fences_json,
        by,
    ) {
        Ok(()) => {
            w.out(format!(
                "queue {label}: mended {suite} in pass {pass} of {batch}: {}",
                moves.join(" ")
            ));
            OK
        }
        Err((rc, out)) => {
            if out.contains("MendCap") {
                escalate_cap(w, batch, suite, &out);
            }
            w.err(format!(
                "queue {label}: spira-lc refused the mend (rc={rc}): {out}"
            ));
            FAIL
        }
    }
}

/// Why a merge resolution at `tip` is not taken: not a merge of the other side into the member's
/// tip, or it drops a line one side added to a file both changed. The other side's own diff is
/// not the mender's to vet, so no fence or check judges a merge row (the round's suite does).
fn resolution_refusal(w: &World, repo: &Path, member: &str, tip: &str) -> Result<(), String> {
    let Some(onto) = w.git.rev_parse(repo, &format!("{tip}^2")) else {
        return Err(format!("{tip} is not a merge commit: resolve as a merge on the member's tip with the other side as second parent"));
    };
    let Some(fork) = w.git.merge_base(repo, member, &onto) else {
        return Err(format!("{member} and {onto} share no history: nothing to resolve"));
    };
    let names = |to: &str| -> Result<Vec<String>, String> {
        w.git.numstat(repo, &fork, to).map(|s| s.into_iter().map(|(p, _, _)| p).collect())
    };
    let theirs = names(&onto)?;
    let shared: Vec<String> = names(member)?.into_iter().filter(|p| theirs.contains(p)).collect();
    let text = |rev: &str, p: &str| w.git.file_at(repo, rev, p).unwrap_or_default();
    let texts: Vec<[String; 4]> = shared.iter().map(|p| [text(&fork, p), text(member, p), text(&onto, p), text(tip, p)]).collect();
    let files: Vec<mending::Resolved> = shared
        .iter()
        .zip(&texts)
        .map(|(path, [base, member, onto, result])| mending::Resolved { path, base, member, onto, result })
        .collect();
    match mending::resolution_drops(&files).first() {
        Some(drop) => Err(drop.clone()),
        None => Ok(()),
    }
}

/// The crate directory a file belongs to: the nearest ancestor holding a Cargo.toml at `rev`.
fn crate_dir(w: &World, repo: &Path, rev: &str, file: &str) -> Option<String> {
    let mut dir = file.rsplit_once('/')?.0;
    loop {
        if w.git.path_exists(repo, rev, &format!("{dir}/Cargo.toml")) {
            return Some(dir.to_string());
        }
        dir = dir.rsplit_once('/')?.0;
    }
}

/// A bead that fails a third time is returned with its diagnoses and one ask. The machine
/// returns the failure once, so this is sent once.
fn escalate_cap(w: &World, batch: &str, suite: &str, detail: &str) {
    let body = format!(
        "{suite} failed in round {batch} for a bead the mender cap already covers.\n\n{detail}\n\n\
         The failure was returned with the diagnoses so far and the bead leaves the round.\n\
         Default: leave it returned; a builder takes it with those diagnoses.\n"
    );
    w.scripts
        .mail_operator(&format!("A bead hit the mend cap in round {batch}"), &body);
}
