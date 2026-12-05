//! OPENED, FAIL RED, GREEN, MERGED and CLOSED for the PRs the harness opened, read from its own
//! batch and publish records and from the PRs already tracked, each published to `pr/<repo>/<n>`,
//! whose value names the failing checks in `fail` on FAIL RED;
//! and one deploy verdict, DEPLOYED, DEPLOY FAILED or NOT LIVE, for each merge or forge tip move.
//! A merged PR's DEPLOYED is a topic, never mail, and a DEPLOYED no PR brought is told nowhere;
//! only DEPLOY FAILED and NOT LIVE are notes to the operator. Each tick asks the world
//! for one snapshot; the decision over snapshot and carried state is `decide`, which does no IO.
//! Topic: a condition, retained on `watch/pr-notify/<repo>` from a failed deploy until a later
//! one succeeds; and, for the home repo, the newest completed daily acceptance run on main when it
//! did not succeed, held as `ACCEPTANCE RED` with its failure lines until a later run succeeds. The
//! same failure lines on a later red run are the same condition; different ones replace it.

use std::collections::{BTreeMap, BTreeSet};

use runtime::event::*;
use runtime::rows::Part;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::{answers_observe, carried};
use crate::watch_topics::{self, Watched};

pub const STREAM: &str = "watch.pr-notify";
pub const TICK: EventKindTag = "pr-notify.tick";
pub const STATE: EventKindTag = "pr-notify.state";
pub const OBSERVE: &str = "pr-notify.observe";
/// A publish PR's opened, red, merged or closed, handed over by the task that saw it.
pub const PR_RESULT: EventKindTag = "publish.pr_result";
pub const OPERATOR_NOTE: &str = "operator.note";
/// Publishes the `pr/<repo>/<n>` topics its input lists.
pub const PUBLISH: &str = "pr-notify.publish";
pub const NAME: &str = "pr-notify";

const ROW_PARTS: &[Part] = &[Part::Map { name: "repos", drop: &[] }, Part::Field("watch")];

const OBSERVE_DEADLINE_MS: u64 = 120_000;
const DEADLINE_MS: u64 = 10_000;
/// How many judged commits a repo remembers, so a merge seen after its tip's verdict gets no second.
const JUDGED_KEPT: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrNotify {
    pub interval_ms: u64,
    pub deploy_giveup_secs: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tracked {
    pub status: String,
    pub title: String,
    /// When `status` was first seen.
    #[serde(default)]
    pub at: u64,
    #[serde(default)]
    pub fail: String,
    /// The PR's head branch, which says which task acts on it.
    #[serde(default)]
    pub branch: String,
}

/// A landed commit awaiting its deploy verdict; `n` is 0 when no PR carried it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Deploy {
    pub sha: String,
    pub n: u64,
    pub at: u64,
    pub title: String,
    pub beads: Vec<String>,
}

/// What one [`PR_RESULT`] carries: `result` is `opened`, `red`, `merged` or `closed`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrResult {
    pub repo: String,
    pub pr: u64,
    pub result: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub fail: String,
}

/// What hand-offs told of one PR: it refuses a repeated one, and [`carried_topics`] reads it
/// until the poll catches up.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Heard {
    pub opened: bool,
    pub red: u32,
    pub terminal: bool,
    /// The failing checks a red hand-off named; the poll may not hold that PR red yet.
    #[serde(default)]
    pub fail: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoCarry {
    pub prs: BTreeMap<u64, Tracked>,
    #[serde(default)]
    pub said: BTreeMap<u64, Heard>,
    pub deploys: Vec<Deploy>,
    /// The last forge tip seen; empty before the first.
    #[serde(default)]
    pub tip: String,
    /// Commits already given a verdict, oldest first.
    #[serde(default)]
    pub judged: Vec<String>,
    /// The failed deploy no later one has replaced.
    #[serde(default)]
    pub deploy_red: Option<Red>,
    /// The newest deploy run given a verdict, green or red.
    #[serde(default)]
    pub deploy_run_judged: u64,
    /// The newest daily acceptance run given a verdict.
    #[serde(default)]
    pub acceptance_run_judged: u64,
    /// The red daily acceptance run no later run has replaced.
    #[serde(default)]
    pub acceptance_red: Option<Red>,
}

/// `at` is when its commit was queued. `lines` are the run's failure annotations, or the one
/// saying why they could not be read.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Red {
    pub sha: String,
    pub url: String,
    pub lines: Vec<String>,
    pub at: u64,
}

impl RepoCarry {
    /// Whether `tip` is a move off the last tip seen onto a commit nothing has queued or judged.
    pub fn moved_to(&self, tip: &str) -> bool {
        !self.tip.is_empty() && self.tip != tip && !self.judged.iter().any(|s| s == tip) && !self.deploys.iter().any(|d| d.sha == tip)
    }
}

/// Carried between ticks, as the body of the latest `pr-notify.state` event; it is also the
/// question each observe asks: which tracked PRs and queued merges does the forge now settle.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Carry {
    pub repos: BTreeMap<String, RepoCarry>,
    #[serde(default)]
    pub watch: Watched,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenPr {
    pub number: u64,
    pub status: String,
    pub title: String,
    pub fail: String,
    #[serde(default)]
    pub branch: String,
}

/// What the forge said of a tracked PR that left the open list. `beads` are the `- ` bullets of
/// its body.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Final {
    pub state: String,
    pub sha: String,
    pub beads: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Run {
    pub conclusion: String,
    pub secs: u64,
    pub url: String,
    #[serde(default)]
    pub id: u64,
    /// The commit the run ran at, where the listing names it.
    #[serde(default)]
    pub sha: String,
    /// The run's failure annotations, for a run that did not succeed.
    #[serde(default)]
    pub failed: Vec<String>,
    /// Why the failure annotations could not be read; an empty `failed` then says nothing.
    #[serde(default)]
    pub unread: Option<String>,
}

/// What the deploy workflow's listing said of one commit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DeployRun {
    Completed(Run),
    NotYet,
    NoWorkflow,
}

/// One repository as the forge showed it. `open` is `None` when the forge could not be asked,
/// which is never the same as no open PRs; an absent `finals` or `runs` entry is a question the
/// forge did not answer.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoObs {
    pub open: Option<Vec<OpenPr>>,
    pub finals: BTreeMap<u64, Final>,
    pub runs: BTreeMap<String, DeployRun>,
    #[serde(default)]
    pub slug: String,
    #[serde(default)]
    pub tip: Option<String>,
    /// Per commit, the repo's own `after_landing` text, shown and never parsed.
    #[serde(default)]
    pub declared: BTreeMap<String, String>,
    /// The home repo, which gets no deploy verdict.
    #[serde(default)]
    pub home: bool,
    /// The newest completed daily acceptance run, for the home repo; `None` is a forge that did not answer.
    #[serde(default)]
    pub acceptance: Option<DeployRun>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub repos: Vec<(String, RepoObs)>,
}

/// A failed or never-live deploy, for the operator's mailbox.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Note {
    pub subject: String,
    pub body: String,
}

/// One PR's new state: `OPENED`, `FAIL RED`, `GREEN`, `MERGED`, `CLOSED`, `DEPLOYED` or
/// `DEPLOY FAILED`. `sha` is the merge commit, empty before there is one.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Change {
    pub repo: String,
    pub pr: u64,
    pub state: &'static str,
    pub sha: String,
    /// The failing check names, empty unless `state` is `FAIL RED`.
    pub fail: String,
    /// When the state began, for a change that is not a new state.
    pub since: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Said {
    pub notes: Vec<Note>,
    pub changes: Vec<Change>,
    /// The publish that takes `watch/pr-notify/<repo>` to what now holds.
    pub watch: Option<EffectSpec>,
    /// The head branch of each PR whose state changed in this pass, once each.
    pub changed_branches: Vec<String>,
}

impl Said {
    fn change(&mut self, repo: &str, pr: u64, state: &'static str, sha: &str, fail: &str) {
        self.changes.push(Change { repo: repo.into(), pr, state, sha: sha.into(), fail: fail.into(), since: None });
    }

