//! The write-back complement to gh-intake's one-way ingest (`logic.rs`): the drain of pending
//! GitHub closeouts. The lifecycle store records a closeout when a `github:` bead reaches
//! LANDED, SUPERSEDED or DROPPED; [`drain`] settles each row by point reads of that bead and
//! removes the row, or leaves it for the next drain. It reads no bead list.
//!
//! This runs only from the credentialed side. No bead notes, bodies or internal judgement reach
//! the public tracker (law-beads-is-never-public): every string sent to GitHub below is built
//! from a commit sha/subject (already public) or a fixed sentence.

use crate::ports::{Bd, Closeouts, Gh, Git, LcBead, Lifecycle, Mail, Matched, Pending, Repo};
use lifecycle::provenance::{self, ExternalOutcome, Trail, TrailRow};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

pub struct Ctx {
    /// `$SPIRA_RUN` — the `gh-closed`, `gh-reported` and `gh-left-open` markers live under this.
    pub run: PathBuf,
    /// `SPIRA_SKULD_LABEL`: marks an intake request, which is not one of the items drafted from it.
    pub skuld_label: String,
}

pub struct Deps<'a> {
    pub bd: &'a dyn Bd,
    pub gh: &'a dyn Gh,
    pub git: &'a dyn Git,
    pub repo: &'a dyn Repo,
    pub mail: &'a dyn Mail,
    pub lc: &'a dyn Lifecycle,
    pub co: &'a dyn Closeouts,
}

mod run_state {
    use std::fs;
    use std::path::Path;

    /// `gh-reported/<id>`: a comment was posted on the issue (it may still be open).
    pub fn reported_exists(run: &Path, id: &str) -> bool {
        run.join("gh-reported").join(id).exists()
    }

    pub fn reported_write(run: &Path, id: &str) {
        let dir = run.join("gh-reported");
        let _ = fs::create_dir_all(&dir);
        let _ = fs::write(dir.join(id), b"");
    }

    /// `gh-left-open/<id>`: the bead has had its say; a later settlement closes the issue.
    pub fn left_open_exists(run: &Path, id: &str) -> bool {
        run.join("gh-left-open").join(id).exists()
    }

    pub fn left_open_write(run: &Path, id: &str) {
        let dir = run.join("gh-left-open");
        let _ = fs::create_dir_all(&dir);
        let _ = fs::write(dir.join(id), b"");
    }

    /// `gh-unmatched/<what>/<issue>`: what was last said of the issue's unmatched images.
    pub fn said_is(run: &Path, what: &str, issue: &str, said: &str) -> bool {
        std::fs::read_to_string(run.join("gh-unmatched").join(what).join(issue))
            .is_ok_and(|s| s == said)
    }

    pub fn said_write(run: &Path, what: &str, issue: &str, said: &str) {
        let dir = run.join("gh-unmatched").join(what);
        let _ = fs::create_dir_all(&dir);
        let _ = fs::write(dir.join(issue), said);
    }

    pub fn mark_exists(run: &Path, id: &str) -> bool {
        run.join("gh-closed").join(id).exists()
    }

    pub fn mark_write(run: &Path, id: &str) {
        let dir = run.join("gh-closed");
        let _ = fs::create_dir_all(&dir);
        let _ = fs::write(dir.join(id), b"");
    }
}

/// `github:<owner/repo>#<n>` -> (repo, issue number): the repo is everything before the first
/// `#`, the number everything after the last. `None` when the number is empty or not digits.
pub fn parse_gh_ref(ext_ref: &str) -> Option<(String, String)> {
    let rest = ext_ref.strip_prefix("github:").unwrap_or(ext_ref);
    let gh_repo = rest.split('#').next().unwrap_or("").to_string();
    let issue_n = rest.rsplit('#').next().unwrap_or("").to_string();
    if issue_n.is_empty() || !issue_n.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    Some((gh_repo, issue_n))
}

pub fn close_issue_subject(ext_ref: &str, id: &str) -> String {
    format!("Close GitHub issue {ext_ref} for bead {id}")
}

/// `"Fixed in <sha_short>[ (<subject>)]\n\nhttps://github.com/<gh_repo>/commit/<sha>"`.
pub fn comment_body(sha_short: &str, subject: &str, gh_repo: &str, sha: &str) -> String {
    let t = if subject.is_empty() {
        String::new()
    } else {
        format!(" ({subject})")
    };
    format!("Fixed in {sha_short}{t}\n\nhttps://github.com/{gh_repo}/commit/{sha}")
}

pub fn ask_unlanded_body(subj: &str, dflt: &str, id: &str, ext_ref: &str) -> String {
    format!(
        "## Question\n{subj}\n\n## Default\n{dflt}\n\n{id} reached a terminal state without a commit landing on the base branch, but it links to GitHub issue {ext_ref} which is still open.\n\nSuggested public reply: \"{dflt}\"\n\n## What was read\nlaw-closed-is-not-landed: nothing landed, so the issue is not fixed; it does not say what the reporter is told, and no approved design words that reply.\n\n## Class basis\npolicy: the reply is what Spira says in public, on a reporter's issue, about work it did not land.\n"
    )
}

fn short7(sha: &str) -> String {
    sha.chars().take(7).collect()
}

/// `bd show --json`'s shape: a bare object, or a one-element array of one.
fn show_row(v: &serde_json::Value) -> Option<&serde_json::Value> {
    match v {
        serde_json::Value::Array(a) => a.first(),
        o @ serde_json::Value::Object(_) => Some(o),
        _ => None,
    }
}

fn text_of(v: &serde_json::Value, key: &str) -> String {
    show_row(v)
        .and_then(|r| r.get(key))
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string()
}

fn blocks(v: &serde_json::Value, ask_id: &str) -> bool {
    let Some(row) = show_row(v) else { return false };
    row.get("dependencies")
        .and_then(|d| d.as_array())
        .map(|deps| {
            deps.iter().any(|dep| {
                dep.get("type").and_then(|x| x.as_str()) == Some("blocks")
                    && dep.get("depends_on_id").and_then(|x| x.as_str()) == Some(ask_id)
            })
        })
        .unwrap_or(false)
}

/// The bead's `repo:` label, resolved to a checkout; empty when it names none.
fn repo_path_of(d: &Deps, bead: &serde_json::Value) -> PathBuf {
    let name = show_row(bead)
        .and_then(|r| r.get("labels"))
        .and_then(|l| l.as_array())
        .and_then(|a| {
            a.iter()
                .find_map(|l| l.as_str().and_then(|s| s.strip_prefix("repo:")))
        });
    name.and_then(|n| d.repo.root_with_git(n))
        .map(PathBuf::from)
        .unwrap_or_default()
}

/// The trail from `id` to what settles it, over point reads of the machine and the store.
/// `Err` when the machine could not answer: no answer is not a missing row.
pub fn trail_of(d: &Deps, id: &str) -> Result<Trail, String> {
    let failure = std::cell::RefCell::new(None);
    let lookup = |b: &str| -> Option<TrailRow> {
        let lc = match d.lc.bead(b) {
            Ok(row) => row?,
            Err(e) => {
                *failure.borrow_mut() = Some(e);
                return None;
            }
        };
        let close_reason = if lc.state == "DROPPED" {
            d.bd.show_json(b)
                .map(|v| text_of(&v, "close_reason"))
                .filter(|r| !r.is_empty())
        } else {
            None
        };
        Some(TrailRow {
            state: lc.state,
            reason: Some(lc.reason).filter(|r| !r.is_empty()),
            close_reason,
        })
    };
    let trail = provenance::trace(id, &lookup);
    match failure.into_inner() {
        Some(e) => Err(format!("lifecycle machine unreachable ({e})")),
        None => Ok(trail),
    }
}

/// The commit on a LANDED bead's row.
fn landed_sha(d: &Deps, bead: &str) -> Result<String, String> {
    match d.lc.bead(bead) {
        Ok(Some(b)) if !b.sha.is_empty() => Ok(b.sha),
        Ok(_) => Err(format!("{bead} is LANDED with no commit on its row")),
        Err(e) => Err(format!("lifecycle machine unreachable ({e})")),
    }
}

/// The public comment for a settled outcome other than a landing, built from the outcome's own
/// evidence only (law-beads-is-never-public).
pub fn outcome_comment(outcome: &ExternalOutcome, via: &[String], gh_repo: &str) -> String {
    match outcome {
        ExternalOutcome::Landed => "Fixed.".to_string(),
        ExternalOutcome::DuplicateOf(id) => format!("Closed as a duplicate of {id}."),
        ExternalOutcome::AlreadyFixedBy(c) => {
            format!("Already fixed by {c}\n\nhttps://github.com/{gh_repo}/commit/{c}")
        }
        ExternalOutcome::Moot(why) => format!("No longer applicable: {why}"),
        ExternalOutcome::WontFix(who) => {
            let chain = if via.len() > 1 {
                format!(" (via {})", via[1..].join(" → "))
            } else {
                String::new()
            };
            format!("Will not be fixed — decided by {who}{chain}.")
        }
    }
}

/// What a drain does with one pending row.
#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    /// The issue is settled: the row is removed.
    Done,
    /// A call failed: the row stays and the attempt is counted.
    Failed,
    /// Nothing to do until the world moves: the row stays untouched.
    Wait,
    /// The operator was asked, under this ask: the row stays, naming it.
    Asked(String),
}

/// Settles every pending closeout once. Reads the pending rows and points by id, never a list.
pub fn drain(d: &Deps, ctx: &Ctx) -> Vec<String> {
    let rows = match d.co.pending() {
        Ok(rows) => rows,
        Err(e) => {
            return vec![format!(
                "gh-closeout: could not read the pending closeouts ({e})"
            )]
        }
    };
    let mut log = Vec::new();
    let mut asked: BTreeSet<String> = rows
        .iter()
        .filter(|p| p.ask_id.as_deref().is_some_and(|a| !a.is_empty()))
        .map(|p| p.external_ref.clone())
        .collect();
    for p in rows {
        let (verdict, lines) = settle(d, ctx, &p, &asked);
        log.extend(lines);
        if matches!(verdict, Verdict::Asked(_)) {
            asked.insert(p.external_ref.clone());
        }
        let recorded = match verdict {
            Verdict::Done => d.co.done(&p.bead_id),
            Verdict::Failed => d.co.failed(&p.bead_id),
            Verdict::Wait => true,
            Verdict::Asked(ask) => d.co.asked(&p.bead_id, &ask),
        };
        if !recorded {
            log.push(format!(
                "gh-closeout {}: could not record the outcome on the pending row",
                p.bead_id
            ));
        }
    }
    log
}

/// `asked` is every reference a pending row already has an ask out for.
fn settle(d: &Deps, ctx: &Ctx, p: &Pending, asked: &BTreeSet<String>) -> (Verdict, Vec<String>) {
    let id = &p.bead_id;
    if parse_gh_ref(&p.external_ref).is_none() {
        return (
            Verdict::Done,
            vec![format!(
                "gh-closeout {id}: malformed external_ref {} — dropped",
                p.external_ref
            )],
        );
    }
    if let Some(ask) = p.ask_id.as_deref().filter(|a| !a.is_empty()) {
        return follow_ask(d, ctx, p, ask);
    }
    if p.outcome_state != "LANDED" && filed_through_bead(d, ctx, id) {
        return (
            Verdict::Done,
            vec![format!(
                "gh-closeout {id}: filed through bead, so its settlement says nothing on {}",
                p.external_ref
            )],
        );
    }
    if p.outcome_state == "LANDED" {
        let sha = match d.lc.bead(id) {
            Ok(b) => b
                .map(|b| b.sha)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| p.sha.clone()),
            Err(e) => {
                return (
                    Verdict::Failed,
                    vec![format!(
                        "gh-closeout {id}: lifecycle machine unreachable ({e})"
                    )],
                )
            }
        };
        return close_landed(d, ctx, id, &sha);
    }
    match trail_of(d, id) {
        Err(e) => (Verdict::Failed, vec![format!("gh-closeout {id}: {e}")]),
        Ok(Trail::Pending(_)) => (Verdict::Wait, Vec::new()),
        Ok(Trail::Settled {
            outcome: ExternalOutcome::Landed,
            via,
        }) => {
            let last = via.last().map(String::as_str).unwrap_or(id);
            match landed_sha(d, last) {
                Ok(sha) => close_landed(d, ctx, id, &sha),
                Err(e) => (Verdict::Failed, vec![format!("gh-closeout {id}: {e}")]),
            }
        }
        Ok(Trail::Settled { outcome, via }) => {
            report_outcome(d, ctx, id, &p.external_ref, &outcome, &via)
        }
        Ok(Trail::Broken(_)) => settle_broken(d, ctx, id, &p.external_ref, asked),
    }
}

