//! DEPLOY VERDICT: DEPLOYED, DEPLOY FAILED or NOT LIVE for each forge tip move, and the newest
//! daily acceptance run's. A DEPLOYED is told nowhere; DEPLOY FAILED and NOT LIVE are notes to the
//! operator. A wake asks for one snapshot of the forge (`deploy.verdict.observe`, a request a
//! program answers) and says again what the row holds; the answer is decided against the carry.
//! A failed deploy is held on `watch/deploy-verdict/<repo>` until a later one succeeds, and the
//! home repo's newest completed daily acceptance run that did not succeed is held as
//! `ACCEPTANCE RED` with its failure lines until a later run succeeds; the same failure lines on a
//! later red run are the same condition. The `pr/<repo>/<n>` topics are the publishing tasks'.

use std::collections::BTreeMap;

use conditions::{cut, digest_id, fnv1a, resend, Change, Watching, LINE_BYTES};
use decider::{Ask, Decider, Decision, Effect, Event, Input, Outcome, Request, Values, PUBLISH};
use serde::{Deserialize, Serialize};

pub const NAME: &str = "deploy.verdict";
pub const STREAM: &str = "watch.deploy-verdict";
pub const TICK: &str = "deploy.verdict.tick";
pub const STATE: &str = "deploy.verdict.state";
pub const OBSERVE: &str = "deploy.verdict.observe";
pub const OPERATOR_NOTE: &str = "operator.note";
/// The shortest time between two looks: the deliveries of one push and its checks arrive together.
pub const CADENCE_MS: u64 = 5_000;
pub const GIVEUP_KEY: &str = "SPIRA_PR_DEPLOY_GIVEUP";
/// The row its conditions are retained under: `watch/deploy-verdict/<repo>`.
pub const WATCH_ROW: &str = "deploy-verdict";

const OBSERVE_DEADLINE_MS: u64 = 120_000;
const DEADLINE_MS: u64 = 10_000;
const PUBLISH_DEADLINE_MS: u64 = 10_000;
/// How many judged commits a repo remembers, so a merge seen after its tip's verdict gets no second.
const JUDGED_KEPT: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub deploy_giveup_secs: u64,
}

/// A landed commit awaiting its deploy verdict.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Deploy {
    pub sha: String,
    pub at: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoCarry {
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
        !self.tip.is_empty()
            && self.tip != tip
            && !self.judged.iter().any(|s| s == tip)
            && !self.deploys.iter().any(|d| d.sha == tip)
    }
}

/// Carried between ticks, as the body of the latest `deploy.verdict.state` event; it is also the
/// question each observe asks: which tracked PRs and queued merges does the forge now settle.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Carry {
    pub repos: BTreeMap<String, RepoCarry>,
    #[serde(default)]
    pub watch: Watching,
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

/// One repository as the forge showed it; an absent `runs` entry is a question the forge did not answer.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoObs {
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

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Said {
    pub notes: Vec<Note>,
    /// The publish that takes `watch/deploy-verdict/<repo>` to what now holds.
    pub watch: Option<Change>,
}

fn short(sha: &str) -> &str {
    sha.get(..9).unwrap_or(sha)
}

/// Queues the deploy of a forge tip no earlier pass has seen: a merge, a direct push or a hand landing.
fn follow_tip(obs: &RepoObs, now: u64, rc: &mut RepoCarry) {
    let Some(tip) = &obs.tip else { return };
    if rc.moved_to(tip) {
        rc.deploys.push(Deploy {
            sha: tip.clone(),
            at: now,
        });
    }
    rc.tip = tip.clone();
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
            Some(DeployRun::NoWorkflow) => not_live(
                repo,
                &d,
                &format!("no deploy.yml on {}", obs.slug),
                obs,
                say,
            ),
            Some(DeployRun::NotYet) if waited > giveup => not_live(
                repo,
                &d,
                &format!(
                    "no completed deploy.yml run for {} after {waited}s",
                    short(&d.sha)
                ),
                obs,
                say,
            ),
            _ => {
                rc.deploys.push(d);
                continue;
            }
        }
        rc.judged.push(d.sha);
        rc.judged
            .drain(..rc.judged.len().saturating_sub(JUDGED_KEPT));
    }
}