    fn woke(&mut self, branch: &str) {
        if !branch.is_empty() && !self.changed_branches.iter().any(|b| b == branch) {
            self.changed_branches.push(branch.into());
        }
    }

    fn renamed(&mut self, repo: &str, pr: u64, fail: &str, since: u64) {
        self.changes.push(Change { repo: repo.into(), pr, state: "FAIL RED", sha: String::new(), fail: fail.into(), since: Some(since) });
    }

    /// The topics to publish as of `at`: each changed PR's latest state, since the topic keeps
    /// only one.
    pub fn topics(&self, at: u64) -> Topics {
        self.changes.iter().map(|c| topic(&c.repo, c.pr, c.state, &c.sha, c.since.unwrap_or(at), &c.fail)).collect()
    }
}

/// Each topic and its payload.
pub type Topics = BTreeMap<String, Value>;

fn topic(repo: &str, pr: u64, state: &str, sha: &str, at: u64, fail: &str) -> (String, Value) {
    (format!("pr/{repo}/{pr}"), json!({ "state": state, "sha": sha, "at": at, "fail": fail }))
}

fn open_state(status: &str) -> &'static str {
    match status {
        "red" => "FAIL RED",
        "green" => "GREEN",
        _ => "OPENED",
    }
}

/// The state of every PR the carry still tracks: those open, then those merged and awaiting
/// their deploy. A PR a hand-off has called finished is left out: its status here is stale.
pub fn carried_topics(carry: &Carry) -> Topics {
    let mut out = Topics::new();
    for (repo, rc) in &carry.repos {
        for (n, t) in &rc.prs {
            let heard = rc.said.get(n);
            if !heard.is_some_and(|h| h.terminal) {
                let (state, fail) = match heard.filter(|h| h.red > 0) {
                    Some(h) => ("FAIL RED", h.fail.as_str()),
                    None => (open_state(&t.status), if t.status == "red" { t.fail.as_str() } else { "" }),
                };
                out.extend([topic(repo, *n, state, "", t.at, fail)]);
            }
        }
        out.extend(rc.deploys.iter().filter(|d| d.n != 0).map(|d| topic(repo, d.n, "MERGED", &d.sha, d.at, "")));
    }
    out
}

/// Status and failing check names from a PR's check runs, each `(name, STATUS, CONCLUSION)`. A PR
/// with no checks is pending, and so is one with any check unfinished or not successful.
pub fn classify(checks: &[(String, String, String)]) -> (&'static str, String) {
    const BAD: [&str; 5] = ["FAILURE", "CANCELLED", "TIMED_OUT", "STALE", "ACTION_REQUIRED"];
    let bad: Vec<&str> = checks.iter().filter(|(_, _, c)| BAD.contains(&c.as_str())).map(|(n, _, _)| n.as_str()).collect();
    if checks.is_empty() {
        ("pending", String::new())
    } else if !bad.is_empty() {
        ("red", bad.join(","))
    } else if checks.iter().all(|(_, s, c)| s == "COMPLETED" && c == "SUCCESS") {
        ("green", String::new())
    } else {
        ("pending", String::new())
    }
}

fn bead_lines(beads: &[String]) -> Vec<String> {
    beads.iter().map(|l| l.replacen("- ", "- bead ", 1)).collect()
}

fn beads_block(beads: &str) -> String {
    if beads.is_empty() {
        String::new()
    } else {
        format!("\nBeads:\n{beads}\n")
    }
}

fn short(sha: &str) -> &str {
    sha.get(..9).unwrap_or(sha)
}

fn merged(repo: &str, n: u64, title: &str, f: &Final, now: u64, rc: &mut RepoCarry, say: &mut Said) {
    say.change(repo, n, "MERGED", &f.sha, "");
    if f.sha.is_empty() || rc.judged.contains(&f.sha) {
        return;
    }
    let d = Deploy { sha: f.sha.clone(), n, at: now, title: title.replace('\t', " "), beads: bead_lines(&f.beads) };
    match rc.deploys.iter_mut().find(|held| held.sha == f.sha) {
        Some(held) if held.n == 0 => *held = Deploy { at: held.at, ..d },
        Some(_) => {}
        None => rc.deploys.push(d),
    }
}

/// Whether every PR that could have moved the tip is accounted for. A tip judged ahead of its
/// merge would leave the verdict without its PR.
fn prs_settled(obs: &RepoObs, rc: &RepoCarry) -> bool {
    obs.open.as_ref().is_some_and(|open| rc.prs.keys().all(|n| open.iter().any(|p| p.number == *n)))
}

/// Queues the deploy of a forge tip no merged PR brought: a direct push or a hand landing.
fn follow_tip(obs: &RepoObs, now: u64, rc: &mut RepoCarry) {
    let Some(tip) = &obs.tip else { return };
    if rc.moved_to(tip) {
        rc.deploys.push(Deploy { sha: tip.clone(), at: now, ..Deploy::default() });
    }
    rc.tip = tip.clone();
}

fn names(fail: &str) -> BTreeSet<&str> {
    fail.split(',').collect()
}

fn transitions(repo: &str, open: &[OpenPr], obs: &RepoObs, now: u64, rc: &mut RepoCarry, say: &mut Said) {
    let prev = std::mem::take(&mut rc.prs);
    rc.said.retain(|n, _| prev.contains_key(n) || open.iter().any(|p| p.number == *n));
    let mut cur = BTreeMap::new();
    for p in open {
        let old = prev.get(&p.number);
        let heard = rc.said.entry(p.number).or_default();
        let same = old.filter(|o| o.status == p.status);
        let at = same.filter(|o| o.at > 0).map_or(now, |o| o.at);
        if same.is_none() {
            let fail = if p.status == "red" { p.fail.as_str() } else { "" };
            say.change(repo, p.number, open_state(&p.status), "", fail);
            say.woke(&p.branch);
            heard.red = 0;
            heard.fail.clear();
        } else if p.status == "red" && same.is_some_and(|o| names(&o.fail) != names(&p.fail)) {
            say.renamed(repo, p.number, &p.fail, at);
            say.woke(&p.branch);
        }
        if *heard == Heard::default() {
            rc.said.remove(&p.number);
        }
        cur.insert(p.number, Tracked { status: p.status.clone(), title: p.title.clone(), at, fail: p.fail.clone(), branch: p.branch.clone() });
    }
    for (m, t) in &prev {
        if open.iter().any(|p| p.number == *m) {
            continue;
        }
        let heard = rc.said.entry(*m).or_default();
        let told = std::mem::replace(&mut heard.terminal, true);
        match obs.finals.get(m) {
            Some(f) if f.state == "MERGED" => {
                merged(repo, *m, &t.title, f, now, rc, say);
                say.woke(&t.branch);
            }
            Some(f) if f.state == "CLOSED" => {
                say.change(repo, *m, "CLOSED", "", "");
                say.woke(&t.branch);
            }
            _ => {
                heard.terminal = told;
                if *heard == Heard::default() {
                    rc.said.remove(m);
                }
                cur.insert(*m, t.clone());
            }
        }
    }
    rc.prs = cur;
}

/// What a hand-off calls for, unless the poll or an earlier hand-off already told it.
fn hear(carry: &mut Carry, r: &PrResult) -> Option<Said> {
    let rc = carry.repos.entry(r.repo.clone()).or_default();
    let held = rc.prs.get(&r.pr);
    let n = r.pr;
    let heard = rc.said.entry(n).or_default();
    let state = match r.result.as_str() {
        "opened" if held.is_none() && !heard.opened => {
            heard.opened = true;
            "OPENED"
        }
        "red" if held.is_none_or(|t| t.status != "red") => {
            heard.red += 1;
            heard.fail = r.fail.clone();
            "FAIL RED"
        }
        "merged" | "closed" if !heard.terminal => {
            heard.terminal = true;
            if r.result == "merged" { "MERGED" } else { "CLOSED" }
        }
        _ => {
            if *heard == Heard::default() {
                rc.said.remove(&n);
            }
            return None;
        }
    };
    let mut said = Said::default();
    let fail = if state == "FAIL RED" { r.fail.as_str() } else { "" };
    said.change(&r.repo, n, state, "", fail);
    Some(said)
}