/// Whether `id` is a Skuld-labelled request filed through `bead file --for skuld`, by the fact
/// recorded on it at filing. Its settlement never reaches the issue: only its items speak for it.
/// A row that cannot be read is not such a request: the settlement reads the same row itself.
fn filed_through_bead(d: &Deps, ctx: &Ctx, id: &str) -> bool {
    let Some(shown) = d.bd.show_json(id) else {
        return false;
    };
    let Some(row) = show_row(&shown) else {
        return false;
    };
    let skuld = row
        .get("labels")
        .and_then(|l| l.as_array())
        .is_some_and(|l| {
            l.iter()
                .any(|l| l.as_str() == Some(ctx.skuld_label.as_str()))
        });
    skuld
        && row
            .get("metadata")
            .and_then(|m| m.get(bead::FILED_THROUGH_BEAD_KEY))
            .is_some_and(|v| v.as_str() == Some("true"))
}

fn close_landed(d: &Deps, ctx: &Ctx, id: &str, sha: &str) -> (Verdict, Vec<String>) {
    let repo_path =
        d.bd.show_json(id)
            .map(|v| repo_path_of(d, &v))
            .unwrap_or_default();
    let (log, held) = closeout_step(d, ctx, id, sha, &repo_path);
    let done = run_state::mark_exists(&ctx.run, id) || run_state::left_open_exists(&ctx.run, id);
    let verdict = match (done, held) {
        (true, _) => Verdict::Done,
        (false, Held::Images) => Verdict::Wait,
        (false, Held::No) => Verdict::Failed,
    };
    (verdict, log)
}

/// Comments the outcome of a settled, non-landing trail on the issue, once per supersede
/// group. The last item on the issue to settle closes it if any item's outcome
/// means the reporter's problem is gone. True when nothing is left.
fn report_outcome(
    d: &Deps,
    ctx: &Ctx,
    id: &str,
    ext: &str,
    outcome: &ExternalOutcome,
    via: &[String],
) -> (Verdict, Vec<String>) {
    let mut log = Vec::new();
    let Some((gh_repo, issue_n)) = parse_gh_ref(ext) else {
        return (Verdict::Done, log);
    };
    let siblings = match siblings_of(d, ctx, id, ext, None) {
        Ok(s) => s,
        Err(why) => {
            log.push(unreadable(id, ext, &why));
            return (Verdict::Failed, log);
        }
    };
    let (closes, shared, pairing) = match &siblings {
        Siblings::InFlight { pairing, .. } => (false, true, pairing),
        Siblings::Settled {
            sibling_closes,
            shared,
            pairing,
            ..
        } => (outcome.closes_issue() || *sibling_closes, *shared, pairing),
    };
    if let (true, Siblings::Settled { items, .. }) = (closes, &siblings) {
        match image_gate(d, ctx, id, ext, items) {
            Gate::Clear => {}
            Gate::Held(l) => {
                log.extend(l);
                return (Verdict::Wait, log);
            }
            Gate::Failed(l) => {
                log.extend(l);
                return (Verdict::Failed, log);
            }
        }
    }
    let partner_posted = pairing
        .group
        .iter()
        .any(|p| run_state::reported_exists(&ctx.run, p));
    // Another item settled in the same drain may have closed it, naming every commit.
    let already_closed = shared && closes && d.gh.issue_state(&gh_repo, &issue_n) == "CLOSED";
    if partner_posted {
        run_state::reported_write(&ctx.run, id);
    }
    if !run_state::reported_exists(&ctx.run, id) {
        let own = outcome_comment(outcome, via, &gh_repo);
        let body = match &siblings {
            Siblings::InFlight { settled, items, .. } => format!("{own}\n\n{settled} of {items} items settled; this issue closes when the rest settle."),
            Siblings::Settled { commits, .. } if !already_closed && !commits.is_empty() => format!("{own}\n\n{}", landed_blocks(d, &gh_repo, commits)),
            Siblings::Settled { .. } => own,
        };
        if !d.gh.issue_comment(&gh_repo, &issue_n, &body) {
            log.push(format!(
                "gh-closeout {id}: could not comment the outcome on {ext}"
            ));
            return (Verdict::Failed, log);
        }
        run_state::reported_write(&ctx.run, id);
    }
    if let Siblings::InFlight { settled, items, .. } = siblings {
        run_state::left_open_write(&ctx.run, id);
        log.push(format!("gh-closeout {id}: reported {outcome:?} and left {ext} open ({settled} of {items} items settled)"));
        return (Verdict::Done, log);
    }
    if !closes {
        log.push(format!("gh-closeout {id}: reported {outcome:?} on {ext}"));
        return (Verdict::Done, log);
    }
    if already_closed
        || run_state::mark_exists(&ctx.run, id)
        || d.gh.issue_close(&gh_repo, &issue_n)
    {
        run_state::mark_write(&ctx.run, id);
        log.push(format!(
            "gh-closeout {id}: reported {outcome:?} and closed {ext}"
        ));
        return (Verdict::Done, log);
    }
    log.push(format!("gh-closeout {id}: could not close {ext}"));
    (Verdict::Failed, log)
}

/// A broken trail says nothing public of its own: it waits for its siblings, closes the issue
/// if one of them does, and otherwise asks the operator, once for the issue.
fn settle_broken(
    d: &Deps,
    ctx: &Ctx,
    id: &str,
    ext: &str,
    asked: &BTreeSet<String>,
) -> (Verdict, Vec<String>) {
    let Some((gh_repo, issue_n)) = parse_gh_ref(ext) else {
        return (Verdict::Done, Vec::new());
    };
    let (commits, sibling_closes, shared, items) = match siblings_of(d, ctx, id, ext, None) {
        Err(why) => return (Verdict::Failed, vec![unreadable(id, ext, &why)]),
        Ok(Siblings::InFlight { settled, items, .. }) => {
            run_state::left_open_write(&ctx.run, id);
            return (
                Verdict::Done,
                vec![format!(
                    "gh-closeout {id}: left {ext} open ({settled} of {items} items settled)"
                )],
            );
        }
        Ok(Siblings::Settled {
            commits,
            sibling_closes,
            shared,
            items,
            ..
        }) => (commits, sibling_closes, shared, items),
    };
    if !sibling_closes {
        if shared && asked.contains(ext) {
            run_state::left_open_write(&ctx.run, id);
            return (
                Verdict::Done,
                vec![format!(
                    "gh-closeout {id}: the operator is already asked about {ext}"
                )],
            );
        }
        return ask_unlanded(d, ctx, id, ext);
    }
    if d.gh.issue_state(&gh_repo, &issue_n) == "CLOSED" {
        run_state::mark_write(&ctx.run, id);
        return (
            Verdict::Done,
            vec![format!(
                "gh-closeout {id}: {ext} already closed on forge — skipping"
            )],
        );
    }
    match image_gate(d, ctx, id, ext, &items) {
        Gate::Clear => {}
        Gate::Held(l) => return (Verdict::Wait, l),
        Gate::Failed(l) => return (Verdict::Failed, l),
    }
    if !commits.is_empty() && !run_state::reported_exists(&ctx.run, id) {
        if !d
            .gh
            .issue_comment(&gh_repo, &issue_n, &landed_blocks(d, &gh_repo, &commits))
        {
            return (
                Verdict::Failed,
                vec![format!("gh-closeout {id}: could not comment on {ext}")],
            );
        }
        run_state::reported_write(&ctx.run, id);
    }
    if !d.gh.issue_close(&gh_repo, &issue_n) {
        return (
            Verdict::Failed,
            vec![format!("gh-closeout {id}: could not close {ext}")],
        );
    }
    run_state::mark_write(&ctx.run, id);
    (
        Verdict::Done,
        vec![format!("gh-closeout {id}: closed {ext}")],
    )
}

enum Gate {
    Clear,
    /// The issue stays open: its unmatched images are told, once.
    Held(Vec<String>),
    Failed(Vec<String>),
}

/// An image of the issue no landed, matched item stands for, and the items that name it.
struct Unmatched {
    url: String,
    named_by: Vec<String>,
}

fn filed_of(d: &Deps, id: &str) -> Result<bead::issue::Filed, String> {
    let shown =
        d.bd.show_json(id)
            .ok_or(format!("{id} could not be read"))?;
    let row = show_row(&shown).ok_or(format!("{id} is no bead row"))?;
    let text = |k: &str| {
        row.get(k)
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string()
    };
    Ok(bead::issue::Filed {
        description: text("description"),
        external_ref: text("external_ref"),
        drafted_by: row
            .get("metadata")
            .and_then(|m| m.get(bead::DRAFTED_BY_KEY))
            .and_then(|v| v.as_str())
            .filter(|v| !v.is_empty())
            .map(str::to_string),
    })
}

/// The images `item` names, and the issue text they come from.
fn named_by(d: &Deps, item: &str) -> Result<(Vec<String>, String), String> {
    let (images, issue) = bead::issue::named_images(&filed_of(d, item)?, |r| filed_of(d, r))?;
    Ok((images.into_iter().map(|i| i.url).collect(), issue))
}

/// The bead `item` comes to: itself, or the end of its supersedes. `None` when that is not landed.
fn landed_through(d: &Deps, item: &str) -> Result<Option<(String, LcBead)>, String> {
    let mut seen = BTreeSet::new();
    let mut at = item.to_string();
    loop {
        let Some(b) = d.lc.bead(&at)? else {
            return Ok(None);
        };
        match b.state.as_str() {
            "LANDED" => return Ok(Some((at, b))),
            "SUPERSEDED" if seen.insert(at.clone()) => at = b.reason,
            _ => return Ok(None),
        }
    }
}

/// The issue's images that no item of it stands behind with a landed tip matched to none.
fn unmatched_images(d: &Deps, items: &[String]) -> Result<Vec<Unmatched>, String> {
    let mut images: Vec<String> = Vec::new();
    let mut naming: Vec<(&str, Vec<String>)> = Vec::new();
    for item in items {
        let (named, issue) = named_by(d, item)?;
        for url in bead::issue::images(&issue) {
            if !images.contains(&url) {
                images.push(url);
            }
        }
        naming.push((item, named));
    }
    let mut left = Vec::new();
    for url in images {
        let named_by: Vec<String> = naming
            .iter()
            .filter(|(_, n)| n.contains(&url))
            .map(|(i, _)| i.to_string())
            .collect();
        let mut stood_for = false;
        for item in &named_by {
            let Some((end, row)) = landed_through(d, item)? else {
                continue;
            };
            if let Matched::Unreadable(why) = &row.matched {
                return Err(format!("the verdict on {end} is unreadable ({why})"));
            }
            if row.tip_matched() && (end == *item || named_by_item(d, &end)?.contains(&url)) {
                stood_for = true;
            }
        }
        if !stood_for {
            left.push(Unmatched { url, named_by });
        }
    }
    Ok(left)
}

