//! The deploy verdict, DEPLOYED, DEPLOY FAILED or NOT LIVE, for each forge tip move, and the
//! newest daily acceptance run's. A DEPLOYED is told nowhere; only DEPLOY FAILED and NOT LIVE
//! are notes to the operator. It ticks when a push or check delivery wakes it and at the time
//! it armed for a queued commit's give-up; each tick asks the world for one snapshot, and the
//! decision over snapshot and carried state is `decide`, which does no IO.
//! Topic: a condition, retained on `watch/deploy-verdict/<repo>` from a failed deploy until a later
//! one succeeds; and, for the home repo, the newest completed daily acceptance run on main when it
//! did not succeed, held as `ACCEPTANCE RED` with its failure lines until a later run succeeds. The
//! same failure lines on a later red run are the same condition; different ones replace it.
//! The `pr/<repo>/<n>` topics are the publishing tasks': `queue.step` and `publish`.

pub mod config;
mod effects;
pub use effects::operator_note;
mod reads;
mod row;
mod runs;
pub use row::{TaskRow, CLASSES};

use std::collections::BTreeMap;

use runtime::event::*;
use runtime::rows::Part;
use serde::{Deserialize, Serialize};

use super::{answers_observe, carried};
use task_kernel::watch_topics::{self, Watched};

pub const STREAM: &str = "watch.deploy-verdict";
pub const TICK: EventKindTag = "deploy.verdict.tick";
pub const STATE: EventKindTag = "deploy.verdict.state";
pub const OBSERVE: &str = "deploy.verdict.observe";
pub const OPERATOR_NOTE: &str = "operator.note";
pub const NAME: &str = "deploy.verdict";
/// The row its conditions are retained under: `watch/deploy-verdict/<repo>`.
pub const WATCH_ROW: &str = "deploy-verdict";

const ROW_PARTS: &[Part] = &[
    Part::Map {
        name: "repos",
        drop: &[],
    },
    Part::Field("watch"),
];

const OBSERVE_DEADLINE_MS: u64 = 120_000;
const DEADLINE_MS: u64 = 10_000;
/// The shortest time between two of its looks: deliveries of one push and its checks arrive together.
pub const CADENCE_MS: u64 = 5_000;
/// How many judged commits a repo remembers, so a merge seen after its tip's verdict gets no second.
const JUDGED_KEPT: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeployVerdict {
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
    pub watch: Watched,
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
    pub watch: Option<EffectSpec>,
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
    watch_topics::cut(
        &mut why,
        watch_topics::LINE_BYTES.saturating_sub(head.len() + red.url.len() + 2 + '…'.len_utf8()),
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
    watch_topics::cut(
        &mut why,
        watch_topics::LINE_BYTES.saturating_sub(head.len() + red.url.len() + 2 + '…'.len_utf8()),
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
pub fn decide(cfg: &DeployVerdict, carry: &Carry, snap: &Snapshot, now: u64) -> (Carry, Said) {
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
            &format!(
                "acceptance-red/{}",
                watch_topics::digest_id("acc", &red.lines.join("\n"))
            ),
            repo,
            || acceptance_line(repo, red),
        )
    }));
    say.watch = c.watch.pass(WATCH_ROW, held, now * 1000);
    (c, say)
}

impl DeployVerdict {
    pub fn registration(self) -> Registration {
        Registration::new(NAME, self).with_rows(runtime::row_codec!(STREAM, STATE, ROW_PARTS))
    }

    /// The earliest give-up of a queued commit still ahead, armed so the task looks then with no delivery.
    fn giveup_due(&self, carry: &Carry, now_ms: u64) -> Option<Command> {
        let due = carry
            .repos
            .values()
            .flat_map(|rc| rc.deploys.iter())
            .map(|d| (d.at + self.deploy_giveup_secs + 1) * 1000)
            .filter(|at| *at > now_ms)
            .min();
        due.map(|at| Command::Due { at })
    }

    pub fn boot() -> (&'static str, &'static str, EventKind) {
        ("deploy.verdict/boot", STREAM, EventKind::new(TICK, ""))
    }
}