fn deploys(repo: &str, obs: &RepoObs, now: u64, giveup: u64, rc: &mut RepoCarry, say: &mut Said) {
    let queued = std::mem::take(&mut rc.deploys);
    for d in queued {
        let waited = now.saturating_sub(d.at);
        if obs.home {
            if waited <= giveup {
                rc.deploys.push(d);
            }
            continue;
        }
        match obs.runs.get(&d.sha) {
            Some(DeployRun::Completed(run)) => completed(repo, &d, run, rc, say),
            Some(DeployRun::NoWorkflow) => not_live(repo, &d, &format!("no deploy.yml on {}", obs.slug), obs, say),
            Some(DeployRun::NotYet) if waited > giveup => not_live(repo, &d, &format!("no completed deploy.yml run for {} after {waited}s", short(&d.sha)), obs, say),
            _ => {
                rc.deploys.push(d);
                continue;
            }
        }
        rc.judged.push(d.sha);
        rc.judged.drain(..rc.judged.len().saturating_sub(JUDGED_KEPT));
    }
}

fn completed(repo: &str, d: &Deploy, run: &Run, rc: &mut RepoCarry, say: &mut Said) {
    let verdict = if run.conclusion == "success" { "DEPLOYED" } else { "DEPLOY FAILED" };
    // Runs finish out of order, and queue order is not landing order; run ids grow as commits land.
    if run.id >= rc.deploy_run_judged {
        rc.deploy_run_judged = run.id;
        rc.deploy_red = (verdict == "DEPLOY FAILED").then(|| {
            let lines = match &run.unread {
                Some(why) => vec![format!("the run's failure lines could not be read: {why}")],
                None => run.failed.clone(),
            };
            Red { sha: d.sha.clone(), url: run.url.clone(), lines, at: d.at }
        });
    }
    let (n, title, sha, concl) = (d.n, &d.title, &d.sha, &run.conclusion);
    let (subject, headline, commit) = if n == 0 {
        (format!("{verdict} [{repo}] {}", short(sha)), format!("{verdict}: [{repo}]"), "Commit")
    } else {
        (format!("{verdict} #{n} [{repo}] {}", short(sha)), format!("{verdict}: PR #{n} {title} [{repo}]"), "Merge")
    };
    if verdict == "DEPLOY FAILED" {
        say.notes.push(Note {
            subject,
            body: format!("{headline}\n{commit}: {sha}\nRun: {concl} in {}m{}s\n{}\n{}", run.secs / 60, run.secs % 60, run.url, beads_block(&d.beads.join("\n"))),
        });
    }
    if n != 0 {
        say.change(repo, n, verdict, sha, "");
    }
}

fn red_line(repo: &str, red: &Red) -> String {
    let head = format!("DEPLOY FAILED [{repo}] {}:", short(&red.sha));
    let mut why = if red.lines.is_empty() { "no failure annotation on the run".to_string() } else { red.lines.join("; ").replace(['\n', '\r'], " ") };
    // The condition bound cuts a line from its end, which is where the URL is.
    watch_topics::cut(&mut why, watch_topics::LINE_BYTES.saturating_sub(head.len() + red.url.len() + 2 + '…'.len_utf8()));
    format!("{head} {why} {}", red.url)
}

fn acceptance_judged(run: &Run, now: u64, rc: &mut RepoCarry) {
    if run.id <= rc.acceptance_run_judged {
        return;
    }
    rc.acceptance_run_judged = run.id;
    rc.acceptance_red = (run.conclusion != "success").then(|| {
        let lines = match &run.unread {
            Some(why) => vec![format!("the run's failure lines could not be read: {why}")],
            None => run.failed.clone(),
        };
        Red { sha: run.sha.clone(), url: run.url.clone(), lines, at: now }
    });
}

fn acceptance_line(repo: &str, red: &Red) -> String {
    let head = format!("ACCEPTANCE RED [{repo}] {}:", short(&red.sha));
    let mut why = if red.lines.is_empty() { "no failure annotation on the run".to_string() } else { red.lines.join("; ").replace(['\n', '\r'], " ") };
    watch_topics::cut(&mut why, watch_topics::LINE_BYTES.saturating_sub(head.len() + red.url.len() + 2 + '…'.len_utf8()));
    format!("{head} {why} {}", red.url)
}

/// Says what was observed instead of a run. It is no PR topic state.
fn not_live(repo: &str, d: &Deploy, observed: &str, obs: &RepoObs, say: &mut Said) {
    let commit = short(&d.sha);
    let headline = format!("NOT LIVE [{repo}] {commit}: {observed}");
    let (tag, pr) = if d.n == 0 {
        (String::new(), String::new())
    } else {
        (format!(" #{}", d.n), format!("PR #{} {}\n", d.n, d.title))
    };
    let declared = obs.declared.get(&d.sha).map(|text| format!("Declared deploy: {text}\n")).unwrap_or_default();
    say.notes.push(Note { subject: format!("NOT LIVE{tag} [{repo}] {commit}"), body: format!("{headline}\n{pr}{declared}{}", beads_block(&d.beads.join("\n"))) });
}

/// The messages a snapshot calls for, and the state to carry into the next tick.
pub fn decide(cfg: &PrNotify, carry: &Carry, snap: &Snapshot, now: u64) -> (Carry, Said) {
    let mut c = carry.clone();
    let mut say = Said::default();
    for (repo, obs) in &snap.repos {
        let mut rc = c.repos.remove(repo).unwrap_or_default();
        if let Some(open) = &obs.open {
            transitions(repo, open, obs, now, &mut rc, &mut say);
        }
        if prs_settled(obs, &rc) {
            follow_tip(obs, now, &mut rc);
        }
        deploys(repo, obs, now, cfg.deploy_giveup_secs, &mut rc, &mut say);
        if let Some(DeployRun::Completed(run)) = &obs.acceptance {
            acceptance_judged(run, now, &mut rc);
        }
        c.repos.insert(repo.clone(), rc);
    }
    c.repos.retain(|repo, _| snap.repos.iter().any(|(observed, _)| observed == repo));
    let red = c.repos.iter().filter_map(|(repo, rc)| rc.deploy_red.as_ref().map(|red| (repo, red)));
    let mut held: Vec<_> = red.map(|(repo, red)| c.watch.kept(&format!("deploy-failed/{}", red.sha), repo, || red_line(repo, red))).collect();
    let acceptance = c.repos.iter().filter_map(|(repo, rc)| rc.acceptance_red.as_ref().map(|red| (repo, red)));
    held.extend(acceptance.map(|(repo, red)| c.watch.kept(&format!("acceptance-red/{}", watch_topics::digest_id("acc", &red.lines.join("\n"))), repo, || acceptance_line(repo, red))));
    say.watch = c.watch.pass(NAME, held, now * 1000);
    (c, say)
}

/// The task a PR's head branch belongs to, and the hand-off that wakes it.
pub fn wake_of(branch: &str) -> Option<(&'static str, EventKindTag)> {
    use crate::tasks::a::{batcher_forge, landing, publish, queue_step};
    if branch.starts_with("spira/queue/") {
        Some((queue_step::STREAM, batcher_forge::SETTLE_WANTED))
    } else if branch.starts_with("spira/publish/") {
        Some((publish::STREAM, queue_step::PUBLISH_WANTED))
    } else if branch.starts_with("spira/") {
        Some((landing::STREAM, landing::LAND_WANTED))
    } else {
        None
    }
}

/// One hand-off to each task that owns a branch whose PR changed state, once each.
fn wakes(branches: &[String]) -> Vec<Command> {
    let mut sent: Vec<(&str, EventKindTag)> = vec![];
    for target in branches.iter().filter_map(|b| wake_of(b)) {
        if !sent.contains(&target) {
            sent.push(target);
        }
    }
    sent.into_iter().map(|(stream, tag)| Command::EmitTo { stream: StreamKey(stream.to_string()), kind: EventKind::new(tag, "") }).collect()
}