fn named_by_item(d: &Deps, item: &str) -> Result<Vec<String>, String> {
    named_by(d, item).map(|(n, _)| n)
}

/// Whether the issue may close: it embeds no image its items leave unmatched. Otherwise the
/// issue is told which, and the Concierge, once for as long as the same images are unmatched.
fn image_gate(d: &Deps, ctx: &Ctx, id: &str, ext: &str, items: &[String]) -> Gate {
    let Some((gh_repo, issue_n)) = parse_gh_ref(ext) else {
        return Gate::Clear;
    };
    let left = match unmatched_images(d, items) {
        Ok(l) => l,
        Err(why) => return Gate::Failed(vec![unreadable(id, ext, &why)]),
    };
    if left.is_empty() {
        return Gate::Clear;
    }
    let key = ext.replace(['/', ':', '#'], "_");
    let said = left
        .iter()
        .map(|u| u.url.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let mut log = Vec::new();
    if !run_state::said_is(&ctx.run, "commented", &key, &said) {
        let lines: Vec<String> = left
            .iter()
            .map(|u| {
                let how = if u.named_by.is_empty() {
                    "no item names it"
                } else {
                    "no landed item that names it has a recorded match with no difference"
                };
                format!("- {}: {how}", u.url)
            })
            .collect();
        let body = format!(
            "This issue stays open: its images are not all matched by what landed.\n\n{}",
            lines.join("\n")
        );
        if !d.gh.issue_comment(&gh_repo, &issue_n, &body) {
            return Gate::Failed(vec![format!(
                "gh-closeout {id}: could not comment on {ext}"
            )]);
        }
        run_state::said_write(&ctx.run, "commented", &key, &said);
    }
    if !run_state::said_is(&ctx.run, "asked", &key, &said) {
        let mut named: Vec<&str> = left
            .iter()
            .flat_map(|u| u.named_by.iter().map(String::as_str))
            .collect();
        named.sort_unstable();
        named.dedup();
        let named = if named.is_empty() {
            items.iter().map(String::as_str).collect()
        } else {
            named
        };
        let subject = format!("{ext} stays open: images not matched");
        let default = "leave the issue open until its items land again with no difference";
        let images: String = left.iter().map(|u| format!("- {}\n", u.url)).collect();
        let body = format!(
            "{ext} has settled, but these images have no landed item matched to them with no difference:\n\n{images}\nItems of the issue: {}\n",
            named.join(", ")
        );
        if let Err(e) = d.mail.send_concierge_question(
            "Landing gate <gate@spira>",
            &subject,
            default,
            id,
            body.as_bytes(),
        ) {
            return Gate::Failed(vec![format!(
                "gh-closeout {id}: could not tell the Concierge ({e})"
            )]);
        }
        run_state::said_write(&ctx.run, "asked", &key, &said);
    }
    log.push(format!(
        "gh-closeout {id}: left {ext} open, {} image(s) not matched",
        left.len()
    ));
    Gate::Held(log)
}

/// The other items on a bead's issue, as far as its settlement is concerned.
enum Siblings {
    InFlight {
        landed: usize,
        settled: usize,
        items: usize,
        pairing: Pairing,
    },
    Settled {
        /// Every item of the issue: the bead and its siblings, not the intake request.
        items: Vec<String>,
        /// Every landed commit on the issue, with the checkout holding it.
        commits: Vec<(String, PathBuf)>,
        /// A sibling landed, or settled with an outcome that closes an issue.
        sibling_closes: bool,
        /// The issue has an item besides the bead.
        shared: bool,
        pairing: Pairing,
    },
}

/// What joins a bead to its supersede partners on the issue.
struct Pairing {
    /// The other items on the reference joined to the bead by supersedes, through any chain.
    group: Vec<String>,
}

/// Every item connected to `id` through `edges`, in either direction; never `id` itself.
fn joined_to(id: &str, edges: &[(&str, String)]) -> Vec<String> {
    let mut seen = vec![id.to_string()];
    let mut next = 0;
    while next < seen.len() {
        for (from, to) in edges {
            for (here, there) in [(*from, to.as_str()), (to.as_str(), *from)] {
                if here == seen[next] && !seen.iter().any(|s| s == there) {
                    seen.push(there.to_string());
                }
            }
        }
        next += 1;
    }
    seen.split_off(1)
}

fn unreadable(id: &str, ext_ref: &str, why: &str) -> String {
    format!("gh-closeout {id}: siblings of {ext_ref} unreadable ({why})")
}

/// The next of `items` along `item`'s supersedes, through beads off the reference. `None` when
/// the walk ends, or repeats a bead, first.
fn next_on_reference(d: &Deps, item: &str, items: &[&str]) -> Result<Option<String>, String> {
    let mut seen = BTreeSet::from([item.to_string()]);
    let mut at = item.to_string();
    while let Some(b) = d.lc.bead(&at)?.filter(|b| b.state == "SUPERSEDED") {
        if !seen.insert(b.reason.clone()) {
            break;
        }
        if items.contains(&b.reason.as_str()) {
            return Ok(Some(b.reason));
        }
        at = b.reason;
    }
    Ok(None)
}

/// Reads every bead on `ext_ref`; all but `id` and the intake request are its siblings. `own` is
/// the commit `id` landed, `None` when it settled without one. A lookup that does not list `id`
/// itself could not have listed a sibling either, so it is `Err`.
fn siblings_of(
    d: &Deps,
    ctx: &Ctx,
    id: &str,
    ext_ref: &str,
    own: Option<(&str, &Path)>,
) -> Result<Siblings, String> {
    let known = d.bd.by_ref(ext_ref)?;
    if !known.iter().any(|k| k.id == id) {
        return Err(format!("the lookup does not list {id} itself"));
    }
    let items: Vec<&str> = known
        .iter()
        .filter(|k| k.id == id || !k.labels.contains(&ctx.skuld_label))
        .map(|k| k.id.as_str())
        .collect();
    let (mut unlanded, mut pending, mut sibling_closes) = (0, 0, false);
    let mut commits: Vec<(String, PathBuf)> = Vec::new();
    let mut edges: Vec<(&str, String)> = Vec::new();
    for &item in &items {
        // An item superseded by another on this issue is that other item, not one more. A
        // landing keeps its own commit, which the dedup below counts once.
        if item != id || own.is_none() {
            if let Some(next) = next_on_reference(d, item, &items)? {
                edges.push((item, next));
                continue;
            }
        }
        let commit = if item == id {
            let Some((sha, repo_path)) = own else {
                unlanded += 1;
                continue;
            };
            (sha.to_string(), repo_path.to_path_buf())
        } else {
            match trail_of(d, item)? {
                Trail::Settled {
                    outcome: ExternalOutcome::Landed,
                    via,
                } => {
                    sibling_closes = true;
                    let last = via.last().map(String::as_str).unwrap_or(item);
                    let path =
                        d.bd.show_json(last)
                            .map(|v| repo_path_of(d, &v))
                            .unwrap_or_default();
                    (landed_sha(d, last)?, path)
                }
                other => {
                    match other {
                        Trail::Pending(_) => pending += 1,
                        Trail::Settled { outcome, .. } => sibling_closes |= outcome.closes_issue(),
                        Trail::Broken(_) => {}
                    }
                    unlanded += 1;
                    continue;
                }
            }
        };
        // The bead being closed out may itself be superseded by an item here: one commit.
        if !commits.iter().any(|(s, _)| *s == commit.0) {
            commits.push(commit);
        }
    }
    let total = commits.len() + unlanded;
    let pairing = Pairing {
        group: joined_to(id, &edges),
    };
    Ok(if pending > 0 {
        Siblings::InFlight {
            landed: commits.len(),
            settled: total - pending,
            items: total,
            pairing,
        }
    } else {
        Siblings::Settled {
            items: items.iter().map(|i| i.to_string()).collect(),
            commits,
            sibling_closes,
            shared: known
                .iter()
                .any(|k| k.id != id && !k.labels.contains(&ctx.skuld_label)),
            pairing,
        }
    })
}

fn landed_blocks(d: &Deps, gh_repo: &str, commits: &[(String, PathBuf)]) -> String {
    commits
        .iter()
        .map(|(sha, path)| landed_comment(d, path, gh_repo, sha).1)
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// One landed commit as the issue is told of it, and its short sha.
fn landed_comment(d: &Deps, repo_path: &Path, gh_repo: &str, sha: &str) -> (String, String) {
    let sha_short = d
        .git
        .rev_parse_short(repo_path, sha)
        .unwrap_or_else(|| short7(sha));
    let subject = d.git.subject_of(repo_path, sha).unwrap_or_default();
    let body = comment_body(&sha_short, &subject, gh_repo, sha);
    (sha_short, body)
}

/// `gh-intake closeout <bead-id> <landed-sha> <repo-path>`: comment the bead's landing on its
/// issue, and close the issue unless another item on it is still in flight. The comment is
/// posted once however many times the close is retried.
pub fn gh_issue_closeout(
    d: &Deps,
    ctx: &Ctx,
    id: &str,
    sha: &str,
    repo_path: &Path,
) -> Vec<String> {
    closeout_step(d, ctx, id, sha, repo_path).0
}

/// Whether a closeout stopped short of closing because the issue's images are not all matched.
#[derive(PartialEq, Eq)]
enum Held {
    No,
    Images,
}

fn closeout_step(
    d: &Deps,
    ctx: &Ctx,
    id: &str,
    sha: &str,
    repo_path: &Path,
) -> (Vec<String>, Held) {
    let mut log = Vec::new();
    // A left-open bead has said its part: closing from here would skip the comment that names
    // every commit, which belongs to the landing that settles the last item.
    if run_state::mark_exists(&ctx.run, id) || run_state::left_open_exists(&ctx.run, id) {
        return (log, Held::No);
    }

    let ext_ref =
        d.bd.show_json(id)
            .map(|v| text_of(&v, "external_ref"))
            .unwrap_or_default();
    if !ext_ref.starts_with("github:") {
        return (log, Held::No);
    }

    let Some((gh_repo, issue_n)) = parse_gh_ref(&ext_ref) else {
        log.push(format!(
            "gh-closeout {id}: malformed external_ref {ext_ref} — skipping"
        ));
        return (log, Held::No);
    };

    if d.gh.issue_state(&gh_repo, &issue_n) == "CLOSED" {
        run_state::mark_write(&ctx.run, id);
        return (log, Held::No);
    }

    let siblings = match siblings_of(d, ctx, id, &ext_ref, Some((sha, repo_path))) {
        Ok(s) => s,
        Err(why) => {
            log.push(unreadable(id, &ext_ref, &why));
            return (log, Held::No);
        }
    };
    if let Siblings::Settled { items, .. } = &siblings {
        match image_gate(d, ctx, id, &ext_ref, items) {
            Gate::Clear => {}
            Gate::Held(l) => {
                log.extend(l);
                return (log, Held::Images);
            }
            Gate::Failed(l) => {
                log.extend(l);
                return (log, Held::No);
            }
        }
    }
    let (sha_short, own) = landed_comment(d, repo_path, &gh_repo, sha);
    if !run_state::reported_exists(&ctx.run, id) {
        let body = match &siblings {
            Siblings::InFlight { landed, items, .. } => format!(
                "{own}\n\n{landed} of {items} items landed; this issue closes when the rest land."
            ),
            Siblings::Settled { commits, .. } => landed_blocks(d, &gh_repo, commits),
        };
        if !d.gh.issue_comment(&gh_repo, &issue_n, &body) {
            log.push(format!("gh-closeout {id}: could not comment on {ext_ref}"));
            return (log, Held::No);
        }
        run_state::reported_write(&ctx.run, id);
    }
    if let Siblings::InFlight { landed, items, .. } = siblings {
        run_state::left_open_write(&ctx.run, id);
        log.push(format!("gh-closeout {id}: left {ext_ref} open at {sha_short} ({landed} of {items} items landed)"));
        return (log, Held::No);
    }
    if d.gh.issue_close(&gh_repo, &issue_n) {
        run_state::mark_write(&ctx.run, id);
        log.push(format!("gh-closeout {id}: closed {ext_ref} as {sha_short}"));
    } else {
        log.push(format!("gh-closeout {id}: could not close {ext_ref}"));
    }
    (log, Held::No)
}

/// Asks the operator what to tell an issue whose bead ended with no landing, once: the ask's id
/// goes on the pending row, which is what keeps it from being asked again.
fn ask_unlanded(d: &Deps, ctx: &Ctx, id: &str, ext_ref: &str) -> (Verdict, Vec<String>) {
    let Some((gh_repo, issue_n)) = parse_gh_ref(ext_ref) else {
        return (Verdict::Done, Vec::new());
    };
    if d.gh.issue_state(&gh_repo, &issue_n) == "CLOSED" {
        run_state::mark_write(&ctx.run, id);
        return (
            Verdict::Done,
            vec![format!(
                "gh-closeout {id}: {ext_ref} already closed on forge — skipping"
            )],
        );
    }
    let subj = close_issue_subject(ext_ref, id);
    let dflt = "post a comment explaining the resolution and close the issue";
    let body = ask_unlanded_body(&subj, dflt, id, ext_ref);
    match d.mail.send_question(
        "Landing gate <gate@spira>",
        &subj,
        dflt,
        id,
        body.as_bytes(),
    ) {
        Ok(ask) if !ask.is_empty() => (
            Verdict::Asked(ask.clone()),
            vec![format!(
                "gh-closeout {id}: asked operator about {ext_ref} ({ask})"
            )],
        ),
        Ok(_) => (
            Verdict::Failed,
            vec![format!("gh-closeout {id}: ask sent but named no ask bead")],
        ),
        Err(e) if !e.is_empty() => (
            Verdict::Failed,
            vec![format!("gh-closeout {id}: ask refused ({e})")],
        ),
        Err(_) => (
            Verdict::Failed,
            vec![format!(
                "gh-closeout {id}: ask refused — probe fault: mail produced no reason"
            )],
        ),
    }
}

/// A row that already has an ask: done once the issue is closed on GitHub (the ask is closed
/// with it) or the operator has answered the ask; until then the ask must not block the bead.
fn follow_ask(d: &Deps, ctx: &Ctx, p: &Pending, ask: &str) -> (Verdict, Vec<String>) {
    let id = &p.bead_id;
    let mut log = Vec::new();
    let Some((gh_repo, issue_n)) = parse_gh_ref(&p.external_ref) else {
        return (Verdict::Done, log);
    };
    let ask_row = d.bd.show_json(ask);
    let answered = ask_row
        .as_ref()
        .and_then(show_row)
        .is_some_and(|r| spira_config::nonwork::row_closed(spira_config::nonwork::Kind::Ask, r));
    if d.gh.issue_state(&gh_repo, &issue_n) == "CLOSED" {
        run_state::mark_write(&ctx.run, id);
        if !answered {
            let reason = format!("{} is closed on GitHub — resolved automatically; nothing further for the operator.\n", p.external_ref);
            let _ = d.bd.close(ask, &reason);
        }
        log.push(format!(
            "gh-closeout {id}: {} found closed — resolved ask {ask}",
            p.external_ref
        ));
        return (Verdict::Done, log);
    }
    if answered {
        run_state::mark_write(&ctx.run, id);
        log.push(format!(
            "gh-closeout {id}: ask {ask} already answered — marker written, no re-ask"
        ));
        return (Verdict::Done, log);
    }
    if d.bd.show_json(id).is_some_and(|v| blocks(&v, ask)) {
        let _ = d.bd.dep_remove(id, ask);
        let _ = d.bd.dep_relate(ask, id);
        log.push(format!(
            "gh-closeout {id}: converted blocking ask {ask} to relates_to"
        ));
    }
    (Verdict::Wait, log)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ports::{LcBead, Pending};
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    #[test_id(tnzretx)]
    #[test]
    fn parse_gh_ref_splits_on_first_and_last_hash() {
        assert_eq!(
            parse_gh_ref("github:fixture/testrepo#7"),
            Some(("fixture/testrepo".into(), "7".into()))
        );
        assert_eq!(parse_gh_ref("github:fixture/testrepo#"), None);
        assert_eq!(parse_gh_ref("github:fixture/testrepo#7x"), None);
        assert_eq!(parse_gh_ref("github:"), None);
    }

    #[test_id(tnbvune)]
    #[test]
    fn comment_body_cites_sha_and_commit_link_with_and_without_subject() {
        let b = comment_body("abc1234", "a fix", "fixture/testrepo", "abc1234full");
        assert_eq!(
            b,
            "Fixed in abc1234 (a fix)\n\nhttps://github.com/fixture/testrepo/commit/abc1234full"
        );
        let b2 = comment_body("abc1234", "", "fixture/testrepo", "abc1234full");
        assert_eq!(
            b2,
            "Fixed in abc1234\n\nhttps://github.com/fixture/testrepo/commit/abc1234full"
        );
    }

    /// The bead store, the lifecycle machine and the pending record in one fake, so one log
    /// shows every read a drain made.
    #[derive(Default)]
    struct World {
        calls: RefCell<Vec<String>>,
        show: RefCell<BTreeMap<String, serde_json::Value>>,
        beads: RefCell<BTreeMap<String, LcBead>>,
        rows: RefCell<BTreeMap<String, Pending>>,
        by_ref_answer: RefCell<Option<Result<Vec<crate::store::KnownRef>, String>>>,
    }

    impl World {
        fn log(&self, what: String) {
            self.calls.borrow_mut().push(what);
        }
        fn bead(
            &self,
            id: &str,
            ext: &str,
            state: &str,
            reason: &str,
            sha: &str,
            close_reason: &str,
        ) {
            self.show.borrow_mut().insert(
                id.into(),
                serde_json::json!({"external_ref": ext, "close_reason": close_reason, "labels": ["repo:fixture"]}),
            );
            self.beads.borrow_mut().insert(
                id.into(),
                LcBead {
                    state: state.into(),
                    sha: sha.into(),
                    reason: reason.into(),
                    ..LcBead::default()
                },
            );
            if matches!(state, "LANDED" | "SUPERSEDED" | "DROPPED")
                && ext.starts_with("github:")
                && !id.starts_with("sp-succ")
            {
                self.rows.borrow_mut().insert(
                    id.into(),
                    Pending {
                        bead_id: id.into(),
                        external_ref: ext.into(),
                        outcome_state: state.into(),
                        sha: sha.into(),
                        ask_id: None,
                        attempts: 0,
                    },
                );
            }
        }
        fn kinds(&self) -> Vec<String> {
            self.calls
                .borrow()
                .iter()
                .map(|c| c.split('(').next().unwrap_or("").to_string())
                .collect()
        }
    }

    impl Bd for World {
        fn by_ref(&self, ext: &str) -> Result<Vec<crate::store::KnownRef>, String> {
            self.log(format!("by_ref({ext})"));
            if let Some(answer) = self.by_ref_answer.borrow().clone() {
                return answer;
            }
            let rows: Vec<serde_json::Value> = self
                .show
                .borrow()
                .iter()
                .filter(|(_, row)| row["external_ref"] == ext)
                .map(|(id, row)| serde_json::json!({"id": id, "external_ref": ext, "labels": row["labels"]}))
                .collect();
            Ok(crate::store::known_refs(&rows.into()).unwrap_or_default())
        }
        fn create(&self, _: &str, _: &str, _: &str, _: &str, _: &[u8]) -> Result<String, String> {
            Err("closeout files nothing".into())
        }
        fn note(&self, _: &str, _: &str) -> bool {
            true
        }
        fn close(&self, id: &str, _: &str) -> bool {
            self.log(format!("close({id})"));
            true
        }
        fn show_json(&self, id: &str) -> Option<serde_json::Value> {
            self.log(format!("show_json({id})"));
            self.show.borrow().get(id).cloned()
        }
        fn dep_remove(&self, id: &str, other: &str) -> bool {
            self.log(format!("dep_remove({id},{other})"));
            true
        }
        fn dep_relate(&self, from: &str, to: &str) -> bool {
            self.log(format!("dep_relate({from},{to})"));
            true
        }
    }

    impl Lifecycle for World {
        fn bead(&self, id: &str) -> Result<Option<LcBead>, String> {
            self.log(format!("bead({id})"));
            Ok(self.beads.borrow().get(id).cloned())
        }
    }

    impl Closeouts for World {
        fn pending(&self) -> Result<Vec<Pending>, String> {
            self.log("pending()".into());
            Ok(self.rows.borrow().values().cloned().collect())
        }
        fn done(&self, id: &str) -> bool {
            self.log(format!("done({id})"));
            self.rows.borrow_mut().remove(id).is_some()
        }
        fn asked(&self, id: &str, ask: &str) -> bool {
            self.log(format!("asked({id},{ask})"));
            self.rows
                .borrow_mut()
                .get_mut(id)
                .map(|r| r.ask_id = Some(ask.into()))
                .is_some()
        }
        fn failed(&self, id: &str) -> bool {
            self.log(format!("failed({id})"));
            self.rows
                .borrow_mut()
                .get_mut(id)
                .map(|r| r.attempts += 1)
                .is_some()
        }
    }

    #[derive(Default)]
    struct FakeGh {
        state: RefCell<BTreeMap<String, String>>,
        comments: RefCell<Vec<(String, String, String)>>,
        closes: RefCell<Vec<(String, String)>>,
        fail_close: RefCell<bool>,
    }

    impl Gh for FakeGh {
        fn issue_state(&self, repo: &str, n: &str) -> String {
            self.state
                .borrow()
                .get(&format!("{repo}#{n}"))
                .cloned()
                .unwrap_or_else(|| "OPEN".into())
        }
        fn issue_comment(&self, repo: &str, n: &str, body: &str) -> bool {
            self.comments
                .borrow_mut()
                .push((repo.into(), n.into(), body.into()));
            true
        }
        fn issue_close(&self, repo: &str, n: &str) -> bool {
            if *self.fail_close.borrow() {
                return false;
            }
            self.closes.borrow_mut().push((repo.into(), n.into()));
            self.state
                .borrow_mut()
                .insert(format!("{repo}#{n}"), "CLOSED".into());
            true
        }
    }

    struct FakeGit;

    impl Git for FakeGit {
        fn rev_parse_short(&self, _: &Path, sha: &str) -> Option<String> {
            Some(sha.chars().take(7).collect())
        }
        fn subject_of(&self, _: &Path, sha: &str) -> Option<String> {
            Some(format!("work in {sha}"))
        }
    }

    struct FakeRepo;

    impl Repo for FakeRepo {
        fn root_with_git(&self, name: &str) -> Option<String> {
            (name == "fixture").then(|| "r".to_string())
        }
        fn all_names(&self) -> Vec<String> {
            vec!["fixture".to_string()]
        }
        fn existing_issues(&self, _: &str) -> Result<Option<crate::ports::ExistingIssues>, String> {
            Ok(None)
        }
    }

    #[derive(Default)]
    struct FakeMail {
        sent: RefCell<Vec<String>>,
        concierge: RefCell<Vec<(String, String)>>,
    }

    impl Mail for FakeMail {
        fn send_operator_note(&self, _: &str, _: &[u8]) -> bool {
            true
        }
        fn send_question(
            &self,
            _: &str,
            subject: &str,
            _: &str,
            _: &str,
            _: &[u8],
        ) -> Result<String, String> {
            self.sent.borrow_mut().push(subject.to_string());
            Ok("sp-ask1".to_string())
        }
        fn send_concierge_question(
            &self,
            _: &str,
            subject: &str,
            _: &str,
            _: &str,
            body: &[u8],
        ) -> Result<String, String> {
            self.concierge
                .borrow_mut()
                .push((subject.to_string(), String::from_utf8_lossy(body).into()));
            Ok("sp-ask2".to_string())
        }
    }

    fn drain_over(w: &World, gh: &FakeGh, mail: &FakeMail, run: &Path) -> Vec<String> {
        let d = Deps {
            bd: w,
            gh,
            git: &FakeGit,
            repo: &FakeRepo,
            mail,
            lc: w,
            co: w,
        };
        drain(&d, &ctx(run))
    }

    fn ctx(run: &Path) -> Ctx {
        Ctx {
            run: run.to_path_buf(),
            skuld_label: "scribe".into(),
        }
    }

    fn mixed_world() -> World {
        let w = World::default();
        w.bead(
            "sp-l",
            "github:fixture/testrepo#1",
            "LANDED",
            "",
            "aaaaaaa1",
            "",
        );
        w.bead(
            "sp-w",
            "github:fixture/testrepo#2",
            "DROPPED",
            "unwanted",
            "",
            "won't-fix by operator",
        );
        w.bead(
            "sp-s",
            "github:fixture/testrepo#3",
            "SUPERSEDED",
            "sp-succ",
            "",
            "",
        );
        w.bead("sp-succ", "", "LANDED", "", "bbbbbbb2", "");
        w
    }

    #[test_id(tefkxsu)]
    #[test]
    fn a_drain_reads_only_the_pending_rows_and_points_by_id_and_settles_each_issue_once() {
        let tmp = testkit::TempDir::new("gh-intake-drain-points");
        let (w, gh, mail) = (mixed_world(), FakeGh::default(), FakeMail::default());
        drain_over(&w, &gh, &mail, tmp.path());
        let kinds = w.kinds();
        assert!(
            kinds.iter().all(|k| matches!(
                k.as_str(),
                "pending" | "bead" | "show_json" | "by_ref" | "done"
            )),
            "{:?}",
            w.calls.borrow()
        );
        assert_eq!(kinds.iter().filter(|k| *k == "pending").count(), 1);
        assert_eq!(
            gh.comments.borrow().len(),
            3,
            "one comment per issue: {:?}",
            gh.comments.borrow()
        );
        let closed: Vec<String> = gh.closes.borrow().iter().map(|(_, n)| n.clone()).collect();
        assert_eq!(
            closed,
            ["1", "3"],
            "the won't-fix is reported but its issue stays open"
        );
        assert!(w.rows.borrow().is_empty(), "every row is done");
        assert!(mail.sent.borrow().is_empty());
        let (before, comments) = (w.calls.borrow().len(), gh.comments.borrow().len());
        drain_over(&w, &gh, &mail, tmp.path());
        assert_eq!(
            gh.comments.borrow().len(),
            comments,
            "a second drain does nothing"
        );
        assert_eq!(
            w.calls.borrow().len(),
            before + 1,
            "the second drain only asks what is pending"
        );
    }

    #[test_id(tm71586)]
    #[test]
    fn a_failed_close_leaves_the_row_pending_and_the_next_drain_closes_the_issue_once() {
        let tmp = testkit::TempDir::new("gh-intake-drain-retry");
        let w = World::default();
        w.bead(
            "sp-l",
            "github:fixture/testrepo#1",
            "LANDED",
            "",
            "aaaaaaa1",
            "",
        );
        let (gh, mail) = (FakeGh::default(), FakeMail::default());
        *gh.fail_close.borrow_mut() = true;
        drain_over(&w, &gh, &mail, tmp.path());
        assert_eq!(
            w.rows.borrow()["sp-l"].attempts,
            1,
            "the failed attempt is counted"
        );
        *gh.fail_close.borrow_mut() = false;
        drain_over(&w, &gh, &mail, tmp.path());
        assert!(w.rows.borrow().is_empty());
        assert_eq!(gh.closes.borrow().len(), 1);
        assert_eq!(
            gh.comments.borrow().len(),
            1,
            "the retry does not comment again"
        );
    }

    #[test_id(tyzlckz)]
    #[test]
    fn a_landed_closeout_comments_the_machines_merge_sha_not_the_tip_recorded_at_enqueue() {
        let tmp = testkit::TempDir::new("gh-intake-drain-sha");
        let w = World::default();
        w.bead(
            "sp-l",
            "github:fixture/testrepo#1",
            "LANDED",
            "",
            "bbbbbbb2",
            "",
        );
        w.rows.borrow_mut().get_mut("sp-l").unwrap().sha = "aaaaaaa1".into();
        let (gh, mail) = (FakeGh::default(), FakeMail::default());
        drain_over(&w, &gh, &mail, tmp.path());
        let comments = gh.comments.borrow();
        assert!(
            comments
                .iter()
                .all(|c| format!("{c:?}").contains("bbbbbbb")),
            "{comments:?}"
        );
        assert!(!comments.is_empty());
    }

    #[test_id(tehv413)]
    #[test]
    fn a_successor_still_in_flight_leaves_the_row_untouched() {
        let tmp = testkit::TempDir::new("gh-intake-drain-inflight");
        let w = World::default();
        w.bead(
            "sp-s",
            "github:fixture/testrepo#3",
            "SUPERSEDED",
            "sp-succ",
            "",
            "",
        );
        w.bead("sp-succ", "", "CERTIFIED", "", "", "");
        let (gh, mail) = (FakeGh::default(), FakeMail::default());
        drain_over(&w, &gh, &mail, tmp.path());
        assert_eq!(w.rows.borrow()["sp-s"].attempts, 0);
        assert!(gh.comments.borrow().is_empty() && mail.sent.borrow().is_empty());
    }

    #[test_id(ttojw85)]
    #[test]
    fn a_drop_with_no_named_outcome_asks_once_and_records_the_ask_on_the_row() {
        let tmp = testkit::TempDir::new("gh-intake-drain-ask");
        let w = World::default();
        w.bead(
            "sp-d",
            "github:fixture/testrepo#4",
            "DROPPED",
            "unwanted",
            "",
            "residue",
        );
        let (gh, mail) = (FakeGh::default(), FakeMail::default());
        drain_over(&w, &gh, &mail, tmp.path());
        drain_over(&w, &gh, &mail, tmp.path());
        assert_eq!(
            mail.sent.borrow().len(),
            1,
            "the recorded ask is not asked again"
        );
        assert_eq!(w.rows.borrow()["sp-d"].ask_id.as_deref(), Some("sp-ask1"));
        assert!(gh.comments.borrow().is_empty());
    }

    #[test_id(tiutoqd)]
    #[test]
    fn a_row_whose_issue_closed_on_github_closes_its_ask_by_id_and_is_done() {
        let tmp = testkit::TempDir::new("gh-intake-drain-stale-ask");
        let w = World::default();
        w.bead(
            "sp-d",
            "github:fixture/testrepo#4",
            "DROPPED",
            "unwanted",
            "",
            "residue",
        );
        w.rows.borrow_mut().get_mut("sp-d").unwrap().ask_id = Some("sp-ask1".into());
        w.show
            .borrow_mut()
            .insert("sp-ask1".into(), serde_json::json!({"status": "open"}));
        let (gh, mail) = (FakeGh::default(), FakeMail::default());
        gh.state
            .borrow_mut()
            .insert("fixture/testrepo#4".into(), "CLOSED".into());
        drain_over(&w, &gh, &mail, tmp.path());
        assert!(
            w.calls.borrow().iter().any(|c| c == "close(sp-ask1)"),
            "{:?}",
            w.calls.borrow()
        );
        assert!(w.rows.borrow().is_empty());
        assert!(
            gh.comments.borrow().is_empty(),
            "an issue closed elsewhere is not commented on"
        );
    }

    #[test_id(trfuuwy)]
    #[test]
    fn a_closeout_for_a_bead_with_no_github_reference_posts_nothing() {
        let tmp = testkit::TempDir::new("gh-intake-closeout-no-ref");
        let w = World::default();
        w.bead("sp-b", "", "LANDED", "", "deadbeef", "");
        let gh = FakeGh::default();
        let d = Deps {
            bd: &w,
            gh: &gh,
            git: &FakeGit,
            repo: &FakeRepo,
            mail: &FakeMail::default(),
            lc: &w,
            co: &w,
        };
        let log = gh_issue_closeout(&d, &ctx(tmp.path()), "sp-b", "deadbeef", Path::new("r"));
        assert!(log.is_empty() && gh.comments.borrow().is_empty());
    }

    const SHARED: &str = "github:fixture/testrepo#9";

    /// A request and the two items drafted from it, all on one issue; only `sp-a` has landed.
    fn drafted_world() -> World {
        let w = World::default();
        w.bead("sp-a", SHARED, "LANDED", "", "aaaaaaa1111", "");
        w.bead("sp-b", SHARED, "CERTIFIED", "", "", "");
        w.bead("sp-r", SHARED, "READY", "", "", "");
        w.show.borrow_mut().get_mut("sp-r").unwrap()["labels"] =
            serde_json::json!(["scribe", "repo:fixture"]);
        w
    }

    fn block(short: &str, sha: &str) -> String {
        format!(
            "Fixed in {short} (work in {sha})\n\nhttps://github.com/fixture/testrepo/commit/{sha}"
        )
    }

    fn bodies(gh: &FakeGh) -> Vec<String> {
        gh.comments
            .borrow()
            .iter()
            .map(|(_, _, body)| body.clone())
            .collect()
    }

    #[test_id(twf1u58)]
    #[test]
    fn two_drafts_the_first_landing_comments_and_leaves_the_issue_open() {
        let tmp = testkit::TempDir::new("gh-intake-siblings-first");
        let (w, gh, mail) = (drafted_world(), FakeGh::default(), FakeMail::default());
        drain_over(&w, &gh, &mail, tmp.path());
        assert!(gh.closes.borrow().is_empty(), "{:?}", gh.closes.borrow());
        let left = format!(
            "{}\n\n1 of 2 items landed; this issue closes when the rest land.",
            block("aaaaaaa", "aaaaaaa1111")
        );
        assert_eq!(bodies(&gh), [left]);
        assert!(w.rows.borrow().is_empty(), "the row is done, not retried");
    }

    #[test_id(t3zv3i8)]
    #[test]
    fn the_second_landing_closes_the_issue_naming_both_commits() {
        let tmp = testkit::TempDir::new("gh-intake-siblings-second");
        let (w, gh, mail) = (drafted_world(), FakeGh::default(), FakeMail::default());
        drain_over(&w, &gh, &mail, tmp.path());
        w.bead("sp-b", SHARED, "LANDED", "", "bbbbbbb2222", "");
        drain_over(&w, &gh, &mail, tmp.path());
        assert_eq!(
            *gh.closes.borrow(),
            [("fixture/testrepo".to_string(), "9".to_string())]
        );
        let bodies = bodies(&gh);
        assert_eq!(bodies.len(), 2, "{bodies:?}");
        assert_eq!(
            bodies[1],
            format!(
                "{}\n\n{}",
                block("aaaaaaa", "aaaaaaa1111"),
                block("bbbbbbb", "bbbbbbb2222")
            )
        );
        assert!(w.rows.borrow().is_empty());
    }

    #[test_id(taqpqy2)]
    #[test]
    fn a_superseded_item_whose_successor_shares_the_issue_is_counted_once() {
        let tmp = testkit::TempDir::new("gh-intake-siblings-count");
        let (w, gh, mail) = (drafted_world(), FakeGh::default(), FakeMail::default());
        w.bead("sp-c", SHARED, "SUPERSEDED", "sp-succ", "", "");
        w.bead("sp-succ", SHARED, "LANDED", "", "ccccccc3333", "");
        w.rows.borrow_mut().retain(|id, _| id == "sp-a");
        drain_over(&w, &gh, &mail, tmp.path());
        let bodies = bodies(&gh);
        assert!(bodies[0].contains("\n\n2 of 3 items landed;"), "{bodies:?}");
    }

    #[test_id(tyg7ho0)]
    #[test]
    fn a_repeated_closeout_of_a_left_open_item_neither_comments_nor_closes() {
        let tmp = testkit::TempDir::new("gh-intake-siblings-repeat");
        let (w, gh, mail) = (drafted_world(), FakeGh::default(), FakeMail::default());
        let d = Deps {
            bd: &w,
            gh: &gh,
            git: &FakeGit,
            repo: &FakeRepo,
            mail: &mail,
            lc: &w,
            co: &w,
        };
        gh_issue_closeout(&d, &ctx(tmp.path()), "sp-a", "aaaaaaa1111", Path::new("r"));
        w.bead("sp-b", SHARED, "LANDED", "", "bbbbbbb2222", "");
        w.rows.borrow_mut().remove("sp-b");
        drain(&d, &ctx(tmp.path()));
        assert_eq!(gh.comments.borrow().len(), 1);
        assert!(
            gh.closes.borrow().is_empty(),
            "the close belongs to the later landing"
        );
        assert!(w.rows.borrow().is_empty());
    }

    #[test_id(tirdmq4)]
    #[test]
    fn a_superseded_sibling_names_its_successors_commit_once_and_a_dropped_one_names_none() {
        let tmp = testkit::TempDir::new("gh-intake-siblings-settled");
        let (w, gh, mail) = (drafted_world(), FakeGh::default(), FakeMail::default());
        w.bead("sp-b", SHARED, "SUPERSEDED", "sp-succ", "", "");
        w.bead(
            "sp-c",
            SHARED,
            "DROPPED",
            "unwanted",
            "",
            "won't-fix by operator",
        );
        w.bead("sp-succ", SHARED, "LANDED", "", "bbbbbbb2222", "");
        w.rows.borrow_mut().retain(|id, _| id == "sp-a");
        drain_over(&w, &gh, &mail, tmp.path());
        assert_eq!(
            bodies(&gh),
            [format!(
                "{}\n\n{}",
                block("aaaaaaa", "aaaaaaa1111"),
                block("bbbbbbb", "bbbbbbb2222")
            )]
        );
        assert_eq!(gh.closes.borrow().len(), 1);
    }

    #[test_id(ttvarec)]
    #[test]
    fn a_single_bead_closes_with_the_one_commit_comment() {
        let tmp = testkit::TempDir::new("gh-intake-siblings-none");
        let (w, gh, mail) = (World::default(), FakeGh::default(), FakeMail::default());
        w.bead("sp-a", SHARED, "LANDED", "", "aaaaaaa1111", "");
        drain_over(&w, &gh, &mail, tmp.path());
        assert_eq!(bodies(&gh), [block("aaaaaaa", "aaaaaaa1111")]);
        assert_eq!(gh.closes.borrow().len(), 1);
    }

    #[test_id(trm6p9f)]
    #[test]
    fn an_unreadable_sibling_lookup_closes_nothing() {
        let without_self = vec![crate::store::KnownRef {
            id: "sp-b".into(),
            ext_ref: SHARED.into(),
            labels: Vec::new(),
        }];
        for answer in [
            Err("store down".to_string()),
            Ok(without_self),
            Ok(Vec::new()),
        ] {
            let tmp = testkit::TempDir::new("gh-intake-siblings-unreadable");
            let (w, gh, mail) = (drafted_world(), FakeGh::default(), FakeMail::default());
            *w.by_ref_answer.borrow_mut() = Some(answer.clone());
            let log = drain_over(&w, &gh, &mail, tmp.path());
            assert!(
                gh.closes.borrow().is_empty() && gh.comments.borrow().is_empty(),
                "{answer:?}"
            );
            assert_eq!(w.rows.borrow()["sp-a"].attempts, 1, "{answer:?}");
            assert!(
                log.iter().any(|l| l.starts_with(&format!(
                    "gh-closeout sp-a: siblings of {SHARED} unreadable ("
                ))),
                "{log:?}"
            );
        }
    }

    /// `drafted_world` with `sp-a` dropped under `close_reason` instead of landed.
    fn dropped_world(close_reason: &str) -> World {
        let w = drafted_world();
        w.bead("sp-a", SHARED, "DROPPED", "unwanted", "", close_reason);
        w
    }

    const REQUEST_REF: &str = "github:o/r#7";

    /// A Skuld-labelled request on `REQUEST_REF`, settled as `state`, with a pending row; when
    /// `through_bead` it carries the record `bead file --for skuld` leaves at filing.
    fn request_world(
        through_bead: bool,
        state: &str,
        reason: &str,
        close_reason: &str,
        item_working: bool,
    ) -> World {
        let w = World::default();
        w.bead("sp-req", REQUEST_REF, state, reason, "", close_reason);
        w.show.borrow_mut().insert(
            "sp-req".into(),
            serde_json::json!({
                "external_ref": REQUEST_REF,
                "close_reason": close_reason,
                "labels": ["scribe", "repo:fixture"],
                "metadata": if through_bead {
                    serde_json::json!({ bead::FILED_THROUGH_BEAD_KEY: "true" })
                } else {
                    serde_json::json!({})
                },
            }),
        );
        if state == "SUPERSEDED" {
            w.bead("sp-new", "", "DONE", "", "", "");
        }
        if item_working {
            w.bead("sp-item", REQUEST_REF, "WORKING", "", "", "");
        }
        w
    }

    #[test_id(tw9m4lc)]
    #[test]
    fn a_request_filed_through_bead_settles_silently_and_the_intakes_own_request_closes_out_as_before(
    ) {
        let cases = [
            ("SUPERSEDED", "sp-new", "", false),
            (
                "DROPPED",
                "unwanted",
                "moot: the importer was removed",
                false,
            ),
            ("DROPPED", "unwanted", "won't-fix by operator", false),
            (
                "DROPPED",
                "unwanted",
                "moot: the importer was removed",
                true,
            ),
        ];
        for (n, (state, reason, close_reason, item)) in cases.into_iter().enumerate() {
            let tmp = testkit::TempDir::new("gh-intake-settle-request");
            let (w, gh, mail) = (
                request_world(true, state, reason, close_reason, item),
                FakeGh::default(),
                FakeMail::default(),
            );
            drain_over(&w, &gh, &mail, tmp.path());
            assert!(bodies(&gh).is_empty(), "{n}: {:?}", bodies(&gh));
            assert!(gh.closes.borrow().is_empty(), "{n}");
            assert!(mail.sent.borrow().is_empty(), "{n}");
            assert!(w.rows.borrow().is_empty(), "{n}: the row is removed");

            let tmp = testkit::TempDir::new("gh-intake-settle-intake-request");
            let (w, gh, mail) = (
                request_world(false, state, reason, close_reason, item),
                FakeGh::default(),
                FakeMail::default(),
            );
            drain_over(&w, &gh, &mail, tmp.path());
            let said = bodies(&gh).join("\n");
            match n {
                0 => assert!(!mail.sent.borrow().is_empty(), "asked: {said}"),
                1 => {
                    assert!(said.contains("No longer applicable"), "{said}");
                    assert_eq!(gh.closes.borrow().len(), 1);
                }
                2 => {
                    assert!(said.contains("Will not be fixed"), "{said}");
                    assert!(gh.closes.borrow().is_empty());
                }
                _ => assert!(
                    said.contains("1 of 2 items settled; this issue closes when the rest settle."),
                    "{said}"
                ),
            }
        }
    }

    #[test_id(tpni4eb)]
    #[test]
    fn a_bead_without_the_skuld_label_or_with_an_unreadable_row_settles_as_it_always_did() {
        let tmp = testkit::TempDir::new("gh-intake-settle-unmarked");
        let (w, gh, mail) = (
            request_world(true, "DROPPED", "unwanted", "moot: gone", false),
            FakeGh::default(),
            FakeMail::default(),
        );
        w.show.borrow_mut().get_mut("sp-req").unwrap()["labels"] =
            serde_json::json!(["repo:fixture"]);
        drain_over(&w, &gh, &mail, tmp.path());
        assert!(
            bodies(&gh).join("").contains("No longer applicable"),
            "{:?}",
            bodies(&gh)
        );
        let tmp = testkit::TempDir::new("gh-intake-settle-unreadable");
        let (w, gh, mail) = (
            request_world(true, "DROPPED", "unwanted", "moot: gone", false),
            FakeGh::default(),
            FakeMail::default(),
        );
        w.show.borrow_mut().remove("sp-req");
        drain_over(&w, &gh, &mail, tmp.path());
        assert!(
            !w.rows.borrow().is_empty(),
            "the unreadable row is retried, not dropped silently"
        );
    }

    #[test_id(tn3ckel)]
    #[test]
    fn a_moot_item_with_a_sibling_in_flight_comments_and_leaves_the_issue_open() {
        let tmp = testkit::TempDir::new("gh-intake-settle-moot-inflight");
        let (w, gh, mail) = (
            dropped_world("moot: the importer was removed"),
            FakeGh::default(),
            FakeMail::default(),
        );
        drain_over(&w, &gh, &mail, tmp.path());
        assert!(gh.closes.borrow().is_empty(), "{:?}", gh.closes.borrow());
        let part = "No longer applicable: the importer was removed\n\n1 of 2 items settled; this issue closes when the rest settle.";
        assert_eq!(bodies(&gh), [part]);
        assert!(w.rows.borrow().is_empty(), "the row is done, not retried");
    }

    #[test_id(tnm3vxv)]
    #[test]
    fn a_last_wont_fix_closes_the_issue_naming_the_earlier_landing() {
        let tmp = testkit::TempDir::new("gh-intake-settle-wontfix-last");
        let (w, gh, mail) = (drafted_world(), FakeGh::default(), FakeMail::default());
        drain_over(&w, &gh, &mail, tmp.path());
        w.bead(
            "sp-b",
            SHARED,
            "DROPPED",
            "unwanted",
            "",
            "won't-fix by operator",
        );
        drain_over(&w, &gh, &mail, tmp.path());
        assert_eq!(
            *gh.closes.borrow(),
            [("fixture/testrepo".to_string(), "9".to_string())]
        );
        let last = format!(
            "Will not be fixed — decided by operator.\n\n{}",
            block("aaaaaaa", "aaaaaaa1111")
        );
        assert_eq!(bodies(&gh).last(), Some(&last));
        assert!(w.rows.borrow().is_empty());
    }

    #[test_id(ttfewdp)]
    #[test]
    fn a_last_unnamed_drop_closes_the_issue_naming_the_earlier_landing_without_asking() {
        let tmp = testkit::TempDir::new("gh-intake-settle-broken-last");
        let (w, gh, mail) = (drafted_world(), FakeGh::default(), FakeMail::default());
        drain_over(&w, &gh, &mail, tmp.path());
        w.bead("sp-b", SHARED, "DROPPED", "unwanted", "", "residue");
        drain_over(&w, &gh, &mail, tmp.path());
        assert!(mail.sent.borrow().is_empty(), "{:?}", mail.sent.borrow());
        assert_eq!(gh.closes.borrow().len(), 1);
        assert_eq!(bodies(&gh).last(), Some(&block("aaaaaaa", "aaaaaaa1111")));
        assert!(w.rows.borrow().is_empty());
    }

    #[test_id(t55ixhh)]
    #[test]
    fn an_unnamed_drop_with_a_sibling_in_flight_is_silent_and_the_later_landing_closes() {
        let tmp = testkit::TempDir::new("gh-intake-settle-broken-first");
        let (w, gh, mail) = (
            dropped_world("residue"),
            FakeGh::default(),
            FakeMail::default(),
        );
        drain_over(&w, &gh, &mail, tmp.path());
        assert!(mail.sent.borrow().is_empty(), "{:?}", mail.sent.borrow());
        assert!(gh.comments.borrow().is_empty() && gh.closes.borrow().is_empty());
        assert!(w.rows.borrow().is_empty(), "the row is done, not retried");
        w.bead("sp-b", SHARED, "LANDED", "", "bbbbbbb2222", "");
        drain_over(&w, &gh, &mail, tmp.path());
        assert_eq!(gh.closes.borrow().len(), 1);
        assert_eq!(bodies(&gh), [block("bbbbbbb", "bbbbbbb2222")]);
    }

    fn assert_unreadable_siblings_say_and_ask_nothing(close_reason: &str) {
        let tmp = testkit::TempDir::new("gh-intake-settle-unreadable");
        let (w, gh, mail) = (
            dropped_world(close_reason),
            FakeGh::default(),
            FakeMail::default(),
        );
        *w.by_ref_answer.borrow_mut() = Some(Err("store down".to_string()));
        let log = drain_over(&w, &gh, &mail, tmp.path());
        assert!(
            gh.closes.borrow().is_empty() && gh.comments.borrow().is_empty(),
            "{:?} {:?}",
            gh.closes.borrow(),
            bodies(&gh)
        );
        assert!(mail.sent.borrow().is_empty(), "{:?}", mail.sent.borrow());
        assert_eq!(w.rows.borrow()["sp-a"].attempts, 1);
        assert!(
            log.iter().any(|l| l.starts_with(&format!(
                "gh-closeout sp-a: siblings of {SHARED} unreadable ("
            ))),
            "{log:?}"
        );
    }

    #[test_id(topfq2b)]
    #[test]
    fn an_unreadable_sibling_lookup_on_a_moot_row_says_nothing() {
        assert_unreadable_siblings_say_and_ask_nothing("moot: the importer was removed");
    }

    #[test_id(tbjds9b)]
    #[test]
    fn an_unreadable_sibling_lookup_on_an_unnamed_drop_asks_nothing() {
        assert_unreadable_siblings_say_and_ask_nothing("residue");
    }

    #[test_id(t7cfj6q)]
    #[test]
    fn items_settling_in_one_drain_close_the_issue_once_and_name_each_commit_once() {
        for first in [
            ("LANDED", "aaaaaaa1111", ""),
            ("DROPPED", "", "moot: the importer was removed"),
        ] {
            let tmp = testkit::TempDir::new("gh-intake-settle-same-drain");
            let (w, gh, mail) = (drafted_world(), FakeGh::default(), FakeMail::default());
            w.bead("sp-a", SHARED, first.0, "", first.1, first.2);
            w.bead(
                "sp-b",
                SHARED,
                "DROPPED",
                "unwanted",
                "",
                "moot: the exporter was removed",
            );
            drain_over(&w, &gh, &mail, tmp.path());
            assert_eq!(gh.closes.borrow().len(), 1, "{first:?}");
            let named = bodies(&gh)
                .iter()
                .filter(|b| b.contains("Fixed in aaaaaaa"))
                .count();
            assert_eq!(
                named,
                usize::from(first.0 == "LANDED"),
                "{first:?}: {:?}",
                bodies(&gh)
            );
            assert!(w.rows.borrow().is_empty(), "{first:?}");
        }
    }

    #[test_id(t2c2q88)]
    #[test]
    fn a_last_unnamed_drop_beside_a_moot_item_closes_without_an_empty_comment() {
        let tmp = testkit::TempDir::new("gh-intake-settle-broken-moot");
        let (w, gh, mail) = (
            dropped_world("moot: the importer was removed"),
            FakeGh::default(),
            FakeMail::default(),
        );
        drain_over(&w, &gh, &mail, tmp.path());
        assert!(gh.closes.borrow().is_empty(), "{:?}", gh.closes.borrow());
        w.bead("sp-b", SHARED, "DROPPED", "unwanted", "", "residue");
        drain_over(&w, &gh, &mail, tmp.path());
        assert_eq!(gh.closes.borrow().len(), 1);
        assert_eq!(gh.comments.borrow().len(), 1, "{:?}", bodies(&gh));
        assert!(w.rows.borrow().is_empty() && mail.sent.borrow().is_empty());
    }

    /// `drafted_world` with `sp-a` superseded by `sp-c`, itself dropped under `close_reason`.
    fn superseded_pair_world(close_reason: &str) -> World {
        let w = drafted_world();
        w.bead("sp-a", SHARED, "SUPERSEDED", "sp-c", "", "");
        w.bead("sp-c", SHARED, "DROPPED", "unwanted", "", close_reason);
        w
    }

    #[test_id(trvjqlo)]
    #[test]
    fn a_superseded_pair_with_a_sibling_in_flight_is_counted_once_and_posts_one_comment() {
        let tmp = testkit::TempDir::new("gh-intake-settle-superseded-pair");
        let (w, gh, mail) = (
            superseded_pair_world("won't-fix by operator"),
            FakeGh::default(),
            FakeMail::default(),
        );
        drain_over(&w, &gh, &mail, tmp.path());
        let bodies = bodies(&gh);
        assert_eq!(bodies.len(), 1, "{bodies:?}");
        assert!(
            bodies[0]
                .ends_with("\n\n1 of 2 items settled; this issue closes when the rest settle."),
            "{bodies:?}"
        );
        assert!(gh.closes.borrow().is_empty(), "{:?}", gh.closes.borrow());
        assert!(w.rows.borrow().is_empty(), "both rows are done");
    }

    #[test_id(tpaz83y)]
    #[test]
    fn a_superseded_pair_settling_last_posts_one_outcome_and_closes_once() {
        let tmp = testkit::TempDir::new("gh-intake-settle-superseded-pair-last");
        let (w, gh, mail) = (
            superseded_pair_world("moot: the importer was removed"),
            FakeGh::default(),
            FakeMail::default(),
        );
        w.bead("sp-b", SHARED, "LANDED", "", "bbbbbbb2222", "");
        drain_over(&w, &gh, &mail, tmp.path());
        let outcome = format!(
            "No longer applicable: the importer was removed\n\n{}",
            block("bbbbbbb", "bbbbbbb2222")
        );
        assert_eq!(bodies(&gh), [outcome]);
        assert_eq!(gh.closes.borrow().len(), 1);
        assert!(w.rows.borrow().is_empty());
    }

    #[test_id(tc7wfxs)]
    #[test]
    fn a_supersede_after_its_successor_settled_closes_the_issue_without_a_second_comment() {
        let tmp = testkit::TempDir::new("gh-intake-settle-successor-first");
        let (w, gh, mail) = (
            superseded_pair_world("moot: the importer was removed"),
            FakeGh::default(),
            FakeMail::default(),
        );
        w.show.borrow_mut().remove("sp-b");
        w.bead("sp-a", SHARED, "CERTIFIED", "", "", "");
        w.rows.borrow_mut().remove("sp-a");
        w.rows.borrow_mut().remove("sp-b");
        drain_over(&w, &gh, &mail, tmp.path());
        let part = "No longer applicable: the importer was removed\n\n1 of 2 items settled; this issue closes when the rest settle.";
        assert_eq!(bodies(&gh), [part]);
        assert!(gh.closes.borrow().is_empty(), "{:?}", gh.closes.borrow());
        w.bead("sp-a", SHARED, "SUPERSEDED", "sp-c", "", "");
        drain_over(&w, &gh, &mail, tmp.path());
        assert_eq!(gh.closes.borrow().len(), 1);
        assert_eq!(bodies(&gh), [part]);
        assert!(w.rows.borrow().is_empty());
    }

    /// Three items on one issue, the last of `edges`' roles dropped as moot, drained in each of
    /// the six orders: the fake drains rows in id order, so the ids spell the order.
    fn assert_one_comment_in_every_drain_order(edges: [(char, char); 2]) {
        for order in ["abc", "acb", "bac", "bca", "cab", "cba"] {
            let tmp = testkit::TempDir::new("gh-intake-settle-supersede-three");
            let (w, gh, mail) = (World::default(), FakeGh::default(), FakeMail::default());
            let id = |role: char| format!("sp-{}", order.find(role).unwrap());
            for (from, to) in edges {
                w.bead(&id(from), SHARED, "SUPERSEDED", &id(to), "", "");
            }
            w.bead(
                &id('c'),
                SHARED,
                "DROPPED",
                "unwanted",
                "",
                "moot: the importer was removed",
            );
            drain_over(&w, &gh, &mail, tmp.path());
            assert_eq!(
                bodies(&gh),
                ["No longer applicable: the importer was removed"],
                "order {order}"
            );
            assert_eq!(gh.closes.borrow().len(), 1, "order {order}");
            assert!(w.rows.borrow().is_empty(), "order {order}");
        }
    }

    #[test_id(tfmlzgu)]
    #[test]
    fn a_supersede_chain_of_three_posts_one_comment_in_every_drain_order() {
        assert_one_comment_in_every_drain_order([('a', 'b'), ('b', 'c')]);
    }

    #[test_id(tmf2o3p)]
    #[test]
    fn a_supersede_fan_in_of_three_posts_one_comment_in_every_drain_order() {
        assert_one_comment_in_every_drain_order([('a', 'c'), ('b', 'c')]);
    }

    #[test_id(ttrx4y8)]
    #[test]
    fn a_supersede_through_an_item_off_the_issue_posts_one_comment_in_either_drain_order() {
        for (a, c) in [("sp-a", "sp-b"), ("sp-b", "sp-a")] {
            let tmp = testkit::TempDir::new("gh-intake-settle-supersede-off-issue");
            let (w, gh, mail) = (World::default(), FakeGh::default(), FakeMail::default());
            w.bead(a, SHARED, "SUPERSEDED", "sp-x", "", "");
            w.bead("sp-x", "", "SUPERSEDED", c, "", "");
            w.bead(
                c,
                SHARED,
                "DROPPED",
                "unwanted",
                "",
                "moot: the importer was removed",
            );
            drain_over(&w, &gh, &mail, tmp.path());
            assert_eq!(
                bodies(&gh),
                ["No longer applicable: the importer was removed"],
                "A {a}, C {c}"
            );
            assert_eq!(gh.closes.borrow().len(), 1, "A {a}, C {c}");
            assert!(w.rows.borrow().is_empty(), "A {a}, C {c}");
        }
    }

    #[test_id(tfumwz8)]
    #[test]
    fn an_item_superseded_through_an_item_off_the_issue_is_counted_once_while_in_flight() {
        let tmp = testkit::TempDir::new("gh-intake-settle-supersede-off-issue-flight");
        let (w, gh, mail) = (World::default(), FakeGh::default(), FakeMail::default());
        w.bead("sp-a", SHARED, "SUPERSEDED", "sp-x", "", "");
        w.bead("sp-x", "", "SUPERSEDED", "sp-c", "", "");
        w.bead("sp-c", SHARED, "CERTIFIED", "", "", "");
        w.bead(
            "sp-b",
            SHARED,
            "DROPPED",
            "unwanted",
            "",
            "moot: the exporter was removed",
        );
        drain_over(&w, &gh, &mail, tmp.path());
        let part = "No longer applicable: the exporter was removed\n\n1 of 2 items settled; this issue closes when the rest settle.";
        assert_eq!(bodies(&gh), [part]);
        assert!(gh.closes.borrow().is_empty(), "{:?}", gh.closes.borrow());
    }

    #[test_id(tlqy9ij)]
    #[test]
    fn a_supersede_cycle_off_the_issue_ends_the_walk() {
        let tmp = testkit::TempDir::new("gh-intake-settle-supersede-off-issue-cycle");
        let (w, gh, mail) = (World::default(), FakeGh::default(), FakeMail::default());
        w.bead("sp-a", SHARED, "SUPERSEDED", "sp-x", "", "");
        w.bead("sp-x", "", "SUPERSEDED", "sp-y", "", "");
        w.bead("sp-y", "", "SUPERSEDED", "sp-x", "", "");
        drain_over(&w, &gh, &mail, tmp.path());
        assert_eq!(mail.sent.borrow().len(), 1, "{:?}", mail.sent.borrow());
        assert!(gh.comments.borrow().is_empty() && gh.closes.borrow().is_empty());
    }

    #[test_id(thwyhtf)]
    #[test]
    fn drops_that_no_supersede_joins_each_post_their_own_comment() {
        let tmp = testkit::TempDir::new("gh-intake-settle-unjoined-drops");
        let (w, gh, mail) = (World::default(), FakeGh::default(), FakeMail::default());
        w.bead(
            "sp-a",
            SHARED,
            "DROPPED",
            "unwanted",
            "",
            "moot: the importer was removed",
        );
        w.bead(
            "sp-b",
            SHARED,
            "DROPPED",
            "unwanted",
            "",
            "moot: the exporter was removed",
        );
        drain_over(&w, &gh, &mail, tmp.path());
        assert_eq!(
            bodies(&gh),
            [
                "No longer applicable: the importer was removed",
                "No longer applicable: the exporter was removed"
            ]
        );
    }

    #[test_id(trnu059)]
    #[test]
    fn a_successor_off_the_issue_that_has_posted_does_not_silence_the_issues_comment() {
        let tmp = testkit::TempDir::new("gh-intake-settle-successor-elsewhere");
        let (w, gh, mail) = (drafted_world(), FakeGh::default(), FakeMail::default());
        w.bead("sp-a", SHARED, "SUPERSEDED", "sp-succ", "", "");
        w.bead(
            "sp-succ",
            "",
            "DROPPED",
            "unwanted",
            "",
            "moot: the importer was removed",
        );
        run_state::reported_write(tmp.path(), "sp-succ");
        drain_over(&w, &gh, &mail, tmp.path());
        assert_eq!(bodies(&gh).len(), 1, "{:?}", bodies(&gh));
    }

    #[test_id(thbti1p)]
    #[test]
    fn a_failed_close_of_a_last_unnamed_drop_is_retried_without_a_second_comment() {
        let tmp = testkit::TempDir::new("gh-intake-settle-broken-retry");
        let (w, gh, mail) = (drafted_world(), FakeGh::default(), FakeMail::default());
        drain_over(&w, &gh, &mail, tmp.path());
        w.bead("sp-b", SHARED, "DROPPED", "unwanted", "", "residue");
        *gh.fail_close.borrow_mut() = true;
        drain_over(&w, &gh, &mail, tmp.path());
        assert_eq!(w.rows.borrow()["sp-b"].attempts, 1);
        *gh.fail_close.borrow_mut() = false;
        drain_over(&w, &gh, &mail, tmp.path());
        assert!(w.rows.borrow().is_empty() && mail.sent.borrow().is_empty());
        assert_eq!(gh.closes.borrow().len(), 1);
        assert_eq!(
            gh.comments.borrow().len(),
            2,
            "one per settlement: {:?}",
            bodies(&gh)
        );
    }

    #[test_id(t0j0p4o)]
    #[test]
    fn unnamed_drops_sharing_an_issue_that_nothing_closes_ask_the_operator_once() {
        for superseded in [false, true] {
            let tmp = testkit::TempDir::new("gh-intake-settle-two-broken");
            let (w, gh, mail) = (
                dropped_world("residue"),
                FakeGh::default(),
                FakeMail::default(),
            );
            w.bead("sp-b", SHARED, "DROPPED", "unwanted", "", "residue");
            if superseded {
                w.bead("sp-a", SHARED, "SUPERSEDED", "sp-b", "", "");
            }
            drain_over(&w, &gh, &mail, tmp.path());
            drain_over(&w, &gh, &mail, tmp.path());
            assert_eq!(
                mail.sent.borrow().len(),
                1,
                "superseded {superseded}: {:?}",
                mail.sent.borrow()
            );
            let rows: Vec<Option<String>> =
                w.rows.borrow().values().map(|r| r.ask_id.clone()).collect();
            assert_eq!(
                rows,
                [Some("sp-ask1".to_string())],
                "superseded {superseded}"
            );
        }
    }

    const PICTURED: &str = "github:o/r#9";
    const SHOT_A: &str = "https://example.test/a.png";
    const SHOT_B: &str = "https://example.test/b.png";

    /// An issue embedding `shots`, its Skuld request, and one landed item per entry of `items`,
    /// each naming the shots it lists; no verdict is recorded on any.
    fn pictured_world(shots: &[&str], items: &[(&str, &[&str])]) -> World {
        let w = World::default();
        w.bead("sp-req", PICTURED, "OPEN", "", "", "");
        let issue: String = shots.iter().map(|s| format!("![shot]({s})\n")).collect();
        w.describe("sp-req", &issue, None, &["scribe"]);
        for (id, named) in items {
            w.bead(id, PICTURED, "LANDED", "", &format!("{id}-merge"), "");
            let desc: String = named.iter().map(|s| format!("match {s}\n")).collect();
            w.describe(id, &desc, Some("sp-req"), &[]);
            w.beads.borrow_mut().get_mut(*id).unwrap().tip = format!("{id}-tip");
        }
        w
    }

    impl World {
        fn describe(&self, id: &str, desc: &str, drafted_by: Option<&str>, labels: &[&str]) {
            let mut show = self.show.borrow_mut();
            let row = show.get_mut(id).unwrap();
            row["description"] = desc.into();
            if let Some(r) = drafted_by {
                row["metadata"] = serde_json::json!({ bead::DRAFTED_BY_KEY: r });
            }
            if !labels.is_empty() {
                row["labels"] = serde_json::json!(labels);
            }
        }
        fn record(&self, id: &str, matched: Matched) {
            self.beads.borrow_mut().get_mut(id).unwrap().matched = matched;
        }
        fn passed(&self, id: &str) {
            self.record(id, Matched::Passed(format!("{id}-tip")));
        }
    }

    #[test_id(t5ja8ng)]
    #[test]
    fn an_issue_whose_image_has_no_match_stays_open_with_one_comment_and_one_ask() {
        let tmp = testkit::TempDir::new("gh-intake-unmatched");
        let w = pictured_world(&[SHOT_A], &[("sp-i", &[SHOT_A])]);
        let (gh, mail) = (FakeGh::default(), FakeMail::default());
        drain_over(&w, &gh, &mail, tmp.path());
        assert!(gh.closes.borrow().is_empty());
        {
            let comments = gh.comments.borrow();
            assert_eq!(comments.len(), 1, "{comments:?}");
            assert!(comments[0].2.contains(SHOT_A), "{comments:?}");
        }
        {
            let asks = mail.concierge.borrow();
            assert_eq!(asks.len(), 1);
            assert!(
                asks[0].0.contains(PICTURED) && asks[0].1.contains("sp-i"),
                "{asks:?}"
            );
        }
        assert!(
            w.rows.borrow().contains_key("sp-i"),
            "the row stays pending"
        );
        drain_over(&w, &gh, &mail, tmp.path());
        assert_eq!(gh.comments.borrow().len(), 1, "no second comment");
        assert_eq!(mail.concierge.borrow().len(), 1, "no second ask");
        assert!(gh.closes.borrow().is_empty());
        assert_eq!(w.rows.borrow()["sp-i"].attempts, 0);
        w.passed("sp-i");
        drain_over(&w, &gh, &mail, tmp.path());
        assert_eq!(gh.closes.borrow().len(), 1, "a later match closes it");
        assert!(w.rows.borrow().is_empty());
    }

    #[test_id(tevj3il)]
    #[test]
    fn an_issue_whose_only_image_is_matched_closes_with_the_one_commit_comment() {
        let tmp = testkit::TempDir::new("gh-intake-matched");
        let w = pictured_world(&[SHOT_A], &[("sp-i", &[SHOT_A])]);
        w.passed("sp-i");
        let (gh, mail) = (FakeGh::default(), FakeMail::default());
        drain_over(&w, &gh, &mail, tmp.path());
        assert_eq!(gh.closes.borrow().len(), 1);
        let comments = gh.comments.borrow();
        assert_eq!(comments.len(), 1);
        assert!(
            comments[0].2.starts_with("Fixed in sp-i-me"),
            "{comments:?}"
        );
        assert!(mail.concierge.borrow().is_empty());
    }

    #[test_id(teniucb)]
    #[test]
    fn two_items_each_naming_one_image_close_the_issue_once_both_are_matched() {
        let tmp = testkit::TempDir::new("gh-intake-two-images");
        let w = pictured_world(
            &[SHOT_A, SHOT_B],
            &[("sp-i", &[SHOT_A]), ("sp-j", &[SHOT_B])],
        );
        let (gh, mail) = (FakeGh::default(), FakeMail::default());
        w.passed("sp-i");
        drain_over(&w, &gh, &mail, tmp.path());
        assert!(
            gh.closes.borrow().is_empty(),
            "the second image has no match"
        );
        assert!(gh
            .comments
            .borrow()
            .iter()
            .all(|c| c.2.contains(SHOT_B) && !c.2.contains(SHOT_A)));
        w.passed("sp-j");
        drain_over(&w, &gh, &mail, tmp.path());
        assert_eq!(gh.closes.borrow().len(), 1);
        assert!(w.rows.borrow().is_empty());
    }

    #[test_id(tud0tj8)]
    #[test]
    fn an_image_no_item_names_holds_the_issue_open_and_says_so() {
        let tmp = testkit::TempDir::new("gh-intake-unnamed-image");
        let w = pictured_world(&[SHOT_A, SHOT_B], &[("sp-i", &[SHOT_A])]);
        w.passed("sp-i");
        let (gh, mail) = (FakeGh::default(), FakeMail::default());
        drain_over(&w, &gh, &mail, tmp.path());
        assert!(gh.closes.borrow().is_empty());
        let comments = gh.comments.borrow();
        assert!(
            comments[0]
                .2
                .contains(&format!("{SHOT_B}: no item names it")),
            "{comments:?}"
        );
    }

    #[test_id(t56qha4)]
    #[test]
    fn a_verdict_that_cannot_be_read_closes_nothing() {
        let tmp = testkit::TempDir::new("gh-intake-verdict-unreadable");
        let w = pictured_world(&[SHOT_A], &[("sp-i", &[SHOT_A])]);
        w.record("sp-i", Matched::Unreadable("not a tip".into()));
        let (gh, mail) = (FakeGh::default(), FakeMail::default());
        drain_over(&w, &gh, &mail, tmp.path());
        assert!(gh.closes.borrow().is_empty() && gh.comments.borrow().is_empty());
        assert!(mail.concierge.borrow().is_empty());
        assert_eq!(w.rows.borrow()["sp-i"].attempts, 1);
    }

    #[test_id(t3unecf)]
    #[test]
    fn a_verdict_recorded_for_another_tip_does_not_count() {
        let tmp = testkit::TempDir::new("gh-intake-verdict-stale");
        let w = pictured_world(&[SHOT_A], &[("sp-i", &[SHOT_A])]);
        w.record("sp-i", Matched::Passed("an-older-tip".into()));
        let (gh, mail) = (FakeGh::default(), FakeMail::default());
        drain_over(&w, &gh, &mail, tmp.path());
        assert!(gh.closes.borrow().is_empty());
    }
}