fn completed(repo: &str, d: &Deploy, run: &Run, rc: &mut RepoCarry, say: &mut Said) {
    let verdict = if run.conclusion == "success" {
        "DEPLOYED"
    } else {
        "DEPLOY FAILED"
    };
    // Runs finish out of order, and queue order is not landing order; run ids grow as commits land.
    if run.id >= rc.deploy_run_judged {
        rc.deploy_run_judged = run.id;
        rc.deploy_red = (verdict == "DEPLOY FAILED").then(|| {
            let lines = match &run.unread {
                Some(why) => vec![format!("the run's failure lines could not be read: {why}")],
                None => run.failed.clone(),
            };
            Red {
                sha: d.sha.clone(),
                url: run.url.clone(),
                lines,
                at: d.at,
            }
        });
    }
    if verdict == "DEPLOY FAILED" {
        let (sha, concl) = (&d.sha, &run.conclusion);
        say.notes.push(Note {
            subject: format!("{verdict} [{repo}] {}", short(sha)),
            body: format!(
                "{verdict}: [{repo}]\nCommit: {sha}\nRun: {concl} in {}m{}s\n{}\n",
                run.secs / 60,
                run.secs % 60,
                run.url
            ),
        });
    }
}

fn red_line(repo: &str, red: &Red) -> String {
    let head = format!("DEPLOY FAILED [{repo}] {}:", short(&red.sha));
    let mut why = if red.lines.is_empty() {
        "no failure annotation on the run".to_string()
    } else {
        red.lines.join("; ").replace(['\n', '\r'], " ")
    };
    // The condition bound cuts a line from its end, which is where the URL is.
    cut(
        &mut why,
        LINE_BYTES.saturating_sub(head.len() + red.url.len() + 2 + '…'.len_utf8()),
    );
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
        Red {
            sha: run.sha.clone(),
            url: run.url.clone(),
            lines,
            at: now,
        }
    });
}

fn acceptance_line(repo: &str, red: &Red) -> String {
    let head = format!("ACCEPTANCE RED [{repo}] {}:", short(&red.sha));
    let mut why = if red.lines.is_empty() {
        "no failure annotation on the run".to_string()
    } else {
        red.lines.join("; ").replace(['\n', '\r'], " ")
    };
    cut(
        &mut why,
        LINE_BYTES.saturating_sub(head.len() + red.url.len() + 2 + '…'.len_utf8()),
    );
    format!("{head} {why} {}", red.url)
}

/// Says what was observed instead of a run.
fn not_live(repo: &str, d: &Deploy, observed: &str, obs: &RepoObs, say: &mut Said) {
    let commit = short(&d.sha);
    let headline = format!("NOT LIVE [{repo}] {commit}: {observed}");
    let declared = obs
        .declared
        .get(&d.sha)
        .map(|text| format!("Declared deploy: {text}\n"))
        .unwrap_or_default();
    say.notes.push(Note {
        subject: format!("NOT LIVE [{repo}] {commit}"),
        body: format!("{headline}\n{declared}"),
    });
}

/// The messages a snapshot calls for, and the state to carry into the next tick.
fn judge(cfg: &Config, carry: &Carry, snap: &Snapshot, now: u64) -> (Carry, Said) {
    let mut c = carry.clone();
    let mut say = Said::default();
    for (repo, obs) in &snap.repos {
        let mut rc = c.repos.remove(repo).unwrap_or_default();
        follow_tip(obs, now, &mut rc);
        deploys(repo, obs, now, cfg.deploy_giveup_secs, &mut rc, &mut say);
        if let Some(DeployRun::Completed(run)) = &obs.acceptance {
            acceptance_judged(run, now, &mut rc);
        }
        c.repos.insert(repo.clone(), rc);
    }
    c.repos
        .retain(|repo, _| snap.repos.iter().any(|(observed, _)| observed == repo));
    let red = c
        .repos
        .iter()
        .filter_map(|(repo, rc)| rc.deploy_red.as_ref().map(|red| (repo, red)));
    let mut held: Vec<_> = red
        .map(|(repo, red)| {
            c.watch
                .kept(&format!("deploy-failed/{}", red.sha), repo, || {
                    red_line(repo, red)
                })
        })
        .collect();
    let acceptance = c
        .repos
        .iter()
        .filter_map(|(repo, rc)| rc.acceptance_red.as_ref().map(|red| (repo, red)));
    held.extend(acceptance.map(|(repo, red)| {
        c.watch.kept(
            &format!("acceptance-red/{}", digest_id("acc", &red.lines.join("\n"))),
            repo,
            || acceptance_line(repo, red),
        )
    }));
    say.watch = c.watch.pass(WATCH_ROW, held, now * 1000);
    (c, say)
}