fn publication(said: &Said, now: u64) -> Option<Command> {
    let topics = said.topics(now);
    let input = serde_json::to_string(&topics).unwrap_or_default();
    (!topics.is_empty()).then(|| Command::Effect(EffectSpec::keyed(PUBLISH, format!("{NAME}:publish:{now}:{:016x}", runtime::event::fnv1a(&input)), input, DEADLINE_MS)))
}

impl PrNotify {
    pub fn registration(self) -> Registration {
        Registration::new(NAME, self).with_rows(runtime::row_codec!(STREAM, STATE, ROW_PARTS))
    }

    pub fn boot() -> (&'static str, &'static str, EventKind) {
        ("pr-notify/boot", STREAM, EventKind::new(TICK, ""))
    }
}

impl Handler for PrNotify {
    fn interests(&self) -> &[EventKindTag] {
        &[TICK, PR_RESULT, EFFECT_SUCCEEDED, EFFECT_FAILED, EFFECT_TIMED_OUT]
    }

    fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        if ev.stream.0 != STREAM {
            return vec![];
        }
        if ev.kind.tag == PR_RESULT {
            let Ok(r) = serde_json::from_str::<PrResult>(&ev.kind.body) else { return vec![] };
            let carry = carried::<Carry>(view, &ev.stream, STATE);
            let mut next = carry.clone();
            let Some(said) = hear(&mut next, &r) else { return vec![] };
            let now = ev.at / 1000;
            let mut cmds = vec![];
            if next != carry {
                cmds.push(Command::Emit(EventKind::new(STATE, &serde_json::to_string(&next).unwrap_or_default())));
            }
            cmds.extend(publication(&said, now));
            return cmds;
        }
        if ev.kind.tag == TICK {
            let carry = carried::<Carry>(view, &ev.stream, STATE);
            let input = serde_json::to_string(&carry).unwrap_or_default();
            let mut cmds = vec![
                Command::Probe(EffectSpec::probe(OBSERVE, input, OBSERVE_DEADLINE_MS)),
                Command::Timer { at: ev.at + self.interval_ms, kind: EventKind::new(TICK, "") },
            ];
            cmds.extend(watch_topics::say_again(NAME, &carry.watch.published, ev.at).map(Command::Effect));
            return cmds;
        }
        if let Some(again) = watch_topics::again(view, ev, &carried::<Carry>(view, &ev.stream, STATE).watch.published) {
            return vec![Command::Effect(again)];
        }
        if !answers_observe(view, ev, OBSERVE) || ev.kind.tag != EFFECT_SUCCEEDED {
            return vec![];
        }
        let Ok(snap) = serde_json::from_str::<Snapshot>(&ev.kind.body) else { return vec![] };
        let now = ev.at / 1000;
        let carry = carried::<Carry>(view, &ev.stream, STATE);
        let (next, say) = decide(self, &carry, &snap, now);
        ctx.event().set("pr_notify.said", (say.changes.len() + say.notes.len()) as u64);
        let mut cmds = vec![];
        if next != carry {
            cmds.push(Command::Emit(EventKind::new(STATE, &serde_json::to_string(&next).unwrap_or_default())));
        }
        cmds.extend(publication(&say, now));
        cmds.extend(say.watch.map(Command::Effect));
        cmds.extend(wakes(&say.changed_branches));
        for n in say.notes {
            let input = serde_json::to_string(&n).unwrap_or_default();
            cmds.push(Command::Effect(EffectSpec::keyed(OPERATOR_NOTE, format!("{NAME}:note:{now}:{:016x}", runtime::event::fnv1a(&input)), input, DEADLINE_MS)));
        }
        cmds
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::watchers::WATCH_PUBLISH;

    fn cfg() -> PrNotify {
        PrNotify { interval_ms: 90_000, deploy_giveup_secs: 100 }
    }

    fn pr(n: u64, status: &str, fail: &str) -> OpenPr {
        OpenPr { number: n, status: status.into(), title: format!("t{n}"), fail: fail.into(), branch: String::new() }
    }

    fn one(obs: RepoObs) -> Snapshot {
        Snapshot { repos: vec![("r".into(), obs)] }
    }

    fn open(prs: Vec<OpenPr>) -> RepoObs {
        RepoObs { open: Some(prs), ..RepoObs::default() }
    }

    /// Each PR change told, in order.
    fn states(say: &Said) -> Vec<(u64, &'static str)> {
        say.changes.iter().map(|c| (c.pr, c.state)).collect()
    }

    fn check(n: &str, s: &str, c: &str) -> (String, String, String) {
        (n.into(), s.into(), c.into())
    }

    // covers: UC-operator-channel-38
    #[test_id(tunrqkp)]
    #[test]
    fn checks_classify_as_red_green_or_pending() {
        assert_eq!(classify(&[]), ("pending", String::new()));
        assert_eq!(classify(&[check("a", "COMPLETED", "SUCCESS"), check("b", "COMPLETED", "FAILURE"), check("c", "COMPLETED", "TIMED_OUT")]), ("red", "b,c".into()));
        assert_eq!(classify(&[check("a", "COMPLETED", "SUCCESS")]), ("green", String::new()));
        assert_eq!(classify(&[check("a", "COMPLETED", "SUCCESS"), check("b", "IN_PROGRESS", "")]).0, "pending");
        assert_eq!(classify(&[check("a", "COMPLETED", "NEUTRAL")]).0, "pending");
    }

    // covers: UC-operator-channel-38
    #[test_id(t73ul8g)]
    #[test]
    fn a_pr_is_reported_on_change_only() {
        let (c, say) = decide(&cfg(), &Carry::default(), &one(open(vec![pr(7, "pending", "")])), 1000);
        assert_eq!(states(&say), [(7, "OPENED")]);
        assert!(decide(&cfg(), &c, &one(open(vec![pr(7, "pending", "")])), 1090).1.changes.is_empty());
        let (c, say) = decide(&cfg(), &c, &one(open(vec![pr(7, "red", "build,lint")])), 1180);
        assert_eq!(states(&say), [(7, "FAIL RED")]);
        assert_eq!(states(&decide(&cfg(), &c, &one(open(vec![pr(7, "green", "")])), 1270).1), [(7, "GREEN")]);
    }

    // covers: UC-operator-channel-38
    #[test_id(tr89u3c)]
    #[test]
    fn a_pr_first_seen_resolved_gets_its_verdict() {
        let (_, say) = decide(&cfg(), &Carry::default(), &one(open(vec![pr(1, "red", "x")])), 1000);
        assert_eq!(states(&say), [(1, "FAIL RED")]);
    }

    // covers: UC-operator-channel-38
    #[test_id(tk9oix7)]
    #[test]
    fn a_forge_that_did_not_answer_changes_nothing() {
        let (c, _) = decide(&cfg(), &Carry::default(), &one(open(vec![pr(7, "pending", "")])), 1000);
        let (after, say) = decide(&cfg(), &c, &one(RepoObs::default()), 1090);
        assert_eq!((after, say), (c, Said::default()));
    }

    #[test_id(taz846a)]
    #[test]
    fn a_pr_that_left_the_open_list_is_tracked_until_the_forge_says_what_became_of_it() {
        let (c, _) = decide(&cfg(), &Carry::default(), &one(open(vec![pr(7, "pending", "")])), 1000);
        let (c, say) = decide(&cfg(), &c, &one(open(vec![])), 1090);
        assert_eq!((c.repos["r"].prs.len(), say.changes.len()), (1, 0));
        let mut gone = open(vec![]);
        gone.finals.insert(7, Final { state: "OPEN".into(), ..Final::default() });
        assert_eq!(decide(&cfg(), &c, &one(gone), 1180).0.repos["r"].prs.len(), 1);
        let mut closed = open(vec![]);
        closed.finals.insert(7, Final { state: "CLOSED".into(), ..Final::default() });
        let (c, say) = decide(&cfg(), &c, &one(closed), 1270);
        assert_eq!((states(&say), c.repos["r"].prs.len()), (vec![(7, "CLOSED")], 0));
    }