impl Handler for DeployVerdict {
    fn interests(&self) -> &[EventKindTag] {
        &[TICK, EFFECT_SUCCEEDED, EFFECT_FAILED, EFFECT_TIMED_OUT]
    }

    fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        if ev.stream.0 != STREAM {
            return vec![];
        }
        if ev.kind.tag == TICK {
            let carry = carried::<Carry>(view, &ev.stream, STATE);
            let input = serde_json::to_string(&carry).unwrap_or_default();
            let mut cmds = vec![Command::Probe(EffectSpec::probe(
                OBSERVE,
                input,
                OBSERVE_DEADLINE_MS,
            ))];
            cmds.extend(self.giveup_due(&carry, ev.at));
            cmds.extend(
                watch_topics::say_again(WATCH_ROW, &carry.watch.published, ev.at)
                    .map(Command::Effect),
            );
            return cmds;
        }
        if let Some(again) = watch_topics::again(
            view,
            ev,
            &carried::<Carry>(view, &ev.stream, STATE).watch.published,
        ) {
            return vec![Command::Effect(again)];
        }
        if !answers_observe(view, ev, OBSERVE) || ev.kind.tag != EFFECT_SUCCEEDED {
            return vec![];
        }
        let Ok(snap) = serde_json::from_str::<Snapshot>(&ev.kind.body) else {
            return vec![];
        };
        let now = ev.at / 1000;
        let carry = carried::<Carry>(view, &ev.stream, STATE);
        let (next, say) = decide(self, &carry, &snap, now);
        ctx.event()
            .set("deploy_verdict.said", say.notes.len() as u64);
        let mut cmds: Vec<Command> = self.giveup_due(&next, ev.at).into_iter().collect();
        if next != carry {
            cmds.push(Command::Emit(EventKind::new(
                STATE,
                &serde_json::to_string(&next).unwrap_or_default(),
            )));
        }
        cmds.extend(say.watch.map(Command::Effect));
        for n in say.notes {
            let input = serde_json::to_string(&n).unwrap_or_default();
            cmds.push(Command::Effect(EffectSpec::keyed(
                OPERATOR_NOTE,
                format!("{NAME}:note:{now}:{:016x}", runtime::event::fnv1a(&input)),
                input,
                DEADLINE_MS,
            )));
        }
        cmds
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rigs;

    fn cfg() -> DeployVerdict {
        DeployVerdict {
            deploy_giveup_secs: 600,
        }
    }

    fn run(conclusion: &str, id: u64) -> Run {
        Run {
            conclusion: conclusion.into(),
            secs: 125,
            url: "http://run".into(),
            id,
            sha: "feedfacefeedface".into(),
            failed: vec!["step x failed".into()],
            unread: None,
        }
    }

    fn queued(sha: &str, at: u64) -> Carry {
        let mut c = Carry::default();
        c.repos.insert(
            "r".into(),
            RepoCarry {
                deploys: vec![Deploy {
                    sha: sha.into(),
                    at,
                }],
                ..Default::default()
            },
        );
        c
    }

    fn obs(sha: &str, run: DeployRun) -> Snapshot {
        Snapshot {
            repos: vec![(
                "r".into(),
                RepoObs {
                    runs: [(sha.to_string(), run)].into(),
                    slug: "o/r".into(),
                    ..Default::default()
                },
            )],
        }
    }

    fn tip(t: &str) -> Snapshot {
        Snapshot {
            repos: vec![(
                "r".into(),
                RepoObs {
                    tip: Some(t.into()),
                    ..Default::default()
                },
            )],
        }
    }

    #[test_id(tmzyorj)]
    #[test]
    fn a_green_deploy_is_judged_and_told_to_nobody() {
        let (c, say) = decide(
            &cfg(),
            &queued("abc", 0),
            &obs("abc", DeployRun::Completed(run("success", 5))),
            10,
        );
        assert!(say.notes.is_empty() && say.watch.is_none());
        assert_eq!(c.repos["r"].judged, vec!["abc".to_string()]);
        assert!(c.repos["r"].deploys.is_empty());
    }

