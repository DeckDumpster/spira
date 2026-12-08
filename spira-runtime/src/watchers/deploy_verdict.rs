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

use std::collections::BTreeMap;

use runtime::event::*;
use runtime::rows::Part;
use serde::{Deserialize, Serialize};

use super::{answers_observe, carried};
use crate::watch_topics::{self, Watched};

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

/// A deploy verdict that needs the operator is delivered to the operator's mailbox.
pub fn declared() -> Vec<crate::compose::Declared> {
    use crate::compose::{Declared, Delivery};
    let drive = |hosted: &crate::compose::Hosted, _: &crate::compose::Drive| {
        let note = Note {
            subject: "NOT LIVE [r] 012345678".into(),
            body: "NOT LIVE [r] 012345678: no deploy.yml on o/r\n".into(),
        };
        hosted
            .run(
                OPERATOR_NOTE,
                &serde_json::to_string(&note).map_err(|e| e.to_string())?,
            )
            .map(|_| ())
    };
    vec![Declared {
        delivers: Delivery::Mail {
            mailbox: "operator",
        },
        drive,
    }]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::watchers::WATCH_PUBLISH;

    fn cfg() -> DeployVerdict {
        DeployVerdict {
            deploy_giveup_secs: 100,
        }
    }

    fn one(obs: RepoObs) -> Snapshot {
        Snapshot {
            repos: vec![("r".into(), obs)],
        }
    }

    const SHA: &str = "0123456789abcdef";
    const OLD: &str = "bdab763500000000";
    const NEW: &str = "70bf904e00000000";

    fn at_tip(tip: &str, runs: RepoObs) -> Snapshot {
        one(RepoObs {
            tip: Some(tip.into()),
            ..runs
        })
    }

    /// The forge tip moved to `SHA` after `OLD`: its deploy is queued.
    fn merged_carry() -> (Carry, Said) {
        let (c, _) = decide(
            &cfg(),
            &Carry::default(),
            &at_tip(OLD, RepoObs::default()),
            1000,
        );
        decide(&cfg(), &c, &at_tip(SHA, RepoObs::default()), 1090)
    }

    fn answered(sha: &str, run: DeployRun) -> RepoObs {
        RepoObs {
            slug: "o/r".into(),
            runs: BTreeMap::from([(sha.to_string(), run)]),
            ..RepoObs::default()
        }
    }

    fn completed(conclusion: &str, secs: u64) -> DeployRun {
        DeployRun::Completed(Run {
            conclusion: conclusion.into(),
            secs,
            url: "http://u".into(),
            ..Run::default()
        })
    }

    fn failed_run(lines: &[&str]) -> DeployRun {
        DeployRun::Completed(Run {
            conclusion: "failure".into(),
            secs: 5,
            url: "http://u".into(),
            failed: lines.iter().map(|l| l.to_string()).collect(),
            ..Run::default()
        })
    }

    fn published(say: &Said) -> crate::watch_topics::Change {
        let effect = say.watch.as_ref().expect("no watch.publish effect");
        assert_eq!(effect.name, WATCH_PUBLISH);
        serde_json::from_str(&effect.input).unwrap()
    }

    fn red_carry() -> (Carry, Said) {
        let (c, _) = merged_carry();
        decide(
            &cfg(),
            &c,
            &one(answered(SHA, failed_run(&["apply-mcp.sh failed (exit 1)"]))),
            1100,
        )
    }

    fn ran(id: u64, conclusion: &str) -> DeployRun {
        DeployRun::Completed(Run {
            id,
            conclusion: conclusion.into(),
            url: "http://u".into(),
            ..Run::default()
        })
    }

    fn acceptance(id: u64, conclusion: &str, lines: &[&str]) -> RepoObs {
        let run = Run {
            id,
            sha: "fedcba9876543210".into(),
            conclusion: conclusion.into(),
            url: "http://acc".into(),
            failed: lines.iter().map(|l| l.to_string()).collect(),
            ..Run::default()
        };
        RepoObs {
            home: true,
            acceptance: Some(DeployRun::Completed(run)),
            ..RepoObs::default()
        }
    }

    #[test_id(tpp3ol7)]
    #[test]
    fn a_forge_tip_move_queues_its_deploy_once_and_mails_nothing() {
        let (c, say) = merged_carry();
        assert!(say.notes.is_empty(), "{:?}", say.notes);
        assert_eq!(
            c.repos["r"]
                .deploys
                .iter()
                .map(|d| d.sha.as_str())
                .collect::<Vec<_>>(),
            [SHA]
        );
        let (c, say) = decide(&cfg(), &c, &at_tip(SHA, RepoObs::default()), 1180);
        assert_eq!(
            (say, c.repos["r"].deploys.len()),
            (Said::default(), 1),
            "the same tip is no second deploy"
        );
    }

    #[test_id(t5u1txd)]
    #[test]
    fn a_deploy_is_reported_when_its_run_completes() {
        let (c, _) = merged_carry();
        let (after, say) = decide(
            &cfg(),
            &c,
            &one(answered(SHA, completed("failure", 125))),
            1100,
        );
        assert_eq!(say.notes[0].subject, "DEPLOY FAILED [r] 012345678");
        assert_eq!(
            say.notes[0].body,
            "DEPLOY FAILED: [r]\nCommit: 0123456789abcdef\nRun: failure in 2m5s\nhttp://u\n"
        );
        assert!(after.repos["r"].deploys.is_empty());
    }

    #[test_id(teypfah)]
    #[test]
    fn a_failed_deploy_holds_one_condition_with_its_failure_lines() {
        let change = published(&red_carry().1);
        assert_eq!(
            (
                change.prefix.as_str(),
                change.set.keys().map(String::as_str).collect::<Vec<_>>(),
                change.clear.len()
            ),
            ("watch/deploy-verdict", vec!["r"], 0)
        );
        assert_eq!(
            change.set["r"].text,
            "DEPLOY FAILED [r] 012345678: apply-mcp.sh failed (exit 1) http://u"
        );
    }

    #[test_id(te7yayh)]
    #[test]
    fn the_condition_is_not_said_again_while_it_holds() {
        let (c, first) = red_carry();
        assert!(first.watch.is_some());
        let c: Carry = serde_json::from_str(&serde_json::to_string(&c).unwrap()).unwrap();
        let (after, say) = decide(&cfg(), &c, &one(RepoObs::default()), 1190);
        assert_eq!((say.watch, after), (None, c));
    }

    #[test_id(tvm69hi)]
    #[test]
    fn a_green_deploy_of_a_later_commit_clears_it() {
        let (c, _) = decide(
            &cfg(),
            &red_carry().0,
            &at_tip(OLD, RepoObs::default()),
            1150,
        );
        let (c, _) = decide(&cfg(), &c, &at_tip(NEW, RepoObs::default()), 1190);
        let (c, say) = decide(
            &cfg(),
            &c,
            &at_tip(NEW, answered(NEW, completed("success", 1))),
            1280,
        );
        assert_eq!(published(&say).clear, ["r"]);
        assert_eq!(c.repos["r"].deploy_red, None);
    }

    #[test_id(tnhh7eq)]
    #[test]
    fn a_green_deploy_of_an_earlier_commit_leaves_a_later_failure_standing() {
        let queued = |sha: &str| Deploy {
            sha: sha.into(),
            at: 1000,
        };
        let carry = Carry {
            repos: BTreeMap::from([(
                "r".into(),
                RepoCarry {
                    deploys: vec![queued(OLD), queued(NEW)],
                    ..RepoCarry::default()
                },
            )]),
            ..Carry::default()
        };
        let both = RepoObs {
            runs: BTreeMap::from([
                (OLD.to_string(), ran(20, "failure")),
                (NEW.to_string(), ran(10, "success")),
            ]),
            ..RepoObs::default()
        };
        let (c, _) = decide(&cfg(), &carry, &one(both), 1100);
        assert_eq!(
            c.repos["r"].deploy_red.as_ref().map(|r| r.sha.as_str()),
            Some(OLD),
            "queued first, landed last"
        );
        let (c, _) = decide(
            &cfg(),
            &carry,
            &one(answered(OLD, ran(20, "failure"))),
            1100,
        );
        let (c, say) = decide(&cfg(), &c, &one(answered(NEW, ran(10, "success"))), 1110);
        assert_eq!(
            (
                say.watch,
                c.repos["r"].deploy_red.as_ref().map(|r| r.sha.as_str())
            ),
            (None, Some(OLD))
        );
    }

    #[test_id(tkr0rsi)]
    #[test]
    fn an_earlier_commits_failure_that_finishes_after_a_later_green_holds_nothing() {
        let queued = |sha: &str| Deploy {
            sha: sha.into(),
            at: 1000,
        };
        let carry = Carry {
            repos: BTreeMap::from([(
                "r".into(),
                RepoCarry {
                    deploys: vec![queued(OLD), queued(NEW)],
                    ..RepoCarry::default()
                },
            )]),
            ..Carry::default()
        };
        let (c, _) = decide(
            &cfg(),
            &carry,
            &one(answered(NEW, ran(20, "success"))),
            1100,
        );
        let (c, say) = decide(&cfg(), &c, &one(answered(OLD, ran(10, "failure"))), 1110);
        assert_eq!(
            (say.watch, c.repos["r"].deploy_red.clone(), say.notes.len()),
            (None, None, 1),
            "the note is still sent"
        );
    }

    #[test_id(thj7o5z)]
    #[test]
    fn a_red_acceptance_run_holds_one_condition_with_its_failure_lines() {
        let (_, say) = decide(
            &cfg(),
            &Carry::default(),
            &one(acceptance(5, "failure", &["FAIL: a", "FAIL: b"])),
            1000,
        );
        let change = published(&say);
        assert_eq!(
            (
                change.prefix.as_str(),
                change.set.keys().map(String::as_str).collect::<Vec<_>>(),
                change.clear.len()
            ),
            ("watch/deploy-verdict", vec!["r"], 0)
        );
        assert_eq!(
            change.set["r"].text,
            "ACCEPTANCE RED [r] fedcba987: FAIL: a; FAIL: b http://acc"
        );
        assert!(say.notes.is_empty());
    }

    #[test_id(tlxadrl)]
    #[test]
    fn the_same_failures_on_a_later_red_run_keep_the_condition_without_a_new_delivery() {
        let (c, first) = decide(
            &cfg(),
            &Carry::default(),
            &one(acceptance(5, "failure", &["FAIL: a"])),
            1000,
        );
        assert!(first.watch.is_some());
        let (c, say) = decide(
            &cfg(),
            &c,
            &one(acceptance(6, "failure", &["FAIL: a"])),
            1090,
        );
        assert_eq!(say.watch, None);
        assert_eq!(c.repos["r"].acceptance_run_judged, 6);
    }

    #[test_id(tbp4mhd)]
    #[test]
    fn different_failures_replace_the_condition() {
        let (c, _) = decide(
            &cfg(),
            &Carry::default(),
            &one(acceptance(5, "failure", &["FAIL: a"])),
            1000,
        );
        let (_, say) = decide(
            &cfg(),
            &c,
            &one(acceptance(6, "failure", &["FAIL: b"])),
            1090,
        );
        let change = published(&say);
        assert_eq!(
            change.set["r"].text,
            "ACCEPTANCE RED [r] fedcba987: FAIL: b http://acc"
        );
    }

    #[test_id(t681y14)]
    #[test]
    fn a_later_green_run_clears_the_condition() {
        let (c, _) = decide(
            &cfg(),
            &Carry::default(),
            &one(acceptance(5, "failure", &["FAIL: a"])),
            1000,
        );
        let (c, say) = decide(&cfg(), &c, &one(acceptance(6, "success", &[])), 1090);
        assert_eq!(published(&say).clear, ["r"]);
        assert_eq!(c.repos["r"].acceptance_red, None);
    }

    #[test_id(tv1oc6z)]
    #[test]
    fn an_acceptance_run_with_no_annotation_or_unread_or_long_lines_says_which_and_keeps_the_url() {
        let said = |obs: RepoObs| {
            published(&decide(&cfg(), &Carry::default(), &one(obs), 1000).1).set["r"]
                .text
                .clone()
        };
        assert_eq!(
            said(acceptance(5, "failure", &[])),
            "ACCEPTANCE RED [r] fedcba987: no failure annotation on the run http://acc"
        );
        let mut unread = acceptance(5, "failure", &[]);
        if let Some(DeployRun::Completed(run)) = &mut unread.acceptance {
            run.unread = Some("status code 500".into());
        }
        assert_eq!(said(unread), "ACCEPTANCE RED [r] fedcba987: the run's failure lines could not be read: status code 500 http://acc");
        let long = "é\n".repeat(4000);
        let text = said(acceptance(5, "failure", &[&long, "second"]));
        assert!(
            text.len() <= crate::watch_topics::LINE_BYTES
                && text.ends_with("… http://acc")
                && !text.contains('\n'),
            "{text}"
        );
    }

    #[test_id(tml3pfc)]
    #[test]
    fn an_unanswered_forge_keeps_the_last_judgement() {
        let (c, _) = decide(
            &cfg(),
            &Carry::default(),
            &one(acceptance(5, "failure", &["FAIL: a"])),
            1000,
        );
        for obs in [
            RepoObs {
                home: true,
                acceptance: None,
                ..RepoObs::default()
            },
            RepoObs {
                home: true,
                acceptance: Some(DeployRun::NotYet),
                ..RepoObs::default()
            },
        ] {
            let (after, say) = decide(&cfg(), &c, &one(obs), 1090);
            assert_eq!(
                (say.watch, after.repos["r"].acceptance_red.is_some()),
                (None, true)
            );
        }
    }

    #[test_id(ta1tztv)]
    #[test]
    fn a_run_with_no_annotation_and_one_that_could_not_be_read_say_which() {
        let said = |run: DeployRun| {
            published(&decide(&cfg(), &merged_carry().0, &one(answered(SHA, run)), 1100).1).set["r"]
                .text
                .clone()
        };
        assert_eq!(
            said(completed("cancelled", 1)),
            "DEPLOY FAILED [r] 012345678: no failure annotation on the run http://u"
        );
        let unread = DeployRun::Completed(Run {
            conclusion: "failure".into(),
            url: "http://u".into(),
            unread: Some("status code 500".into()),
            ..Run::default()
        });
        assert_eq!(said(unread), "DEPLOY FAILED [r] 012345678: the run's failure lines could not be read: status code 500 http://u");
    }

    #[test_id(tzkdgpv)]
    #[test]
    fn long_failure_lines_are_cut_and_the_run_url_survives() {
        let long = "é\n".repeat(4000);
        let (_, say) = decide(
            &cfg(),
            &merged_carry().0,
            &one(answered(SHA, failed_run(&[&long, "second"]))),
            1100,
        );
        let text = published(&say).set["r"].text.clone();
        assert!(
            text.len() <= crate::watch_topics::LINE_BYTES
                && text.ends_with("… http://u")
                && !text.contains('\n'),
            "{text}"
        );
    }

    #[test_id(thfg543)]
    #[test]
    fn the_carry_of_a_repo_no_longer_observed_is_dropped() {
        let held = RepoCarry {
            tip: OLD.into(),
            ..RepoCarry::default()
        };
        let carry = Carry {
            repos: BTreeMap::from([("r".into(), held.clone()), ("gone".into(), held)]),
            ..Carry::default()
        };
        let (c, _) = decide(&cfg(), &carry, &one(RepoObs::default()), 1000);
        assert_eq!(c.repos.keys().collect::<Vec<_>>(), ["r"]);
    }

    #[test_id(ta2f7sa)]
    #[test]
    fn a_clear_lost_with_a_stopping_process_is_asked_for_again() {
        let world = std::sync::Arc::new(std::sync::Mutex::new(one(RepoObs::default())));
        let seen = world.clone();
        let mut rig = runtime::taskrig::TaskRig::new(1, cfg().registration())
            .unwrap()
            .double(OBSERVE, move |_| {
                Ok(serde_json::to_string(&*seen.lock().unwrap()).unwrap())
            })
            .double(OPERATOR_NOTE, |n| Ok(n.into()))
            .hanging(WATCH_PUBLISH);
        rig.tick(STREAM, EventKind::new(TICK, "")).unwrap();
        for next in [
            at_tip(OLD, RepoObs::default()),
            at_tip(SHA, RepoObs::default()),
            at_tip(SHA, answered(SHA, failed_run(&["boom"]))),
            at_tip(NEW, RepoObs::default()),
            at_tip(NEW, answered(NEW, completed("success", 1))),
        ] {
            *world.lock().unwrap() = next;
            rig.advance(90_000).unwrap();
            rig.deliver(STREAM, EventKind::new(TICK, "")).unwrap();
        }
        let clears = |rig: &runtime::taskrig::TaskRig| {
            rig.requested()
                .iter()
                .filter(|q| q.name == WATCH_PUBLISH && !crate::watch_topics::carries(&q.input))
                .filter(|q| {
                    !serde_json::from_str::<crate::watch_topics::Change>(&q.input)
                        .unwrap()
                        .clear
                        .is_empty()
                })
                .count()
        };
        assert_eq!(clears(&rig), 1);
        rig.reopen(cfg().registration()).unwrap();
        rig.run_until_idle().unwrap();
        assert_eq!(clears(&rig), 2);
    }

    #[test_id(t6nb382)]
    #[test]
    fn a_tick_says_the_held_condition_again_for_a_publisher_that_lost_it() {
        let world = std::sync::Arc::new(std::sync::Mutex::new(one(RepoObs::default())));
        let seen = world.clone();
        let mut rig = runtime::taskrig::TaskRig::new(1, cfg().registration())
            .unwrap()
            .double(OBSERVE, move |_| {
                Ok(serde_json::to_string(&*seen.lock().unwrap()).unwrap())
            })
            .double(OPERATOR_NOTE, |n| Ok(n.into()))
            .double(WATCH_PUBLISH, |_| Ok(String::new()));
        rig.tick(STREAM, EventKind::new(TICK, "")).unwrap();
        for next in [
            at_tip(OLD, RepoObs::default()),
            at_tip(SHA, RepoObs::default()),
            at_tip(SHA, answered(SHA, failed_run(&["boom"]))),
            one(RepoObs::default()),
            one(RepoObs::default()),
        ] {
            *world.lock().unwrap() = next;
            rig.advance(90_000).unwrap();
            rig.deliver(STREAM, EventKind::new(TICK, "")).unwrap();
        }
        let asked: Vec<_> = rig
            .requested()
            .iter()
            .filter(|q| q.name == WATCH_PUBLISH)
            .collect();
        let (again, changes): (Vec<_>, Vec<_>) = asked
            .iter()
            .partition(|q| crate::watch_topics::carries(&q.input));
        assert_eq!(changes.len(), 1, "{asked:?}");
        assert!(
            !again.is_empty()
                && again
                    .iter()
                    .all(|q: &&&runtime::taskrig::Requested| q.input.contains("boom")),
            "{asked:?}"
        );
    }

    #[test_id(tw1xz92)]
    #[test]
    fn a_deploy_with_no_completed_run_by_the_giveup_is_reported_not_live() {
        let (c, _) = merged_carry();
        let waiting = || one(answered(SHA, DeployRun::NotYet));
        let (c, say) = decide(&cfg(), &c, &waiting(), 1190);
        assert_eq!(
            (c.repos["r"].deploys.len(), say),
            (1, Said::default()),
            "waiting is not giving up"
        );
        let (c, say) = decide(&cfg(), &c, &waiting(), 1191);
        assert_eq!(say.notes.len(), 1);
        assert_eq!(say.notes[0].subject, "NOT LIVE [r] 012345678");
        assert_eq!(
            say.notes[0].body,
            "NOT LIVE [r] 012345678: no completed deploy.yml run for 012345678 after 101s\n"
        );
        assert_eq!(decide(&cfg(), &c, &waiting(), 1300).1, Said::default());
    }

    #[test_id(t3m7zja)]
    #[test]
    fn a_repo_without_deploy_yml_is_not_live_at_once() {
        let (c, _) = merged_carry();
        let (c, say) = decide(&cfg(), &c, &one(answered(SHA, DeployRun::NoWorkflow)), 1091);
        assert!(
            say.notes[0]
                .body
                .starts_with("NOT LIVE [r] 012345678: no deploy.yml on o/r\n"),
            "{:?}",
            say.notes
        );
        assert!(c.repos["r"].deploys.is_empty());
    }

    #[test_id(tpl3vzd)]
    #[test]
    fn a_forge_tip_moved_without_a_pr_queues_its_deploy() {
        let (c, say) = decide(
            &cfg(),
            &Carry::default(),
            &at_tip(OLD, RepoObs::default()),
            1000,
        );
        assert_eq!(
            (say, c.repos["r"].deploys.len()),
            (Said::default(), 0),
            "the first tip seen is no landing"
        );
        let (c, _) = decide(&cfg(), &c, &at_tip(NEW, RepoObs::default()), 1090);
        assert_eq!(
            c.repos["r"]
                .deploys
                .iter()
                .map(|d| d.sha.as_str())
                .collect::<Vec<_>>(),
            [NEW]
        );
        let (c, say) = decide(
            &cfg(),
            &c,
            &at_tip(NEW, answered(NEW, completed("success", 61))),
            1180,
        );
        assert!(
            say.notes.is_empty(),
            "a successful deploy mails nothing: {:?}",
            say.notes
        );
        let (c, say) = decide(&cfg(), &c, &at_tip(NEW, RepoObs::default()), 1270);
        assert_eq!((say, c.repos["r"].deploys.len()), (Said::default(), 0));
    }
}