    fn merged_carry() -> (Carry, Said) {
        let (c, _) = decide(&cfg(), &Carry::default(), &one(open(vec![pr(7, "green", "")])), 1000);
        let mut gone = open(vec![]);
        gone.finals.insert(7, Final { state: "MERGED".into(), sha: "0123456789abcdef".into(), beads: vec!["- sp-aaa — one".into()] });
        decide(&cfg(), &c, &one(gone), 1090)
    }

    #[test_id(t0zx5f6)]
    #[test]
    fn a_merge_mails_nothing_and_queues_its_deploy_once() {
        let (c, say) = merged_carry();
        assert_eq!(states(&say), [(7, "MERGED")]);
        assert!(say.notes.is_empty(), "{:?}", say.notes);
        assert_eq!(c.repos["r"].deploys.len(), 1);
        assert_eq!(say.topics(1090)["pr/r/7"]["state"], "MERGED");
    }

    fn answered(sha: &str, run: DeployRun) -> RepoObs {
        RepoObs { slug: "o/r".into(), runs: BTreeMap::from([(sha.to_string(), run)]), ..open(vec![]) }
    }

    fn completed(conclusion: &str, secs: u64) -> DeployRun {
        DeployRun::Completed(Run { conclusion: conclusion.into(), secs, url: "http://u".into(), ..Run::default() })
    }

    #[test_id(tuep6ad)]
    #[test]
    fn a_deploy_is_reported_when_its_run_completes() {
        let (c, _) = merged_carry();
        let (after, say) = decide(&cfg(), &c, &one(answered("0123456789abcdef", completed("failure", 125))), 1100);
        assert_eq!(states(&say), [(7, "DEPLOY FAILED")]);
        assert_eq!(say.notes[0].body, "DEPLOY FAILED: PR #7 t7 [r]\nMerge: 0123456789abcdef\nRun: failure in 2m5s\nhttp://u\n\nBeads:\n- bead sp-aaa — one\n");
        assert!(after.repos["r"].deploys.is_empty());
    }

    const SHA: &str = "0123456789abcdef";

    fn failed_run(lines: &[&str]) -> DeployRun {
        DeployRun::Completed(Run { conclusion: "failure".into(), secs: 5, url: "http://u".into(), failed: lines.iter().map(|l| l.to_string()).collect(), ..Run::default() })
    }

    fn published(say: &Said) -> crate::watch_topics::Change {
        let effect = say.watch.as_ref().expect("no watch.publish effect");
        assert_eq!(effect.name, WATCH_PUBLISH);
        serde_json::from_str(&effect.input).unwrap()
    }

    fn red_carry() -> (Carry, Said) {
        let (c, _) = merged_carry();
        decide(&cfg(), &c, &one(answered(SHA, failed_run(&["apply-mcp.sh failed (exit 1)"]))), 1100)
    }

    #[test_id(teypfah)]
    #[test]
    fn a_failed_deploy_holds_one_condition_with_its_failure_lines() {
        let change = published(&red_carry().1);
        assert_eq!((change.prefix.as_str(), change.set.keys().map(String::as_str).collect::<Vec<_>>(), change.clear.len()), ("watch/pr-notify", vec!["r"], 0));
        assert_eq!(change.set["r"].text, "DEPLOY FAILED [r] 012345678: apply-mcp.sh failed (exit 1) http://u");
    }

    #[test_id(te7yayh)]
    #[test]
    fn the_condition_is_not_said_again_while_it_holds() {
        let (c, first) = red_carry();
        assert!(first.watch.is_some());
        let c: Carry = serde_json::from_str(&serde_json::to_string(&c).unwrap()).unwrap();
        let (after, say) = decide(&cfg(), &c, &one(open(vec![])), 1190);
        assert_eq!((say.watch, after), (None, c));
    }

    #[test_id(tvm69hi)]
    #[test]
    fn a_green_deploy_of_a_later_commit_clears_it() {
        let (c, _) = decide(&cfg(), &red_carry().0, &at_tip(OLD, open(vec![])), 1150);
        let (c, _) = decide(&cfg(), &c, &at_tip(NEW, open(vec![])), 1190);
        let (c, say) = decide(&cfg(), &c, &at_tip(NEW, answered(NEW, completed("success", 1))), 1280);
        assert_eq!(published(&say).clear, ["r"]);
        assert_eq!(c.repos["r"].deploy_red, None);
    }

    #[test_id(tnhh7eq)]
    #[test]
    fn a_green_deploy_of_an_earlier_commit_leaves_a_later_failure_standing() {
        let queued = |sha: &str| Deploy { sha: sha.into(), at: 1000, ..Deploy::default() };
        let carry = Carry { repos: BTreeMap::from([("r".into(), RepoCarry { deploys: vec![queued(OLD), queued(NEW)], ..RepoCarry::default() })]), ..Carry::default() };
        let both = RepoObs { runs: BTreeMap::from([(OLD.to_string(), ran(20, "failure")), (NEW.to_string(), ran(10, "success"))]), ..open(vec![]) };
        let (c, _) = decide(&cfg(), &carry, &one(both), 1100);
        assert_eq!(c.repos["r"].deploy_red.as_ref().map(|r| r.sha.as_str()), Some(OLD), "queued first, landed last");
        let (c, _) = decide(&cfg(), &carry, &one(answered(OLD, ran(20, "failure"))), 1100);
        let (c, say) = decide(&cfg(), &c, &one(answered(NEW, ran(10, "success"))), 1110);
        assert_eq!((say.watch, c.repos["r"].deploy_red.as_ref().map(|r| r.sha.as_str())), (None, Some(OLD)));
    }

    #[test_id(tkr0rsi)]
    #[test]
    fn an_earlier_commits_failure_that_finishes_after_a_later_green_holds_nothing() {
        let queued = |sha: &str| Deploy { sha: sha.into(), at: 1000, ..Deploy::default() };
        let carry = Carry { repos: BTreeMap::from([("r".into(), RepoCarry { deploys: vec![queued(OLD), queued(NEW)], ..RepoCarry::default() })]), ..Carry::default() };
        let (c, _) = decide(&cfg(), &carry, &one(answered(NEW, ran(20, "success"))), 1100);
        let (c, say) = decide(&cfg(), &c, &one(answered(OLD, ran(10, "failure"))), 1110);
        assert_eq!((say.watch, c.repos["r"].deploy_red.clone(), say.notes.len()), (None, None, 1), "the note is still sent");
    }

    fn acceptance(id: u64, conclusion: &str, lines: &[&str]) -> RepoObs {
        let run = Run { id, sha: "fedcba9876543210".into(), conclusion: conclusion.into(), url: "http://acc".into(), failed: lines.iter().map(|l| l.to_string()).collect(), ..Run::default() };
        RepoObs { home: true, acceptance: Some(DeployRun::Completed(run)), ..open(vec![]) }
    }

    #[test_id(thj7o5z)]
    #[test]
    fn a_red_acceptance_run_holds_one_condition_with_its_failure_lines() {
        let (_, say) = decide(&cfg(), &Carry::default(), &one(acceptance(5, "failure", &["FAIL: a", "FAIL: b"])), 1000);
        let change = published(&say);
        assert_eq!((change.prefix.as_str(), change.set.keys().map(String::as_str).collect::<Vec<_>>(), change.clear.len()), ("watch/pr-notify", vec!["r"], 0));
        assert_eq!(change.set["r"].text, "ACCEPTANCE RED [r] fedcba987: FAIL: a; FAIL: b http://acc");
        assert!(say.notes.is_empty());
    }

    #[test_id(tlxadrl)]
    #[test]
    fn the_same_failures_on_a_later_red_run_keep_the_condition_without_a_new_delivery() {
        let (c, first) = decide(&cfg(), &Carry::default(), &one(acceptance(5, "failure", &["FAIL: a"])), 1000);
        assert!(first.watch.is_some());
        let (c, say) = decide(&cfg(), &c, &one(acceptance(6, "failure", &["FAIL: a"])), 1090);
        assert_eq!(say.watch, None);
        assert_eq!(c.repos["r"].acceptance_run_judged, 6);
    }