    #[test_id(tl28199)]
    #[test]
    fn a_red_deploy_notes_the_operator_and_holds_a_condition() {
        let (c, say) = decide(
            &cfg(),
            &queued("abcdefghijk", 0),
            &obs("abcdefghijk", DeployRun::Completed(run("failure", 5))),
            10,
        );
        assert_eq!(say.notes.len(), 1);
        assert_eq!(say.notes[0].subject, "DEPLOY FAILED [r] abcdefghi");
        assert!(say.notes[0].body.contains("failure in 2m5s"));
        assert!(say.watch.is_some());
        assert_eq!(
            c.repos["r"].deploy_red.as_ref().unwrap().lines,
            ["step x failed"]
        );
    }

    #[test_id(tjsv2r4)]
    #[test]
    fn a_later_green_run_replaces_an_earlier_red_and_clears_it() {
        let (c, _) = decide(
            &cfg(),
            &queued("a", 0),
            &obs("a", DeployRun::Completed(run("failure", 5))),
            10,
        );
        let mut c = c;
        c.repos.get_mut("r").unwrap().deploys.push(Deploy {
            sha: "b".into(),
            at: 11,
        });
        let (c, say) = decide(
            &cfg(),
            &c,
            &obs("b", DeployRun::Completed(run("success", 6))),
            20,
        );
        assert!(c.repos["r"].deploy_red.is_none());
        assert!(say.watch.is_some());
    }

    #[test_id(t0dnqoo)]
    #[test]
    fn an_older_run_judged_late_does_not_replace_a_newer_verdict() {
        let mut c = queued("old", 0);
        c.repos.get_mut("r").unwrap().deploy_run_judged = 9;
        let (c, say) = decide(
            &cfg(),
            &c,
            &obs("old", DeployRun::Completed(run("failure", 3))),
            10,
        );
        assert!(c.repos["r"].deploy_red.is_none());
        assert_eq!(say.notes.len(), 1);
    }

    #[test_id(txlhvll)]
    #[test]
    fn an_unreadable_failure_is_said_instead_of_lines() {
        let mut r = run("failure", 5);
        r.unread = Some("403".into());
        let (c, _) = decide(
            &cfg(),
            &queued("a", 0),
            &obs("a", DeployRun::Completed(r)),
            10,
        );
        assert_eq!(
            c.repos["r"].deploy_red.as_ref().unwrap().lines,
            ["the run's failure lines could not be read: 403"]
        );
    }

    #[test_id(t75keou)]
    #[test]
    fn a_commit_with_no_run_yet_stays_queued_until_the_give_up() {
        let s = obs("a", DeployRun::NotYet);
        let (c, say) = decide(&cfg(), &queued("a", 0), &s, 600);
        assert!(say.notes.is_empty());
        assert_eq!(c.repos["r"].deploys.len(), 1);
        let (c, say) = decide(&cfg(), &queued("a", 0), &s, 601);
        assert_eq!(say.notes.len(), 1);
        assert!(say.notes[0]
            .body
            .contains("no completed deploy.yml run for a after 601s"));
        assert_eq!(c.repos["r"].judged, vec!["a".to_string()]);
    }

    #[test_id(t01l0bn)]
    #[test]
    fn a_repo_with_no_deploy_workflow_is_not_live_at_once_with_its_declared_text() {
        let mut s = obs("a", DeployRun::NoWorkflow);
        s.repos[0].1.declared.insert("a".into(), "run make".into());
        let (_, say) = decide(&cfg(), &queued("a", 0), &s, 1);
        assert_eq!(say.notes[0].subject, "NOT LIVE [r] a");
        assert!(say.notes[0].body.contains("no deploy.yml on o/r"));
        assert!(say.notes[0].body.contains("Declared deploy: run make"));
    }

