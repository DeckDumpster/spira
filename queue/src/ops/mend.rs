//! `queue round mended|return|environment|flaky|unsure|unreached|triage-ended <batch> <failure>`: a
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

/// Repo-relative list of gate and fence paths whose mend is reported.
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
            || read_text(w, &hand.evidence)
                .unwrap_or_default()
                .trim()
                .is_empty()
            || diagnosis.is_empty())
    {
        w.err(format!(
            "queue {label}: --by needs --reason, --evidence and --evidence-tip, as a resubmit does"
        ));
        return USAGE;
    }
    let merge_of = mending::merge_member(suite);
    if merge_of.is_some() && matches!(outcome, "environment" | "flaky" | "unreached") {
        w.err(format!(
            "queue {label}: {suite} is a member's merge conflict, which is neither environment, flaky nor unreached: mend it, return it, or say unsure"
        ));
        return USAGE;
    }
    let by = if hand_by.is_empty() {
        actor(w)
    } else {
        hand_by.clone()
    };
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
                send(
                    serde_json::json!({"Return": {"at": now(), "diagnosis": diagnosis, "members": named}}),
                ),
                "returned",
            )
        }
        "environment" | "flaky" | "unsure" | "unreached" => {
            write_diagnosis();
            stamp_triage(&send, now());
            let (name, did) = match outcome {
                "environment" => ("Environment", "recorded as the environment"),
                "flaky" => ("Flaky", "recorded as flaky"),
                "unreached" => ("Unreached", "recorded as unreached"),
                _ => ("Unsure", "recorded as unsure"),
            };
            let r = send(serde_json::json!({ name: {"at": now()} }));
            report(r, did)
        }
        _ => {
            let hand_fix = (!hand_by.is_empty()).then(|| mending::HandFix {
                reason: diagnosis.to_string(),
                evidence: read_text(w, &hand.evidence)
                    .unwrap_or_default()
                    .trim()
                    .to_string(),
                evidence_tip: hand.evidence_tip.clone(),
            });
            let spec = super::round::spec_file(&super::round::rounds_dir(&c), batch, 0, suite);
            let other = merged_side(&spec);
            let rc = mended(
                w,
                &label,
                &path,
                &kv,
                batch,
                pass,
                suite,
                tips,
                checked,
                diagnosis,
                &by,
                hand_fix,
                other.as_ref().map(String::as_str).map_err(String::as_str),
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
    diagnosis: &str,
    by: &str,
    hand: Option<mending::HandFix>,
    other: Result<&str, &str>,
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
                return giveup(&format!(
                    "{suite} is {id}'s merge conflict; a mend of it moves {id} alone, not {bead}"
                ));
            }
            let sides = QueueSides { w, repo: path };
            if mending::Sides::merge_parent(&sides, tip).is_none() {
                let merges: Result<Vec<Vec<String>>, String> = w
                    .git
                    .log_range(path, &format!("{current}..{tip}"))
                    .map(|log| {
                        log.into_iter()
                            .filter(|c| c.parents.len() > 1)
                            .map(|c| [vec![c.sha], c.parents].concat())
                            .collect()
                    });
                w.err(format!(
                    "queue {label}: {}",
                    mending::not_a_merge(
                        bead,
                        &current,
                        tip,
                        other,
                        merges.as_deref().map_err(String::as_str)
                    )
                ));
                return FAIL;
            }
            if let Err(why) = mending::resolution_refusal(&sides, &current, tip) {
                return giveup(&why);
            }
            match mending::resolution_edits(&sides, &current, tip) {
                Ok(edits) => {
                    for c in edits {
                        let e = changes.entry(c.path).or_default();
                        e.0 += c.added;
                        e.1 += c.deleted;
                    }
                }
                Err(e) => {
                    w.err(format!(
                        "queue {label}: cannot read {bead}'s resolution {tip}: {e}"
                    ));
                    return FAIL;
                }
            }
            moves.push(format!("{bead}:{current}:{tip}"));
            continue;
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
                w.git
                    .grep_files(path, tip, name, SUITE_GLOB)
                    .unwrap_or_default()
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
    let Some(fences) = w.git.file_at(path, &base, mending::FENCE_LIST) else {
        w.err(format!("queue {label}: {} is not at the round's base — a mend cannot be assessed without the fence list, refused", mending::FENCE_LIST));
        return FAIL;
    };
    let fences = mending::fence_list(&fences);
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
        hand,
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

/// The commit a merge row's spec names as the other side.
fn merged_side(spec: &Path) -> Result<String, String> {
    let text = std::fs::read_to_string(spec).map_err(|e| format!("{}: {e}", spec.display()))?;
    let json: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| format!("{}: {e}", spec.display()))?;
    json["merge"]["onto"]
        .as_str()
        .map(String::from)
        .ok_or_else(|| format!("{}: no merge.onto", spec.display()))
}

struct QueueSides<'a, 'w> {
    w: &'a World<'w>,
    repo: &'a Path,
}

impl mending::Sides for QueueSides<'_, '_> {
    fn merge_parent(&self, tip: &str) -> Option<String> {
        self.w.git.rev_parse(self.repo, &format!("{tip}^2"))
    }
    fn fork(&self, a: &str, b: &str) -> Option<String> {
        self.w.git.merge_base(self.repo, a, b)
    }
    fn changed(&self, from: &str, to: &str) -> Result<Vec<String>, String> {
        self.w
            .git
            .numstat(self.repo, from, to)
            .map(|s| s.into_iter().map(|(p, _, _)| p).collect())
    }
    fn text(&self, rev: &str, path: &str) -> String {
        self.w.git.file_at(self.repo, rev, path).unwrap_or_default()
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