    #[test_id(tbp4mhd)]
    #[test]
    fn different_failures_replace_the_condition() {
        let (c, _) = decide(&cfg(), &Carry::default(), &one(acceptance(5, "failure", &["FAIL: a"])), 1000);
        let (_, say) = decide(&cfg(), &c, &one(acceptance(6, "failure", &["FAIL: b"])), 1090);
        let change = published(&say);
        assert_eq!(change.set["r"].text, "ACCEPTANCE RED [r] fedcba987: FAIL: b http://acc");
    }

    #[test_id(t681y14)]
    #[test]
    fn a_later_green_run_clears_the_condition() {
        let (c, _) = decide(&cfg(), &Carry::default(), &one(acceptance(5, "failure", &["FAIL: a"])), 1000);
        let (c, say) = decide(&cfg(), &c, &one(acceptance(6, "success", &[])), 1090);
        assert_eq!(published(&say).clear, ["r"]);
        assert_eq!(c.repos["r"].acceptance_red, None);
    }

    #[test_id(tv1oc6z)]
    #[test]
    fn an_acceptance_run_with_no_annotation_or_unread_or_long_lines_says_which_and_keeps_the_url() {
        let said = |obs: RepoObs| published(&decide(&cfg(), &Carry::default(), &one(obs), 1000).1).set["r"].text.clone();
        assert_eq!(said(acceptance(5, "failure", &[])), "ACCEPTANCE RED [r] fedcba987: no failure annotation on the run http://acc");
        let mut unread = acceptance(5, "failure", &[]);
        if let Some(DeployRun::Completed(run)) = &mut unread.acceptance {
            run.unread = Some("status code 500".into());
        }
        assert_eq!(said(unread), "ACCEPTANCE RED [r] fedcba987: the run's failure lines could not be read: status code 500 http://acc");
        let long = "é\n".repeat(4000);
        let text = said(acceptance(5, "failure", &[&long, "second"]));
        assert!(text.len() <= crate::watch_topics::LINE_BYTES && text.ends_with("… http://acc") && !text.contains('\n'), "{text}");
    }

    #[test_id(tml3pfc)]
    #[test]
    fn an_unanswered_forge_keeps_the_last_judgement() {
        let (c, _) = decide(&cfg(), &Carry::default(), &one(acceptance(5, "failure", &["FAIL: a"])), 1000);
        for obs in [RepoObs { home: true, acceptance: None, ..open(vec![]) }, RepoObs { home: true, acceptance: Some(DeployRun::NotYet), ..open(vec![]) }] {
            let (after, say) = decide(&cfg(), &c, &one(obs), 1090);
            assert_eq!((say.watch, after.repos["r"].acceptance_red.is_some()), (None, true));
        }
    }

    fn ran(id: u64, conclusion: &str) -> DeployRun {
        DeployRun::Completed(Run { id, conclusion: conclusion.into(), url: "http://u".into(), ..Run::default() })
    }

    #[test_id(t7kpkdt)]
    #[test]
    fn a_clear_lost_with_a_stopping_process_is_asked_for_again() {
        let world = std::sync::Arc::new(std::sync::Mutex::new(one(open(vec![pr(7, "green", "")]))));
        let seen = world.clone();
        let mut rig = runtime::taskrig::TaskRig::new(1, cfg().registration()).unwrap().double(OBSERVE, move |_| Ok(serde_json::to_string(&*seen.lock().unwrap()).unwrap())).double(OPERATOR_NOTE, |n| Ok(n.into())).double(PUBLISH, |_| Ok(String::new())).hanging(WATCH_PUBLISH);
        rig.tick(STREAM, EventKind::new(TICK, "")).unwrap();
        let tipped = |tip: &str, mut obs: RepoObs| {
            obs.tip = Some(tip.into());
            one(obs)
        };
        for next in [one(merged_at(SHA)), one(answered(SHA, failed_run(&["boom"]))), tipped(OLD, open(vec![])), tipped(NEW, open(vec![])), tipped(NEW, answered(NEW, completed("success", 1)))] {
            *world.lock().unwrap() = next;
            rig.advance(cfg().interval_ms).unwrap();
        }
        let clears = |rig: &runtime::taskrig::TaskRig| rig.requested().iter().filter(|q| q.name == WATCH_PUBLISH && !crate::watch_topics::carries(&q.input)).filter(|q| !serde_json::from_str::<crate::watch_topics::Change>(&q.input).unwrap().clear.is_empty()).count();
        assert_eq!(clears(&rig), 1);
        rig.reopen(cfg().registration()).unwrap();
        rig.run_until_idle().unwrap();
        assert_eq!(clears(&rig), 2);
    }

    #[test_id(ta1tztv)]
    #[test]
    fn a_run_with_no_annotation_and_one_that_could_not_be_read_say_which() {
        let said = |run: DeployRun| published(&decide(&cfg(), &merged_carry().0, &one(answered(SHA, run)), 1100).1).set["r"].text.clone();
        assert_eq!(said(completed("cancelled", 1)), "DEPLOY FAILED [r] 012345678: no failure annotation on the run http://u");
        let unread = DeployRun::Completed(Run { conclusion: "failure".into(), url: "http://u".into(), unread: Some("status code 500".into()), ..Run::default() });
        assert_eq!(said(unread), "DEPLOY FAILED [r] 012345678: the run's failure lines could not be read: status code 500 http://u");
    }

    #[test_id(tzkdgpv)]
    #[test]
    fn long_failure_lines_are_cut_and_the_run_url_survives() {
        let long = "é\n".repeat(4000);
        let (_, say) = decide(&cfg(), &merged_carry().0, &one(answered(SHA, failed_run(&[&long, "second"]))), 1100);
        let text = published(&say).set["r"].text.clone();
        assert!(text.len() <= crate::watch_topics::LINE_BYTES && text.ends_with("… http://u") && !text.contains('\n'), "{text}");
    }

    #[test_id(tpzpx29)]
    #[test]
    fn a_tick_says_the_held_condition_again_for_a_publisher_that_lost_it() {
        let world = std::sync::Arc::new(std::sync::Mutex::new(one(open(vec![pr(7, "green", "")]))));
        let seen = world.clone();
        let mut rig = runtime::taskrig::TaskRig::new(1, cfg().registration()).unwrap().double(OBSERVE, move |_| Ok(serde_json::to_string(&*seen.lock().unwrap()).unwrap())).double(OPERATOR_NOTE, |n| Ok(n.into())).double(PUBLISH, |_| Ok(String::new())).double(WATCH_PUBLISH, |_| Ok(String::new()));
        rig.tick(STREAM, EventKind::new(TICK, "")).unwrap();
        for next in [one(merged_at(SHA)), one(answered(SHA, failed_run(&["boom"]))), one(open(vec![])), one(open(vec![]))] {
            *world.lock().unwrap() = next;
            rig.advance(cfg().interval_ms).unwrap();
        }
        let asked: Vec<_> = rig.requested().iter().filter(|q| q.name == WATCH_PUBLISH).collect();
        let (again, changes): (Vec<_>, Vec<_>) = asked.iter().partition(|q| crate::watch_topics::carries(&q.input));
        assert_eq!(changes.len(), 1, "{asked:?}");
        assert!(!again.is_empty() && again.iter().all(|q: &&&runtime::taskrig::Requested| q.input.contains("boom")), "{asked:?}");
    }

    #[test_id(t6zkgsb)]
    #[test]
    fn a_deploy_with_no_completed_run_by_the_giveup_is_reported_not_live() {
        let (c, _) = merged_carry();
        let waiting = || one(answered("0123456789abcdef", DeployRun::NotYet));
        let (c, say) = decide(&cfg(), &c, &waiting(), 1190);
        assert_eq!((c.repos["r"].deploys.len(), say), (1, Said::default()), "waiting is not giving up");
        let (c, say) = decide(&cfg(), &c, &waiting(), 1191);
        assert_eq!(say.notes.len(), 1);
        assert_eq!(say.notes[0].subject, "NOT LIVE #7 [r] 012345678");
        assert_eq!(say.notes[0].body, "NOT LIVE [r] 012345678: no completed deploy.yml run for 012345678 after 101s\nPR #7 t7\n\nBeads:\n- bead sp-aaa — one\n");
        assert!(say.changes.is_empty(), "NOT LIVE is no topic state");
        assert_eq!(decide(&cfg(), &c, &waiting(), 1300).1, Said::default());
    }