    #[test_id(t7oxgdw)]
    #[test]
    fn a_question_the_forge_did_not_answer_leaves_the_commit_queued() {
        let s = Snapshot {
            repos: vec![("r".into(), RepoObs::default())],
        };
        let (c, say) = decide(&cfg(), &queued("a", 0), &s, 99_999);
        assert!(say.notes.is_empty());
        assert_eq!(c.repos["r"].deploys.len(), 1);
    }

    #[test_id(tzo578n)]
    #[test]
    fn the_home_repo_gets_no_deploy_verdict_and_drops_a_commit_past_the_give_up() {
        let mut s = obs("a", DeployRun::NotYet);
        s.repos[0].1.home = true;
        let (c, say) = decide(&cfg(), &queued("a", 0), &s, 10);
        assert!(say.notes.is_empty() && c.repos["r"].judged.is_empty());
        assert_eq!(c.repos["r"].deploys.len(), 1);
        let (c, _) = decide(&cfg(), &queued("a", 0), &s, 601);
        assert!(c.repos["r"].deploys.is_empty() && c.repos["r"].judged.is_empty());
    }

    #[test_id(th8urqz)]
    #[test]
    fn a_tip_move_queues_the_new_tip_but_the_first_tip_seen_queues_nothing() {
        let (c, _) = decide(&cfg(), &Carry::default(), &tip("t1"), 5);
        assert!(c.repos["r"].deploys.is_empty());
        assert_eq!(c.repos["r"].tip, "t1");
        let (c, _) = decide(&cfg(), &c, &tip("t2"), 9);
        assert_eq!(
            c.repos["r"].deploys,
            vec![Deploy {
                sha: "t2".into(),
                at: 9
            }]
        );
        assert_eq!(c.repos["r"].tip, "t2");
    }

    #[test_id(tr2wagn)]
    #[test]
    fn a_tip_already_judged_or_queued_is_not_queued_again() {
        let mut rc = RepoCarry {
            tip: "t1".into(),
            judged: vec!["j".into()],
            deploys: vec![Deploy {
                sha: "q".into(),
                at: 1,
            }],
            ..Default::default()
        };
        assert!(!rc.moved_to("j") && !rc.moved_to("q") && !rc.moved_to("t1"));
        assert!(rc.moved_to("new"));
        rc.tip.clear();
        assert!(!rc.moved_to("new"));
    }

    #[test_id(th3iwzx)]
    #[test]
    fn only_the_newest_sixty_four_judged_commits_are_remembered() {
        let mut c = Carry::default();
        c.repos.insert(
            "r".into(),
            RepoCarry {
                judged: (0..64).map(|i| format!("j{i}")).collect(),
                deploys: vec![Deploy {
                    sha: "n".into(),
                    at: 0,
                }],
                ..Default::default()
            },
        );
        let (c, _) = decide(
            &cfg(),
            &c,
            &obs("n", DeployRun::Completed(run("success", 1))),
            1,
        );
        let j = &c.repos["r"].judged;
        assert_eq!((j.len(), j[0].as_str(), j[63].as_str()), (64, "j1", "n"));
    }

    #[test_id(td16xiw)]
    #[test]
    fn a_repo_the_snapshot_no_longer_lists_is_forgotten() {
        let (c, _) = decide(&cfg(), &queued("a", 0), &Snapshot::default(), 5);
        assert!(c.repos.is_empty());
    }

    #[test_id(thr0soh)]
    #[test]
    fn a_red_acceptance_run_is_held_until_a_newer_green_one() {
        let mut s = tip("t");
        s.repos[0].1.acceptance = Some(DeployRun::Completed(run("failure", 7)));
        let (c, say) = decide(&cfg(), &Carry::default(), &s, 50);
        assert!(say.notes.is_empty());
        let held = &c.watch.held;
        assert_eq!(held.len(), 1);
        assert!(held[0].line.starts_with("ACCEPTANCE RED [r] feedfacef:"));
        let same = decide(&cfg(), &c, &s, 60).0;
        assert_eq!(same.watch.held, c.watch.held);
        s.repos[0].1.acceptance = Some(DeployRun::Completed(run("success", 8)));
        let (c, _) = decide(&cfg(), &c, &s, 70);
        assert!(c.watch.held.is_empty());
    }