/// The earliest give-up of a queued commit still ahead, so the row looks then with no delivery.
fn giveup_due(cfg: &Config, carry: &Carry, now_ms: u64) -> Option<u64> {
    carry
        .repos
        .values()
        .flat_map(|rc| rc.deploys.iter())
        .map(|d| (d.at + cfg.deploy_giveup_secs + 1) * 1000)
        .filter(|at| *at > now_ms)
        .min()
}

fn request(name: &str, key: String, input: String, deadline_ms: u64) -> Request {
    Request {
        name: name.to_string(),
        key,
        input,
        deadline_ms,
    }
}

/// What the row has published, said again: the publisher may have lost it.
fn say_again(published: &conditions::Published, now_ms: u64) -> Option<Effect> {
    let input = conditions::carried(WATCH_ROW, published);
    (!input.is_empty()).then(|| {
        Effect::Request(request(
            PUBLISH,
            conditions::held_key(WATCH_ROW, now_ms),
            input,
            PUBLISH_DEADLINE_MS,
        ))
    })
}

#[derive(Default)]
pub struct Decide;

impl Decide {
    fn woke(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let carry = input.carried;
        let mut effects = vec![Effect::Probe(request(
            OBSERVE,
            String::new(),
            serde_json::to_string(carry).unwrap_or_default(),
            OBSERVE_DEADLINE_MS,
        ))];
        effects.extend(say_again(&carry.watch.published, input.now_ms));
        Decision {
            effects,
            carry: carry.clone(),
            next_wake_ms: giveup_due(input.config, carry, input.now_ms),
        }
    }

    fn looked(&self, input: &Input<'_, Carry, Config>, snap: &Snapshot) -> Decision<Carry> {
        let now = input.now_ms / 1000;
        let (next, said) = judge(input.config, input.carried, snap, now);
        let mut effects: Vec<Effect> = said.watch.map(Effect::Publish).into_iter().collect();
        effects.extend(said.notes.iter().map(|n| {
            let note = serde_json::to_string(n).unwrap_or_default();
            Effect::Request(request(
                OPERATOR_NOTE,
                format!("{NAME}:note:{now}:{:016x}", fnv1a(&note)),
                note,
                DEADLINE_MS,
            ))
        }));
        Decision {
            effects,
            next_wake_ms: giveup_due(input.config, &next, input.now_ms),
            carry: next,
        }
    }
}

impl Decider for Decide {
    type State = Carry;
    type Config = Config;

    const ROWS: &'static [decider::Row] = &[decider::Row::Map("repos"), decider::Row::Field("watch")];
    const FORGE: &'static [decider::ForgeKind] = &[decider::ForgeKind::Push, decider::ForgeKind::Check];

    fn min_gap_ms(_: &Config) -> u64 {
        CADENCE_MS
    }

    fn configure(values: &Values) -> Result<Config, String> {
        Ok(Config {
            deploy_giveup_secs: values.positive(GIVEUP_KEY)?,
        })
    }

    fn declares(&self) -> &[Ask] {
        &[]
    }

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let carry = input.carried;
        let unchanged = |effects: Vec<Effect>| Decision {
            effects,
            carry: carry.clone(),
            next_wake_ms: None,
        };
        let Event::Answered { asked, outcome } = input.event else {
            return self.woke(input);
        };
        match (asked.name.as_str(), outcome) {
            (
                PUBLISH,
                Outcome::TimedOut {
                    lost_at_restart: true,
                },
            ) => unchanged(
                serde_json::from_str(&asked.input)
                    .ok()
                    .and_then(|lost| resend(&lost, &carry.watch.published))
                    .map(Effect::Publish)
                    .into_iter()
                    .collect(),
            ),
            (OBSERVE, Outcome::Succeeded(body)) => match serde_json::from_str::<Snapshot>(body) {
                Ok(snap) => self.looked(input, &snap),
                Err(_) => unchanged(vec![]),
            },
            _ => unchanged(vec![]),
        }
    }
}

#[cfg(test)]
mod tests;