    #[test_id(tpx68g5)]
    #[test]
    fn a_repo_without_deploy_yml_is_not_live_at_once() {
        let (c, _) = merged_carry();
        let (c, say) = decide(&cfg(), &c, &one(answered("0123456789abcdef", DeployRun::NoWorkflow)), 1091);
        assert!(say.notes[0].body.starts_with("NOT LIVE [r] 012345678: no deploy.yml on o/r\nPR #7 t7\n"), "{:?}", say.notes);
        assert!(c.repos["r"].deploys.is_empty());
    }

    const OLD: &str = "bdab763500000000";
    const NEW: &str = "70bf904e00000000";

    fn at_tip(tip: &str, runs: RepoObs) -> Snapshot {
        one(RepoObs { tip: Some(tip.into()), ..runs })
    }

    #[test_id(tzq8win)]
    #[test]
    fn a_forge_tip_moved_without_a_pr_queues_its_deploy() {
        let (c, say) = decide(&cfg(), &Carry::default(), &at_tip(OLD, open(vec![])), 1000);
        assert_eq!((say, c.repos["r"].deploys.len()), (Said::default(), 0), "the first tip seen is no landing");
        let (c, _) = decide(&cfg(), &c, &at_tip(NEW, open(vec![])), 1090);
        assert_eq!(c.repos["r"].deploys.iter().map(|d| (d.sha.as_str(), d.n)).collect::<Vec<_>>(), [(NEW, 0)]);
        assert!(carried_topics(&c).is_empty(), "no PR, no PR topic");
        let (c, say) = decide(&cfg(), &c, &at_tip(NEW, answered(NEW, completed("success", 61))), 1180);
        assert!(say.notes.is_empty(), "a successful deploy mails nothing: {:?}", say.notes);
        assert!(say.changes.is_empty());
        let (c, say) = decide(&cfg(), &c, &at_tip(NEW, open(vec![])), 1270);
        assert_eq!((say, c.repos["r"].deploys.len()), (Said::default(), 0));
    }

    fn merged_at(sha: &str) -> RepoObs {
        let mut gone = open(vec![]);
        gone.finals.insert(7, Final { state: "MERGED".into(), sha: sha.into(), beads: vec![] });
        gone
    }

    #[test_id(twqkd50)]
    #[test]
    fn a_tip_that_arrives_after_its_merges_verdict_is_not_judged_again() {
        let (c, _) = decide(&cfg(), &Carry::default(), &at_tip(OLD, open(vec![pr(7, "green", "")])), 1000);
        let (c, _) = decide(&cfg(), &c, &at_tip(OLD, merged_at(NEW)), 1090);
        let (c, say) = decide(&cfg(), &c, &at_tip(OLD, answered(NEW, completed("success", 1))), 1180);
        assert_eq!((states(&say), say.notes.len()), (vec![(7, "DEPLOYED")], 0));
        let (c, say) = decide(&cfg(), &c, &at_tip(NEW, open(vec![])), 1270);
        assert_eq!((say, c.repos["r"].deploys.len()), (Said::default(), 0));
    }

    #[test_id(tplcwkg)]
    #[test]
    fn a_tip_waits_while_a_pr_that_may_have_moved_it_is_unaccounted_for() {
        let (c, _) = decide(&cfg(), &Carry::default(), &at_tip(OLD, open(vec![pr(7, "green", "")])), 1000);
        for unsettled in [RepoObs::default(), open(vec![])] {
            let (held, _) = decide(&cfg(), &c, &at_tip(NEW, unsettled), 1090);
            assert_eq!((held.repos["r"].tip.as_str(), held.repos["r"].deploys.len()), (OLD, 0));
        }
        let (c, _) = decide(&cfg(), &c, &at_tip(NEW, merged_at(NEW)), 1180);
        assert_eq!(c.repos["r"].deploys.iter().map(|d| d.n).collect::<Vec<_>>(), [7]);
    }

    #[test_id(t039pa0)]
    #[test]
    fn a_merge_seen_while_its_tips_deploy_waits_gives_it_the_pr() {
        let (c, _) = decide(&cfg(), &Carry::default(), &at_tip(OLD, open(vec![pr(7, "green", "")])), 1000);
        let (c, _) = decide(&cfg(), &c, &at_tip(NEW, open(vec![pr(7, "green", "")])), 1090);
        let (c, _) = decide(&cfg(), &c, &at_tip(NEW, merged_at(NEW)), 1180);
        assert_eq!(c.repos["r"].deploys.iter().map(|d| (d.n, d.at)).collect::<Vec<_>>(), [(7, 1090)]);
    }

    #[test_id(to8uhwt)]
    #[test]
    fn a_tip_that_moves_with_the_merge_that_carried_it_is_queued_once_as_the_prs() {
        let (c, _) = decide(&cfg(), &Carry::default(), &at_tip(OLD, open(vec![pr(7, "green", "")])), 1000);
        let (c, _) = decide(&cfg(), &c, &at_tip(NEW, merged_at(NEW)), 1090);
        assert_eq!(c.repos["r"].deploys.iter().map(|d| d.n).collect::<Vec<_>>(), [7]);
    }

    #[test_id(thfg543)]
    #[test]
    fn the_carry_of_a_repo_no_longer_observed_is_dropped() {
        let held = RepoCarry { tip: OLD.into(), ..RepoCarry::default() };
        let carry = Carry { repos: BTreeMap::from([("r".into(), held.clone()), ("gone".into(), held)]), ..Carry::default() };
        let (c, _) = decide(&cfg(), &carry, &one(open(vec![])), 1000);
        assert_eq!(c.repos.keys().collect::<Vec<_>>(), ["r"]);
    }

    fn result(pr: u64, what: &str) -> PrResult {
        PrResult { repo: "r".into(), pr, result: what.into(), title: "event".into(), fail: String::new() }
    }