    #[test_id(ty0i6cy)]
    #[test]
    fn an_acceptance_run_no_newer_than_the_judged_one_changes_nothing() {
        let mut rc = RepoCarry {
            acceptance_run_judged: 7,
            ..Default::default()
        };
        acceptance_judged(&run("failure", 7), 1, &mut rc);
        assert!(rc.acceptance_red.is_none());
    }

    #[test_id(t98wmfs)]
    #[test]
    fn a_red_line_is_cut_before_its_url() {
        let red = Red {
            sha: "abcdefghijkl".into(),
            url: "http://u".into(),
            lines: vec!["x".repeat(5_000)],
            at: 0,
        };
        let line = red_line("r", &red);
        assert!(line.ends_with(" http://u") && line.len() <= watch_topics::LINE_BYTES + 8);
        let none = Red {
            lines: vec![],
            ..red
        };
        assert!(red_line("r", &none).contains("no failure annotation on the run"));
    }

    #[test_id(tdkqvbl)]
    #[test]
    fn the_give_up_wake_is_the_earliest_queued_commit_still_ahead() {
        let mut c = queued("a", 100);
        c.repos.get_mut("r").unwrap().deploys.push(Deploy {
            sha: "b".into(),
            at: 50,
        });
        match cfg().giveup_due(&c, 0) {
            Some(Command::Due { at }) => assert_eq!(at, 651_000),
            _ => panic!("no Due"),
        }
        assert!(cfg().giveup_due(&c, 800_000).is_none());
    }

    fn rig(world: Snapshot) -> runtime::taskrig::TaskRig {
        rigs::watching(cfg().registration(), OBSERVE, move || {
            serde_json::to_string(&world).unwrap()
        })
        .double(OPERATOR_NOTE, |_| Ok(String::new()))
    }

    #[test_id(t9wias2)]
    #[test]
    fn a_tick_asks_the_observe_once_and_a_quiet_world_sends_no_note() {
        let mut rig = rig(Snapshot::default());
        rigs::tick(&mut rig, STREAM, TICK);
        assert_eq!(rigs::asked(&rig, OBSERVE), 1);
        assert_eq!(rigs::asked(&rig, OPERATOR_NOTE), 0);
    }

    #[test_id(t97t51l)]
    #[test]
    fn an_observe_answer_with_a_red_deploy_sends_the_note_and_publishes_the_condition() {
        let world = obs("a", DeployRun::Completed(run("failure", 5)));
        let mut rig = rig(world);
        rig.deliver(
            STREAM,
            EventKind::new(STATE, &serde_json::to_string(&queued("a", 0)).unwrap()),
        )
        .unwrap();
        rigs::tick(&mut rig, STREAM, TICK);
        assert_eq!(rigs::asked(&rig, OPERATOR_NOTE), 1);
        assert_eq!(rigs::set_subjects(&rig), vec!["r".to_string()]);
    }

    #[test_id(tdi2q6b)]
    #[test]
    fn a_failed_or_timed_out_observe_changes_nothing() {
        let mut rig = runtime::taskrig::TaskRig::new(1, cfg().registration())
            .unwrap()
            .timing_out();
        rigs::tick(&mut rig, STREAM, TICK);
        assert!(rig.journaled().iter().all(|e| e.kind.tag != STATE));
        assert_eq!(rigs::asked(&rig, OPERATOR_NOTE), 0);
    }

    #[test_id(tujlcet)]
    #[test]
    fn an_observe_body_that_is_not_a_snapshot_is_ignored() {
        let mut rig = rigs::watching(cfg().registration(), OBSERVE, || "[".into());
        rigs::tick(&mut rig, STREAM, TICK);
        assert!(rig.journaled().iter().all(|e| e.kind.tag != STATE));
    }
}

/// What this task asks of the host's effects.
pub trait HostBinding: crate::Host {
    fn pr_snapshot(&self, input: &str) -> Result<String, String>;
    fn operator_note(&self, input: &str) -> Result<String, String>;
}