    fn heard(c: &mut Carry, r: &PrResult) -> Option<&'static str> {
        hear(c, r).map(|said| said.changes[0].state)
    }

    #[test_id(ta3tsxc)]
    #[test]
    fn what_was_said_of_a_pr_maps_to_its_topic_and_payload() {
        let (c, say) = decide(&cfg(), &Carry::default(), &one(open(vec![pr(1, "red", "x")])), 1000);
        assert_eq!(say.topics(1000), Topics::from([("pr/r/1".to_string(), json!({ "state": "FAIL RED", "sha": "", "at": 1000, "fail": "x" }))]), "the later state wins");
        let (c2, quiet) = decide(&cfg(), &c, &one(open(vec![pr(1, "red", "x")])), 1090);
        assert!(quiet.topics(1090).is_empty());
        assert_eq!(carried_topics(&c2), say.topics(1000), "the carry keeps when the state began");
        let (c, say) = merged_carry();
        let merged = Topics::from([("pr/r/7".to_string(), json!({ "state": "MERGED", "sha": "0123456789abcdef", "at": 1090, "fail": "" }))]);
        assert_eq!((say.topics(1090), carried_topics(&c)), (merged.clone(), merged));
        let mut done = open(vec![]);
        done.runs.insert("0123456789abcdef".into(), DeployRun::Completed(Run { conclusion: "success".into(), secs: 1, url: "u".into(), ..Run::default() }));
        let (c, say) = decide(&cfg(), &c, &one(done), 1100);
        assert_eq!(say.topics(1100)["pr/r/7"]["state"], "DEPLOYED");
        assert!(say.notes.is_empty(), "{:?}", say.notes);
        assert!(carried_topics(&c).is_empty());
        let said = hear(&mut Carry::default(), &result(9, "closed")).unwrap();
        assert_eq!(said.topics(5)["pr/r/9"]["state"], "CLOSED");
    }

    #[test_id(tpiiq79)]
    #[test]
    fn a_pr_carried_without_a_time_is_stamped_at_the_next_answered_poll() {
        let old: Tracked = serde_json::from_str(r#"{"status":"green","title":"t7"}"#).unwrap();
        let carry = Carry { repos: BTreeMap::from([("r".into(), RepoCarry { prs: BTreeMap::from([(7, old)]), ..RepoCarry::default() })]), ..Carry::default() };
        let (c, say) = decide(&cfg(), &carry, &one(open(vec![pr(7, "green", "")])), 1000);
        assert_eq!((carried_topics(&c)["pr/r/7"]["at"].as_u64(), say), (Some(1000), Said::default()));
    }

    #[test_id(ty4inko)]
    #[test]
    fn a_red_pr_names_its_failing_checks_while_it_is_red() {
        let (c, say) = decide(&cfg(), &Carry::default(), &one(open(vec![pr(7, "red", "build,lint")])), 1000);
        assert_eq!(say.topics(1000)["pr/r/7"]["fail"], "build,lint");
        assert_eq!(carried_topics(&c)["pr/r/7"]["fail"], "build,lint");
        let (c, say) = decide(&cfg(), &c, &one(open(vec![pr(7, "green", "")])), 1090);
        assert_eq!(say.topics(1090)["pr/r/7"]["fail"], "");
        assert_eq!(carried_topics(&c)["pr/r/7"]["fail"], "");
    }

    #[test_id(tvzdirj)]
    #[test]
    fn a_red_hand_off_names_its_failing_checks() {
        let said = hear(&mut Carry::default(), &PrResult { fail: "gate".into(), ..result(7, "red") }).unwrap();
        assert_eq!(said.topics(5)["pr/r/7"]["fail"], "gate");
    }

    #[test_id(tt46hzw)]
    #[test]
    fn a_handed_off_red_keeps_its_failing_checks_in_the_carry_until_the_poll_moves_the_pr() {
        let (mut c, _) = decide(&cfg(), &Carry::default(), &one(open(vec![pr(7, "pending", "")])), 1000);
        hear(&mut c, &PrResult { fail: "gate".into(), ..result(7, "red") });
        let c: Carry = serde_json::from_str(&serde_json::to_string(&c).unwrap()).unwrap();
        assert_eq!(carried_topics(&c)["pr/r/7"]["fail"], "gate");
        let (c, _) = decide(&cfg(), &c, &one(open(vec![pr(7, "pending", "")])), 1090);
        assert_eq!(carried_topics(&c)["pr/r/7"]["fail"], "gate", "the poll has not caught up");
        let (c, _) = decide(&cfg(), &c, &one(open(vec![pr(7, "red", "build")])), 1180);
        assert_eq!(carried_topics(&c)["pr/r/7"]["fail"], "build");
    }

    #[test_id(tss0t8x)]
    #[test]
    fn a_pr_still_red_is_republished_only_when_the_set_of_failing_checks_changes() {
        let (c, _) = decide(&cfg(), &Carry::default(), &one(open(vec![pr(7, "red", "build")])), 1000);
        let (c, say) = decide(&cfg(), &c, &one(open(vec![pr(7, "red", "build,lint")])), 1090);
        let want = Topics::from([("pr/r/7".to_string(), json!({ "state": "FAIL RED", "sha": "", "at": 1000, "fail": "build,lint" }))]);
        assert_eq!((say.topics(1090), carried_topics(&c)), (want.clone(), want));
        assert_eq!(decide(&cfg(), &c, &one(open(vec![pr(7, "red", "lint,build")])), 1180).1, Said::default(), "a reordering is no change");
    }

    #[test_id(tb653em)]
    #[test]
    fn a_pr_carried_without_failing_checks_loads_and_names_none() {
        let old: Tracked = serde_json::from_str(r#"{"status":"red","title":"t7"}"#).unwrap();
        let carry = Carry { repos: BTreeMap::from([("r".into(), RepoCarry { prs: BTreeMap::from([(7, old)]), ..RepoCarry::default() })]), ..Carry::default() };
        assert_eq!(carried_topics(&carry)["pr/r/7"]["fail"], "");
    }

    #[test_id(tvl145q)]
    #[test]
    fn a_pr_a_hand_off_called_finished_is_not_republished_as_open() {
        let (mut c, _) = decide(&cfg(), &Carry::default(), &one(open(vec![pr(7, "green", "")])), 1000);
        assert_eq!(carried_topics(&c)["pr/r/7"]["state"], "GREEN");
        hear(&mut c, &result(7, "merged"));
        assert!(carried_topics(&c).is_empty());
    }

    #[test_id(tduzaiq)]
    #[test]
    fn a_terminal_hand_off_is_dropped_at_the_first_answered_poll_that_has_no_such_pr() {
        let mut c = Carry::default();
        assert_eq!(heard(&mut c, &result(9, "merged")), Some("MERGED"));
        assert_eq!(heard(&mut c, &result(9, "closed")), None, "one terminal line per PR");
        assert_eq!(c.repos["r"].said.len(), 1);
        assert!(c.repos["r"].prs.is_empty(), "a hand-off adds no PR to ask about");
        assert!(decide(&cfg(), &c, &one(RepoObs::default()), 1000).0.repos["r"].said.contains_key(&9), "an unanswered poll keeps it");
        assert!(decide(&cfg(), &c, &one(open(vec![])), 1000).0.repos["r"].said.is_empty());
    }

    #[test_id(tc4gyc8)]
    #[test]
    fn a_red_hand_off_is_refused_again_once_the_poll_holds_the_pr_red() {
        let mut c = Carry::default();
        assert_eq!(heard(&mut c, &result(7, "red")), Some("FAIL RED"));
        let (c, say) = decide(&cfg(), &c, &one(open(vec![pr(7, "red", "x")])), 1000);
        assert_eq!(states(&say), [(7, "FAIL RED")]);
        let mut c = c;
        assert_eq!(heard(&mut c, &result(7, "red")), None, "the poll holds it red");
        assert_eq!(heard(&mut c, &result(7, "merged")), Some("MERGED"));
    }

    fn wakes_sent(branch: &str, statuses: &[&str]) -> Vec<(String, String)> {
        use runtime::taskrig::TaskRig;
        let answers = std::sync::Arc::new(std::sync::Mutex::new(statuses.iter().map(|s| s.to_string()).collect::<Vec<_>>()));
        let branch = branch.to_string();
        let observe = move |_: &str| {
            let status = answers.lock().unwrap().remove(0);
            let obs = open(vec![OpenPr { branch: branch.clone(), ..pr(7, &status, "") }]);
            serde_json::to_string(&one(obs)).map_err(|e| e.to_string())
        };
        let mut rig = TaskRig::new(1, cfg().registration()).unwrap().double(OBSERVE, observe).double(PUBLISH, |_| Ok(String::new()));
        let (_, stream, kind) = PrNotify::boot();
        rig.tick(stream, kind).unwrap();
        for _ in 1..statuses.len() {
            rig.advance(cfg().interval_ms).unwrap();
        }
        rig.journaled().into_iter().filter(|e| e.stream.0 != STREAM && e.kind.tag.ends_with("_wanted") || e.kind.tag == "landing.wanted").map(|e| (e.stream.0, e.kind.tag)).collect()
    }

    #[test_id(tpv0cgq)]
    #[test]
    fn a_pr_whose_state_changed_wakes_the_task_that_owns_its_branch_and_an_unchanged_one_wakes_nobody() {
        use crate::tasks::a::{batcher_forge, landing, publish, queue_step};
        for (branch, stream, tag) in [
            ("spira/queue/b1", queue_step::STREAM, batcher_forge::SETTLE_WANTED),
            ("spira/publish/b1", publish::STREAM, queue_step::PUBLISH_WANTED),
            ("spira/sp-x", landing::STREAM, landing::LAND_WANTED),
        ] {
            let sent = wakes_sent(branch, &["pending", "pending", "pending"]);
            assert_eq!(sent, [(stream.to_string(), tag.to_string())], "{branch}: opened once, unchanged after");
            let sent = wakes_sent(branch, &["pending", "green"]);
            assert_eq!(sent.len(), 2, "{branch}: a new state wakes it again: {sent:?}");
        }
        assert_eq!(wakes_sent("feature/other", &["pending", "green"]), vec![], "a branch no task owns wakes nobody");
    }
}
