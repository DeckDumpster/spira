//! The attribution loop (batcher-cut DESIGN.md §4): stream the main run's results into the pure
//! `Attributor`, launch the reruns it hands out into spare slots, and — once every red is
//! settled — eject the owners, re-run only their suites on the survivors, and say whether
//! the round lands. Every effect goes through `RoundRunner` (suite runs) or `RoundOps`
//! (git, the bead store, incidents, TSD), so the whole loop runs against fakes in tests.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use crate::attrib::{Attributor, Budget, Decision, Job, JobResult, Outcome, Purpose, Shape};
use crate::buildattr::{self, Action, MemberDiff};
use crate::core::{Id, Member};
use crate::pathattr;
use crate::unitattr::{self, PackageGraph};

/// What one poll of the main run returned: results that became final since the last poll,
/// and whether it has ended.
#[derive(Debug, Default)]
pub struct MainPoll {
    pub results: Vec<(String, bool)>,
    pub done: Option<MainEnd>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MainEnd {
    /// The suites ran (green or red).
    Ran,
    /// The round was abandoned while it ran; no verdict is owed.
    Abandoned,
    /// A member known red left the round beside the pass: the pass was stopped, not judged.
    Ejected(Vec<String>),
    /// The tree did not build (testenv rc 4): nothing to attribute suite by suite.
    WorkspaceBuild,
    /// The merged tree's own config delta does not parse or apply (the check `config-delta`):
    /// no suite ran, and the member whose merge breaks it is found without one.
    ConfigDelta,
    /// No result, job result or runner progress for the stall bound; the main run was stopped.
    Stalled {
        waiting: Vec<String>,
        idle_secs: u64,
    },
}

/// Which main run to start: the round's full corpus, or the survivors' verification of the
/// owners' suites (whose release build is the one that lands).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MainKind {
    Corpus,
    Verify,
    /// Attribution seeded from the certify pass's reds: jobs only, no main run.
    Seeded,
}

pub trait RoundRunner {
    /// The members whose merges make up the round tree from here on (round order).
    fn set_members(&mut self, members: &[Member]);
    /// The base the round tree (and every job tree) is built on, after the base moved.
    fn set_base(&mut self, sha: &str);
    fn start_main(&mut self, kind: MainKind, suites: &[String]) -> Result<(), String>;
    /// A harness fault of the main run is an error: the round is not judged.
    fn poll_main(&mut self) -> Result<MainPoll, String>;
    /// Abandon the main run that is still going and release what it holds, so `start_main` can
    /// run again.
    fn stop_main(&mut self) -> Result<(), String>;
    /// Build the job's tree (round tree minus `job.removal`) and submit suite `job.suite` on it.
    fn launch(&mut self, job: &Job) -> Result<(), String>;
    fn poll_jobs(&mut self) -> Vec<(u64, JobResult)>;
    /// The steps of `job.suite` (a comma-separated list) that job `id` found red, once
    /// `poll_jobs` answered it red; empty when the runner cannot say which.
    fn red_steps(&mut self, _id: u64) -> Vec<String> {
        vec![]
    }
    /// Seconds.
    fn now(&self) -> u64;
    fn wait(&mut self);
    /// Seconds without progress after which a polling wait gives up; `None` waits for ever.
    fn stall_secs(&self) -> Option<u64> {
        None
    }
    /// A mark that changes whenever the runner sees progress beyond the results it answers.
    fn progress(&mut self) -> u64 {
        0
    }
    /// The round was abandoned: nothing drives it any more, and nothing more may be launched.
    fn abandoned(&mut self) -> bool {
        false
    }
    /// The members that left the round beside this pass since the last call: each is named once.
    fn pass_ejected(&mut self) -> Vec<String> {
        vec![]
    }
    /// The low-pass filter (lint, a fence) that ended the corpus pass before any suite ran, if one did.
    fn filter_red(&mut self) -> Option<FilterRed> {
        None
    }
    /// The low-pass filter red of the corpus pass this attribution follows, when its results are
    /// at hand: the red is attributed from it without running the corpus again.
    fn prior_red(&mut self) -> Option<FilterRed> {
        None
    }
    /// The suites the pass this attribution follows ran red, when its results are at hand.
    fn prior_red_suites(&mut self) -> Vec<String> {
        vec![]
    }
    /// The case-deadline red of `suite`'s latest run: `None` when its first failing case was
    /// not a deadline red, or the runner cannot say.
    fn deadline_red(&mut self, _suite: &str) -> Option<DeadlineRed> {
        None
    }
    /// The red this attribution follows survived one attribution already: the members are named
    /// as suspects by what the red suites cover, not mended.
    fn confirmed(&self) -> bool {
        false
    }
    /// The compiler's output of the pass this attribution follows, when that pass was red in
    /// workspace-build and kept it.
    fn prior_build_output(&mut self) -> Option<String> {
        None
    }
    /// The compiler's output of the main run that ended `WorkspaceBuild`.
    fn build_output(&mut self) -> String {
        String::new()
    }
    /// Whether the workspace builds with exactly `members` merged onto the base; `None` when the
    /// runner cannot build a subset or the build faulted.
    fn builds(&mut self, _members: &[Member]) -> Option<bool> {
        None
    }
    /// Whether the config delta of the base plus exactly `members` parses; `None` when it cannot
    /// be told.
    fn config_applies(&mut self, _members: &[Member]) -> Option<bool> {
        None
    }
    /// Whether filter `name` is green with exactly `members` merged onto the base; `None` when the
    /// runner cannot run that filter on a subset or the run faulted.
    fn filter_green(&mut self, _name: &str, _members: &[Member]) -> Option<bool> {
        None
    }
    /// Where the pass this attribution follows ran (`host`, `ec2`, …); `None` when unrecorded.
    fn prior_runner(&mut self) -> Option<String> {
        None
    }
    /// Where `tier` last ran not-red: this round's newest such pass, else the repo's newest green
    /// pass; `None` when no pass recorded it.
    fn green_runner(&mut self, _tier: &str) -> Option<String> {
        None
    }
    /// [`RoundRunner::filter_green_in`] on a serving VM pinned to the host runner, which replaces
    /// the current one: every probe after it runs there. `None` when the host gave no verdict.
    fn filter_green_on_host(
        &mut self,
        _name: &str,
        _scope: &[String],
        _members: &[Member],
    ) -> Option<bool> {
        None
    }
    /// Whether testenv suite `suite` is green with exactly `members` merged onto the base; `None`
    /// when the runner cannot run a suite on a subset or the run faulted.
    fn suite_green(&mut self, _suite: &str, _members: &[Member]) -> Option<bool> {
        None
    }
    /// Whether testenv runs to a verdict, rather than dying on a signal, with exactly `members`
    /// merged onto the base; `None` when the runner cannot probe a subset or the probe faulted.
    fn runner_survives(&mut self, _members: &[Member]) -> Option<bool> {
        None
    }
    /// What the filter probe that last answered red printed; empty when it printed nothing or the
    /// runner keeps no output.
    fn probe_output(&mut self) -> String {
        String::new()
    }
    /// Where the last probe's full output was kept, or empty when the runner keeps none.
    fn probe_kept(&self) -> String {
        String::new()
    }
    /// The name the last subset probe ran under, for evidence that cites it.
    fn probe_label(&self) -> String {
        String::new()
    }
    /// Each probe that had no verdict since the last call, as `job build members: why`.
    fn probe_faults(&mut self) -> Vec<String> {
        Vec::new()
    }
    /// The tests the last probe failed; empty when the runner cannot say.
    fn probe_failed(&mut self) -> Vec<String> {
        Vec::new()
    }
    /// The last probe failed none of the tests the round failed, so it said nothing: the runner
    /// records `why` as its fault and stops counting the probe as red.
    fn probe_untold(&mut self, _why: &str) {}
    /// Like `filter_green`, judging only `scope` (`unitattr::rerun_scope`): the tests that failed.
    fn filter_green_in(
        &mut self,
        name: &str,
        _scope: &[String],
        members: &[Member],
    ) -> Option<bool> {
        self.filter_green(name, members)
    }
}

/// A filter's red. `named` is each member the filter's own output blames, with the line that does;
/// empty when the red names no member of this round.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FilterRed {
    pub name: String,
    pub named: Vec<(Id, String)>,
    /// The failing tests the filter's output lists, as `<STATUS> <binary> <test>` lines.
    pub failed: Vec<String>,
    /// The filter's output lines whose culprit is a commit the round made itself.
    pub harness: Vec<String>,
    /// The lines one side of a failed `left == right` assertion holds and the other lacks.
    pub assertion_lines: Vec<String>,
    /// The `spira-lint` `member=` lines that name no member of the round.
    pub unnamed: Vec<String>,
}

/// A filter red that named no member, kept so the next round can tell it recurs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnnamedRed {
    pub filter: String,
    /// The failing test lines, sorted.
    pub failed: Vec<String>,
    pub batch: String,
    /// Each member of that round with its tip.
    pub members: Vec<(Id, String)>,
}

/// Everything the round does besides running suites.
pub trait RoundOps {
    /// S's suspect order among `members` (covers-touching first).
    fn suspects(&self, suite: &str, members: &[Id]) -> Vec<Id>;
    /// `owner`: the member's own tip owns the red; a stacked dependent leaves as collateral.
    /// `Err` is the refusal, whole: the round ends on it rather than report the member gone.
    fn eject(&mut self, member: &Member, suites: &[String], owner: bool) -> Result<(), String>;
    /// The conflict resolution `member` entered the round at, with the paths it wrote itself.
    fn resolution_of(&self, _member: &Id) -> Option<pathattr::ResolutionPaths> {
        None
    }
    /// The paths the member's own commits changed, resolution aside.
    fn member_paths(&self, _member: &Id) -> Vec<String> {
        vec![]
    }
    /// What the red `suites` printed, for naming the paths it implicates.
    fn red_evidence(&self, _suites: &[String]) -> String {
        String::new()
    }
    /// Ejects an owner that entered the round at `resolution`, saying whose lines the red is in.
    /// A red in the resolution's own lines is `Fault::Resolution`: the member is sent back as an
    /// unresolved conflict, uncharged. `failed` is what a filter's red named failing.
    fn eject_resolved(
        &mut self,
        member: &Member,
        suites: &[String],
        _failed: &[String],
        _evidence: &str,
        _resolution: (&pathattr::ResolutionPaths, pathattr::Fault),
        owner: bool,
    ) -> Result<(), String> {
        self.eject(member, suites, owner)
    }
    /// Ejects a member a mender's return named, carrying the mender's diagnosis as the reason.
    fn eject_returned(
        &mut self,
        member: &Member,
        suites: &[String],
        _why: &str,
    ) -> Result<(), String> {
        self.eject(member, suites, true)
    }
    /// Sends back a member whose merge conflict no mender resolved: it leaves before any pass,
    /// uncharged, carrying the hunks and the diagnosis as the reason.
    fn eject_unmerged(&mut self, member: &Member, why: &str) -> Result<(), String> {
        self.eject_returned(member, &[], why)
    }
    /// Ejects `member` on a filter's red, carrying the line that names it as the evidence.
    fn eject_on(
        &mut self,
        member: &Member,
        filter: &str,
        _line: &str,
        _failed: &[String],
        owner: bool,
    ) -> Result<(), String> {
        self.eject(member, &[filter.to_string()], owner)
    }
    /// Reset the round tree to the base and merge `survivors`; the members that actually
    /// merged (a fresh conflict drops one).
    fn rebuild(&mut self, survivors: &[Member]) -> Result<Vec<Member>, String>;
    /// Mechanically repair what the merged tree alone broke (a commit on the round tree naming
    /// every member); false when there was nothing to repair.
    fn fix_integration(&mut self, members: &[Member], suites: &[String]) -> bool;
    /// If the base moved since the round was cut: rebuild the round on the new base with
    /// `members` and return that base and the members that merged. `None` when it did not
    /// move — a retry would change no input.
    fn base_moved(&mut self, members: &[Member]) -> Result<Option<(String, Vec<Member>)>, String>;
    /// A red no single member reproduces, still red on a changed input: call the Judge.
    fn judge(&mut self, suites: &[String], members: &[Id]);
    /// The workspace's packages and their dependencies on the merged tree; `None` when it cannot be read.
    fn package_graph(&self) -> Option<PackageGraph> {
        None
    }
    /// Each member's changed paths and added lines, for attributing a workspace-build red.
    fn diffs(&self, _members: &[Id]) -> Vec<MemberDiff> {
        vec![]
    }
    /// Per member whose diff against the round base adds or retires a config key, what it
    /// changes (`adds a, b; retires c`).
    fn config_key_changes(&self, _members: &[Id]) -> Vec<(Id, String)> {
        vec![]
    }
    /// Holds `member` behind `behind` — it leaves this round and is admitted again only once
    /// they have landed — carrying the compiler error as the reason.
    fn sequence(&mut self, member: &Member, behind: &[Id], line: &str) -> Result<(), String> {
        self.eject_on(
            member,
            WORKSPACE_BUILD,
            &format!("held behind {}: {line}", behind.join(",")),
            &[],
            false,
        )
    }
    /// The base commit the round was cut on.
    fn base_sha(&self) -> String {
        String::new()
    }
    /// This round's name, as a later round's evidence cites it.
    fn round_name(&self) -> String {
        String::new()
    }
    /// The repo this round lands in, as `queue round eject` takes it.
    fn repo_name(&self) -> String {
        String::new()
    }
    /// Keeps this repo's latest red that named no member, in place of any earlier one.
    fn record_unnamed_red(&mut self, _name: &str, _failed: &[String], _members: &[Member]) {}
    /// The repo's latest red that named no member, when one is kept.
    fn prior_unnamed_red(&self) -> Option<UnnamedRed> {
        None
    }
    /// Drops the kept red that named no member.
    fn clear_unnamed_red(&mut self) {}
    /// The last commit on the base (`<sha> <subject>`) that touched any of `paths`.
    fn last_touching(&self, _paths: &[String]) -> Option<String> {
        None
    }
    /// `kind`: `base`, `unattributed`, `integration` or `workspace-build`.
    fn incident(&mut self, kind: &str, suites: &[String]);
    /// The members whose diff adds the file `suite`, which the base lacks.
    fn adding(&self, _suite: &str, _members: &[Id]) -> Vec<Id> {
        vec![]
    }
    /// The members whose diff touches `suite`.
    fn touching(&self, suite: &str, members: &[Id]) -> Vec<Id>;
    /// Disables each flip a mender answered `flaky` (registry id, the mender's diagnosis as the
    /// row's reason) for the registry's hold, naming a follow-on bead for each, and puts the rows
    /// on the round's deny list; an error blocks the round.
    fn disable_flips(&mut self, flips: &[(String, String)]) -> Result<(), String>;
    /// The registry ids each flip judgement of this round disabled, one entry per judgement, across its passes.
    fn flip_judgements(&self) -> Vec<Vec<String>>;
    /// Leaves the flip proof's runs on the failure of `suite`, where its mender reads them.
    fn record_flip_proof(&mut self, _suite: &str, _runs: &[ProofRun]) {}
    /// The registry rows this round lifted, each as (registry test id, owner member).
    fn lifted(&self) -> Vec<(String, Id)> {
        vec![]
    }
    /// A lifted row's test is red on the merged tree and on the base: file one fix bead, re-point
    /// the row at it and keep it out of the round's later passes. Returns the new bead.
    fn keep_lifted(
        &mut self,
        _test: &str,
        _owner: &Id,
        _merged_lines: &[String],
        _base_lines: &[String],
    ) -> Result<String, String> {
        Err("this round cannot keep a lifted row".into())
    }
    fn record(&mut self, iteration: u32, decision: &Decision);
    /// Waits for every mender of this red pass and decides the next pass once. `None` when no
    /// mender owns the pass, which leaves the owners to be ejected as before.
    /// `serve` is called while the wait goes on, so the round's runner can answer the reruns the menders ask for.
    fn settle_mending(&mut self, _: &Decision, _: &[Member], _serve: &mut dyn FnMut()) -> Option<Result<Mended, String>> {
        None
    }
    /// Where menders leave the reruns they ask of this round; `None` when the round takes none.
    fn probe_dir(&self) -> Option<std::path::PathBuf> {
        None
    }
    /// Holds the round's first pass on its members' merge conflicts the mending rows own, and
    /// decides who runs from how they settled. `None` when the cut left none to a mender.
    fn settle_merges(&mut self, _: &[Member]) -> Option<Result<Mended, String>> {
        None
    }
    /// The settled RETURNED failures of the pass whose red is being attributed, which is not
    /// the batch's current pass once the attribution has opened its own.
    fn returned_for_attribution(&self) -> Vec<crate::mender::Failure> {
        vec![]
    }
    /// The current pass's settled RETURNED failures that name a member, read while the pass
    /// still runs.
    fn mender_returns(&self) -> Vec<crate::mender::Failure> {
        vec![]
    }
    /// Waits for the mender of `red` and says what it returned; `serve` answers the reruns it
    /// asks for while the wait goes on.
    fn await_red_mender(&mut self, _red: &str, _members: &[Member], _serve: &mut dyn FnMut()) -> MenderSays {
        MenderSays::Silent { why: "no mender was asked".into() }
    }
    /// Waits for the outcome of the mender of the failing test phase `suite`, calling `serve`
    /// between polls so its reruns are answered. `None` when no mender took the failure; an
    /// outcome the mender never gave by its deadline comes back as `Unsure`.
    fn await_mender(&mut self, _suite: &str, _serve: &mut dyn FnMut()) -> Option<crate::mender::Failure> {
        None
    }
    /// The pass the mender last awaited works in.
    fn mender_pass(&self) -> Option<u32> {
        None
    }
    /// The probes recorded on this pass's failure of `suite`, the mender's and the batcher's.
    fn pass_probes(&self, _suite: &str) -> Vec<lifecycle::mending::ProbeRecord> {
        vec![]
    }
    /// Records a probe the search ran on this pass's failure of `suite`, when the pass has one.
    fn record_probe(&mut self, _suite: &str, _record: lifecycle::mending::ProbeRecord) {}
}

/// What the mender of a red said. Anything but a return naming a member of the round is silence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MenderSays {
    Returned { members: Vec<Id>, diagnosis: String },
    Silent { why: String },
}

/// The round-level pseudo-suite name a workspace build failure (exit 4) reports under —
/// never a real `test-*.sh` file, so it can't collide with one a suite selection would pick.
pub const WORKSPACE_BUILD: &str = "workspace-build";

/// The check a merged tree's unappliable config delta is red under.
pub const CONFIG_DELTA: &str = "config-delta";

/// The incident kind of an attribution leg that made no progress for its stall bound.
pub const ATTRIBUTION_STALLED: &str = "attribution-stalled";

/// What a main run's error starts with when the pass built a tree the round was not cut for
/// because the base moved under it: the round is rebuilt once on the new base, never sent to
/// attribution as a harness fault.
pub const BASE_MOVED: &str = "round-vm: base moved from ";
pub const RUNNER_ABORT: &str = "runner-abort";
pub const CONFIG_FAULT: &str = "config-fault";

/// The time of the last progress of one polling wait, against the runner's stall bound.
struct Idle {
    limit: Option<u64>,
    last: u64,
    mark: u64,
}

impl Idle {
    fn new<R: RoundRunner>(runner: &mut R) -> Idle {
        Idle {
            limit: runner.stall_secs(),
            last: runner.now(),
            mark: runner.progress(),
        }
    }

    fn advanced<R: RoundRunner>(&mut self, runner: &R) {
        self.last = runner.now();
    }

    /// The seconds idle once they reach the bound.
    fn stalled<R: RoundRunner>(&mut self, runner: &mut R) -> Option<u64> {
        let mark = runner.progress();
        if mark != self.mark {
            self.mark = mark;
            self.last = runner.now();
        }
        let idle = runner.now().saturating_sub(self.last);
        self.limit.filter(|l| idle >= *l).map(|_| idle)
    }
}

pub struct Settled {
    pub decision: Decision,
    pub end: MainEnd,
    /// When the main run ended and when the last red settled (runner clock).
    pub main_end_at: u64,
    pub settled_at: u64,
    pub filter: Option<FilterRed>,
    /// Returns that named a round member and stopped the pass before it settled.
    pub returned: Vec<crate::mender::Failure>,
    /// Lifted suites that ran red: judged on the base before any member is named for them.
    pub lifted_reds: Vec<String>,
}

/// One main run with concurrent attribution, to the point where every red is settled.
pub fn drive<R: RoundRunner, O: RoundOps + ?Sized>(
    runner: &mut R,
    ops: &O,
    kind: MainKind,
    suites: &[String],
    members: &[Member],
    budget: Budget,
) -> Result<Settled, String> {
    let ids: Vec<Id> = members.iter().map(|m| m.id.clone()).collect();
    let prereqs: BTreeMap<Id, Vec<Id>> = members
        .iter()
        .map(|m| {
            (
                m.id.clone(),
                m.stack
                    .keys()
                    .filter(|p| ids.contains(p))
                    .cloned()
                    .collect(),
            )
        })
        .collect();
    let mut a = Attributor::new(budget, Shape::new(&ids, &prereqs), suites.len());
    let lifted_suites: BTreeSet<String> = lifted_in(ops, members)
        .into_iter()
        .filter_map(|(t, _)| t.strip_prefix("suite:").map(str::to_string))
        .collect();
    let mut lifted_reds: Vec<String> = vec![];
    runner.set_members(members);
    let mut seen = std::collections::BTreeSet::new();
    let mut main_end_at = None;
    if kind == MainKind::Seeded {
        let now = runner.now();
        for s in suites {
            seen.insert(s.clone());
            red_main(&mut a, ops, s, &ids, now);
        }
        a.on_main_done(now);
        main_end_at = Some(now);
    } else {
        runner.start_main(kind, suites)?;
    }
    let mut idle = Idle::new(runner);
    let mut flying: BTreeMap<u64, String> = BTreeMap::new();
    loop {
        if runner.abandoned() {
            runner.stop_main()?;
            let now = runner.now();
            return Ok(Settled {
                decision: Decision::default(),
                end: MainEnd::Abandoned,
                main_end_at: now,
                settled_at: now,
                filter: None,
                returned: vec![],
                lifted_reds: vec![],
            });
        }
        let gone = runner.pass_ejected();
        if !gone.is_empty() {
            return Ok(ejected_stop(runner, gone));
        }
        let returned: Vec<_> = ops
            .mender_returns()
            .into_iter()
            .filter(|f| f.members.iter().any(|m| ids.contains(m)))
            .collect();
        if !returned.is_empty() {
            runner.stop_main()?;
            let now = runner.now();
            return Ok(Settled {
                decision: a.decision(),
                end: MainEnd::Ran,
                main_end_at: now,
                settled_at: now,
                filter: None,
                returned,
                lifted_reds: vec![],
            });
        }
        let poll = if kind == MainKind::Seeded {
            MainPoll::default()
        } else {
            let polled = runner.poll_main();
            let gone = runner.pass_ejected();
            if !gone.is_empty() {
                return Ok(ejected_stop(runner, gone));
            }
            polled?
        };
        let now = runner.now();
        for (suite, green) in poll.results {
            if seen.insert(suite.clone()) {
                idle.advanced(runner);
                if !green && lifted_suites.contains(&suite) {
                    lifted_reds.push(suite.clone());
                    a.on_main_result(&suite, true, &[], now);
                } else if !green {
                    red_main(&mut a, ops, &suite, &ids, now);
                } else {
                    a.on_main_result(&suite, green, &[], now);
                }
            }
        }
        if let Some(end) = poll.done {
            if main_end_at.is_none() {
                idle.advanced(runner);
            }
            if matches!(end, MainEnd::WorkspaceBuild | MainEnd::ConfigDelta) {
                return Ok(Settled {
                    decision: Decision::default(),
                    end,
                    main_end_at: now,
                    settled_at: now,
                    filter: None,
                    returned: vec![],
                    lifted_reds: vec![],
                });
            }
            if kind == MainKind::Corpus && main_end_at.is_none() {
                if let Some(filter) = runner.filter_red() {
                    return Ok(Settled {
                        decision: Decision::default(),
                        end,
                        main_end_at: now,
                        settled_at: now,
                        filter: Some(filter),
                        returned: vec![],
                        lifted_reds: vec![],
                    });
                }
            }
            if main_end_at.is_none() {
                // Absence is never green: a selected suite with no result is red.
                for s in suites {
                    if seen.insert(s.clone()) {
                        if lifted_suites.contains(s) {
                            lifted_reds.push(s.clone());
                            a.on_main_result(s, true, &[], now);
                        } else {
                            red_main(&mut a, ops, s, &ids, now);
                        }
                    }
                }
                a.on_main_done(now);
                main_end_at = Some(now);
            }
        }
        for (id, r) in runner.poll_jobs() {
            idle.advanced(runner);
            flying.remove(&id);
            a.on_job_result(id, r, now);
        }
        for job in a.next_jobs() {
            if runner.abandoned() {
                break;
            }
            if let Err(e) = runner.launch(&job) {
                eprintln!(
                    "batcher: attribution job {} ({} without {:?}) not launched: {e}",
                    job.id, job.suite, job.removal
                );
                a.on_job_result(job.id, JobResult::Fault, now);
            } else {
                flying.insert(
                    job.id,
                    format!("{} without {}", job.suite, job.removal.join(",")),
                );
            }
        }
        if a.settled() {
            return Ok(Settled {
                decision: a.decision(),
                end: MainEnd::Ran,
                main_end_at: main_end_at.unwrap_or(now),
                settled_at: now,
                filter: None,
                returned: vec![],
                lifted_reds,
            });
        }
        if let Some(idle_secs) = idle.stalled(runner) {
            runner.stop_main()?;
            let mut waiting: Vec<String> = suites
                .iter()
                .filter(|s| !seen.contains(*s))
                .cloned()
                .collect();
            waiting.extend(flying.into_values());
            return Ok(Settled {
                decision: a.decision(),
                end: MainEnd::Stalled { waiting, idle_secs },
                main_end_at: main_end_at.unwrap_or(now),
                settled_at: now,
                filter: None,
                returned: vec![],
                lifted_reds: vec![],
            });
        }
        runner.wait();
    }
}

fn ejected_stop<R: RoundRunner>(runner: &mut R, gone: Vec<String>) -> Settled {
    if let Err(e) = runner.stop_main() {
        eprintln!("batcher: stopping the pass after an eject beside it: {e}");
    }
    let now = runner.now();
    Settled {
        decision: Decision::default(),
        end: MainEnd::Ejected(gone),
        main_end_at: now,
        settled_at: now,
        filter: None,
        returned: vec![],
        lifted_reds: vec![],
    }
}

fn red_main<O: RoundOps + ?Sized>(a: &mut Attributor, ops: &O, suite: &str, ids: &[Id], now: u64) {
    match ops.adding(suite, ids) {
        adders if !adders.is_empty() => a.on_main_added(suite, &adders, now),
        _ => a.on_main_result(suite, false, &ops.suspects(suite, ids), now),
    }
}

/// Drops the suites that exist only through a member that has left the tree.
fn present_on<O: RoundOps>(
    ops: &O,
    suites: Vec<String>,
    start: &[Id],
    now: &[Member],
) -> Vec<String> {
    let now: Vec<Id> = now.iter().map(|m| m.id.clone()).collect();
    suites
        .into_iter()
        .filter(|s| ops.adding(s, start).is_empty() || !ops.adding(s, &now).is_empty())
        .collect()
}

const FLIP_JOB_BASE: u64 = 1 << 40;

/// A red naming more tests than this is not a flip: a flip is one or two flaky tests, not a broken package.
const MAX_FLIP_TESTS: usize = 5;

/// One proof run: the members it left out and how it ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProofRun {
    pub removal: Vec<Id>,
    pub result: String,
}

impl ProofRun {
    pub fn label(&self) -> String {
        format!("without [{}]: {}", self.removal.join(","), self.result)
    }
}

fn result_word(r: JobResult) -> &'static str {
    match r {
        JobResult::Green => "green",
        JobResult::Red => "red",
        JobResult::Fault => "fault",
    }
}

/// The deterministic detector of a flip, and the evidence a mender judges it by: each flaky
/// suite runs alone twice on the round tree, alone on the base, and alone on every member that
/// touches it. It disables nothing; `Ok` says every run was green (a plain run that is red
/// while its twin is green is the suite flipping again), `Err` that one was not.
fn remove_flips<R: RoundRunner, O: RoundOps>(
    runner: &mut R,
    ops: &mut O,
    flaky: &[String],
    members: &[Member],
    budget: Budget,
) -> Result<Proven, NotAFlip> {
    let ids: Vec<Id> = members.iter().map(|m| m.id.clone()).collect();
    let mut queue: VecDeque<Job> = VecDeque::new();
    let mut next = FLIP_JOB_BASE;
    let mut push = |suite: &str, removal: Vec<Id>, purpose: Purpose| {
        queue.push_back(Job {
            id: next,
            suite: suite.to_string(),
            removal,
            purpose,
        });
        next += 1;
    };
    for suite in flaky {
        push(suite, vec![], Purpose::Plain);
        push(suite, vec![], Purpose::Plain);
        push(suite, ids.clone(), Purpose::Base);
        for x in ops.touching(suite, &ids) {
            let mut keep = vec![x.clone()];
            while let Some(p) = members
                .iter()
                .filter(|m| keep.contains(&m.id))
                .flat_map(|m| m.stack.keys())
                .find(|p| ids.contains(*p) && !keep.contains(*p))
            {
                keep.push(p.clone());
            }
            push(
                suite,
                ids.iter().filter(|i| !keep.contains(i)).cloned().collect(),
                Purpose::Without(x),
            );
        }
    }
    let suite_of: BTreeMap<u64, String> = queue.iter().map(|j| (j.id, j.suite.clone())).collect();
    let removal_of: BTreeMap<u64, Vec<Id>> = queue.iter().map(|j| (j.id, j.removal.clone())).collect();
    let mut runs: BTreeMap<String, Vec<ProofRun>> = BTreeMap::new();
    let base_jobs: BTreeSet<u64> = queue
        .iter()
        .filter(|j| j.purpose == Purpose::Base)
        .map(|j| j.id)
        .collect();
    let plain_jobs: BTreeSet<u64> = queue
        .iter()
        .filter(|j| j.purpose == Purpose::Plain)
        .map(|j| j.id)
        .collect();
    let mut plain_green: BTreeSet<String> = BTreeSet::new();
    let mut plain_red: BTreeSet<String> = BTreeSet::new();
    let lone = members.len() == 1;
    let mut base_green = false;
    let mut faulted = false;
    let mut running = 0usize;
    let mut unproven: BTreeSet<String> = BTreeSet::new();
    let mut idle = Idle::new(runner);
    let mut flying: BTreeMap<u64, String> = BTreeMap::new();
    while !queue.is_empty() || running > 0 {
        while running < budget.slots as usize {
            let Some(job) = queue.pop_front() else { break };
            if unproven.contains(&job.suite) && !(lone && base_jobs.contains(&job.id)) {
                continue;
            }
            match runner.launch(&job) {
                Ok(()) => {
                    running += 1;
                    flying.insert(job.id, job.suite.clone());
                }
                Err(e) => {
                    eprintln!(
                        "batcher: flip proof job {} ({}) not launched: {e}",
                        job.id, job.suite
                    );
                    faulted = true;
                    unproven.insert(job.suite);
                }
            }
        }
        for (id, r) in runner.poll_jobs() {
            idle.advanced(runner);
            flying.remove(&id);
            if let Some(suite) = suite_of.get(&id) {
                running = running.saturating_sub(1);
                runs.entry(suite.clone()).or_default().push(ProofRun {
                    removal: removal_of.get(&id).cloned().unwrap_or_default(),
                    result: result_word(r).into(),
                });
                let plain = plain_jobs.contains(&id);
                match r {
                    JobResult::Green => {
                        base_green |= base_jobs.contains(&id);
                        if plain {
                            plain_green.insert(suite.clone());
                        }
                    }
                    JobResult::Red if plain => {
                        plain_red.insert(suite.clone());
                    }
                    _ => {
                        unproven.insert(suite.clone());
                        faulted |= r == JobResult::Fault;
                    }
                }
            }
        }
        if running > 0 {
            if idle.stalled(runner).is_some() {
                unproven.extend(flying.into_values());
                unproven.extend(queue.drain(..).map(|j| j.suite));
                faulted = true;
                break;
            }
            runner.wait();
        }
    }
    unproven.extend(plain_red.into_iter().filter(|s| !plain_green.contains(s)));
    let member_owns = base_green && !faulted;
    if !unproven.is_empty() {
        return Err(NotAFlip {
            reds: unproven.into_iter().collect(),
            member_owns,
            runs,
        });
    }
    Ok(Proven { member_owns, runs })
}

/// Every flaky suite ran green on every proof run.
struct Proven {
    member_owns: bool,
    runs: BTreeMap<String, Vec<ProofRun>>,
}

/// A flaky suite that did not prove green. `member_owns`: the base ran green and no job faulted,
/// so with one member the red can belong to no one else.
struct NotAFlip {
    reds: Vec<String>,
    member_owns: bool,
    runs: BTreeMap<String, Vec<ProofRun>>,
}

impl NotAFlip {
    fn fault(why: String) -> Self {
        NotAFlip {
            reds: vec![why],
            member_owns: false,
            runs: BTreeMap::new(),
        }
    }

    fn reason(&self) -> String {
        format!("red that is not a flip: {}", self.reds.join(","))
    }
}

/// What the menders of this pass answered, once every one has or the last deadline has passed;
/// none when no mending batch holds the round.
fn settled_failures<R: RoundRunner, O: RoundOps>(
    runner: &mut R,
    ops: &mut O,
    d: &Decision,
    members: &[Member],
) -> Result<Vec<crate::mender::Failure>, String> {
    let (probe_dir, graph) = (ops.probe_dir(), ops.package_graph());
    let mut serve = || {
        if let Some(dir) = &probe_dir {
            serve_probe_requests(runner, dir, members, graph.as_ref());
        }
    };
    Ok(match ops.settle_mending(d, members, &mut serve) {
        Some(m) => m?.failures,
        None => vec![],
    })
}

/// A red the detectors call a flip is disabled only on its mender's `flaky`, with the mender's
/// diagnosis as the row's reason. A mender's return ejects the members it names; any other
/// answer, or none, is the red of a suite that did not flip. `None`: every flaky suite was
/// disabled and the round lands as it is.
fn settle_flips<R: RoundRunner, O: RoundOps>(
    runner: &mut R,
    ops: &mut O,
    d: &Decision,
    members: &[Member],
    budget: Budget,
) -> Result<Option<RoundEnd>, String> {
    use crate::mender::Outcome as Said;
    let (proven, runs, owns) = match remove_flips(runner, ops, &d.flaky, members, budget) {
        Ok(p) => (d.flaky.clone(), p.runs, p.member_owns),
        Err(n) => {
            let proven = d.flaky.iter().filter(|s| !n.reds.contains(s)).cloned().collect();
            (proven, n.runs, n.member_owns)
        }
    };
    for (suite, runs) in &runs {
        ops.record_flip_proof(suite, runs);
    }
    let settled = settled_failures(runner, ops, d, members)?;
    let said = |suite: &String| settled.iter().find(|f| &f.suite == suite);
    let flips: Vec<(String, String)> = proven
        .iter()
        .filter_map(|s| said(s).filter(|f| f.outcome == Said::Flaky).map(|f| (format!("suite:{s}"), f.diagnosis.clone())))
        .collect();
    if !flips.is_empty() {
        println!(
            "batcher: flip, answered flaky by its mender, disabling for the round: {}",
            flips.iter().map(|(t, _)| t.as_str()).collect::<Vec<_>>().join(",")
        );
        if let Err(e) = ops.disable_flips(&flips) {
            ops.incident("unattributed", std::slice::from_ref(&e));
            return Ok(Some(RoundEnd::Blocked(NotAFlip::fault(e).reason())));
        }
    }
    let disabled = |s: &String| flips.iter().any(|(t, _)| t == &format!("suite:{s}"));
    let open: Vec<String> = d.flaky.iter().filter(|s| !disabled(s)).cloned().collect();
    if open.is_empty() {
        return Ok(None);
    }
    let returned: Vec<crate::mender::Failure> = settled.iter().filter(|f| open.contains(&f.suite)).cloned().collect();
    let unowned: Vec<String> = open
        .iter()
        .filter(|s| !returned.iter().any(|f| &f.suite == *s && f.outcome == Said::Returned && !f.members.is_empty() && f.members.iter().all(|id| members.iter().any(|m| &m.id == id))))
        .cloned()
        .collect();
    if unowned.is_empty() {
        if let Some(end) = eject_returns(ops, members, &open, None, &returned)? {
            return Ok(Some(end));
        }
    }
    let red = NotAFlip { reds: open, member_owns: owns, runs: BTreeMap::new() };
    if let ([only], true) = (members, red.member_owns) {
        eject_owner(ops, only, &red.reds, &[], None, true).map_err(refused)?;
        return Ok(Some(RoundEnd::Emptied("round emptied by ejection".into())));
    }
    ops.incident("unattributed", &red.reds);
    Ok(Some(RoundEnd::Blocked(red.reason())))
}

pub struct Mended {
    pub next: crate::mender::Next,
    /// Every failure the pass's menders settled, as they answered.
    pub failures: Vec<crate::mender::Failure>,
    pub unattributed: Vec<String>,
    /// Every suite the pass's menders handled: what the next pass must prove green.
    pub suites: Vec<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum RoundEnd {
    /// Land these members; `attribution_secs` is the longest per-red attribution wall.
    Land {
        members: Vec<Member>,
        attribution_secs: Option<u64>,
    },
    /// Nothing lands; the reason was already reported.
    Blocked(String),
    /// The attribution itself failed to run: nothing is judged, no member is charged, and the
    /// round stays open.
    Faulted(String),
    /// The attribution made no progress for the stall bound: stopped, the round stays open.
    Stalled(String),
    /// Nothing lands, but every culprit was ejected: the pool holds only survivors to cut again.
    Emptied(String),
    /// Someone else abandoned the round: it is over, and this driver writes no verdict.
    Abandoned,
    /// The base alone reproduces the red: no member is at fault and none is ejected.
    BaseRed { base: String, why: String },
    /// The red tier is green on the host the last green ran on: no member is charged, and the
    /// round certifies again there.
    RunnerDifference {
        tests: Vec<String>,
        red_on: String,
        green_on: String,
    },
    /// The probe ceiling was reached without naming a member: the red is kept for the next round.
    Unconverged {
        red: String,
        probes: usize,
        suspects: Vec<Id>,
        answers: ProbeAnswers,
    },
    /// A third pass of the round was red on tests that would again go to the flip judgement: the
    /// round ends on the tests it flipped, charging and suspecting no member.
    FlipLimit { tests: Vec<String> },
}

/// What the probes spent on one red answered, and whether the full membership reproduced it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProbeAnswers {
    pub red: usize,
    pub green: usize,
    pub none: usize,
    pub reproduced: bool,
}

/// Flip judgements one round may take across its passes.
pub const MAX_FLIP_JUDGEMENTS: usize = 2;

/// Runs each rerun a mender left in `dir` that has no answer yet, on the base plus the members
/// it does not remove, and writes the answer beside the request.
pub fn serve_probe_requests<R: RoundRunner>(runner: &mut R, dir: &std::path::Path, members: &[Member], graph: Option<&PackageGraph>) {
    use lifecycle::mending::{ProbeAnswer, ProbeRequest};
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut asked: Vec<std::path::PathBuf> = entries.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "req")).collect();
    asked.sort();
    for path in asked {
        let answer_path = path.with_extension("ans");
        if answer_path.exists() {
            continue;
        }
        let Some(req) = std::fs::read_to_string(&path).ok().and_then(|t| ProbeRequest::from_json(&t)) else { continue };
        let subset: Vec<Member> = members.iter().filter(|m| !req.without.contains(&m.id)).cloned().collect();
        let scope = unitattr::rerun_scope(&req.tests, graph);
        let found = runner.filter_green_in(&req.suite, &scope, &subset);
        let kept = runner.probe_kept();
        let answer = match found {
            Some(true) => ProbeAnswer::Green { kept },
            Some(false) => ProbeAnswer::Red { failed: runner.probe_failed(), kept },
            None => ProbeAnswer::NoVerdict { why: runner.probe_faults().join("; "), kept },
        };
        let tmp = path.with_extension("ans.tmp");
        if std::fs::write(&tmp, answer.to_json()).and_then(|()| std::fs::rename(&tmp, &answer_path)).is_err() {
            eprintln!("batcher: the answer to {} was not written", path.display());
        }
    }
}

type ProbeKey = (Vec<String>, Vec<Id>);

/// Every rerun a mender asked of `suite` in `pass` that has an answer, as the probe it was.
fn answered_probes(
    dir: &std::path::Path,
    pass: Option<u32>,
    suite: &str,
    members: &[Member],
    graph: Option<&PackageGraph>,
) -> Vec<(ProbeKey, Probed)> {
    use lifecycle::mending::{ProbeAnswer, ProbeRequest};
    let Ok(entries) = std::fs::read_dir(dir) else { return vec![] };
    let mut asked: Vec<std::path::PathBuf> = entries.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "req")).collect();
    asked.sort();
    asked
        .into_iter()
        .filter_map(|path| {
            let req = std::fs::read_to_string(&path).ok().and_then(|t| ProbeRequest::from_json(&t))?;
            if req.suite != suite || pass.is_some_and(|p| p != req.pass) {
                return None;
            }
            let answer = ProbeAnswer::from_json(&std::fs::read_to_string(path.with_extension("ans")).ok()?).ok()?;
            let mut ids: Vec<Id> = members.iter().filter(|m| !req.without.contains(&m.id)).map(|m| m.id.clone()).collect();
            ids.sort();
            let verdict = match &answer {
                ProbeAnswer::Green { .. } => Some(true),
                ProbeAnswer::Red { .. } => Some(false),
                ProbeAnswer::NoVerdict { .. } => return None,
            };
            let probed = Probed { verdict, output: answer.failed().join("\n"), kept: answer.kept().to_string() };
            Some(((unitattr::rerun_scope(&req.tests, graph), ids), probed))
        })
        .collect()
}

/// Every green or red rerun recorded on the failure of these `failed` tests, as the probe it was.
fn recorded_probes(
    records: &[lifecycle::mending::ProbeRecord],
    failed: &[String],
    members: &[Member],
    graph: Option<&PackageGraph>,
) -> Vec<(ProbeKey, Probed)> {
    let sorted = |lines: &[String]| {
        let mut lines = lines.to_vec();
        lines.sort();
        lines
    };
    let wanted = sorted(failed);
    records
        .iter()
        .filter(|r| r.call == "rerun" && sorted(&r.tests) == wanted)
        .filter_map(|r| {
            let verdict = match r.answer.as_str() {
                "green" => true,
                "red" => false,
                _ => return None,
            };
            let mut ids: Vec<Id> = members.iter().filter(|m| !r.without.contains(&m.id)).map(|m| m.id.clone()).collect();
            ids.sort();
            let probed = Probed { verdict: Some(verdict), output: r.failed.join("\n"), kept: r.kept.clone() };
            Some(((unitattr::rerun_scope(&r.tests, graph), ids), probed))
        })
        .collect()
}

/// The probes one attributed red may spend: one per member and two more, the positive control
/// included. A count, like `attribute_members`' `bound`, not a config key.
struct Probes {
    used: usize,
    ceiling: usize,
    size: usize,
    answers: ProbeAnswers,
    exhausted: bool,
    smallest_red: Option<Vec<Id>>,
    seen: BTreeMap<(Vec<String>, Vec<Id>), Probed>,
    /// Every probe this search ran with a verdict, in order; a seeded answer is not one.
    ran: Vec<(ProbeKey, Probed)>,
}

/// What a probing pass is followed by, which decides what it need not run itself.
#[derive(Clone, Copy, PartialEq)]
enum Follow {
    Nothing,
    /// The same members run again at the package scope.
    Wider,
    /// A pass over all the members follows, so no member is run alone here.
    Anything,
}

/// One probe's verdict with the output kept for it: the red's output, or where a base run's was kept.
#[derive(Clone)]
struct Probed {
    verdict: Option<bool>,
    output: String,
    kept: String,
}

impl Probed {
    fn none() -> Self {
        Probed {
            verdict: None,
            output: String::new(),
            kept: String::new(),
        }
    }
}

/// Runs the filter on `members` and collects what a red or a base run says.
fn probed<R: RoundRunner>(
    runner: &mut R,
    f: &FilterRed,
    scope: &[String],
    members: &[Member],
    on_host: bool,
) -> Probed {
    let verdict = filter_green_told(runner, f, scope, members, on_host);
    Probed {
        verdict,
        output: if verdict == Some(false) {
            runner.probe_output()
        } else {
            String::new()
        },
        kept: if members.is_empty() {
            runner.probe_kept()
        } else {
            String::new()
        },
    }
}

enum Control {
    Red,
    Green,
    Fault,
}

impl Probes {
    fn new(members: usize) -> Self {
        Probes {
            used: 0,
            ceiling: members + 2,
            size: members,
            answers: ProbeAnswers::default(),
            exhausted: false,
            smallest_red: None,
            seen: BTreeMap::new(),
            ran: vec![],
        }
    }

    /// Runs `probe` on `members` unless the ceiling is reached, which answers `None` without running.
    /// A verdict already had for the same scope and members is answered again, uncharged.
    fn run(
        &mut self,
        scope: &[String],
        members: &[Member],
        probe: impl FnOnce() -> Probed,
    ) -> Probed {
        let mut ids: Vec<Id> = members.iter().map(|m| m.id.clone()).collect();
        ids.sort();
        let key = (scope.to_vec(), ids);
        if let Some(had) = self.seen.get(&key) {
            return had.clone();
        }
        if self.used >= self.ceiling {
            self.exhausted = true;
            return Probed::none();
        }
        self.used += 1;
        let got = probe();
        let v = got.verdict;
        self.tally(v, members.len());
        if v.is_some() {
            self.ran.push((key.clone(), got.clone()));
            self.seen.insert(key, got.clone());
        }
        if v == Some(false)
            && self
                .smallest_red
                .as_ref()
                .is_none_or(|r| members.len() < r.len())
        {
            self.smallest_red = Some(members.iter().map(|m| m.id.clone()).collect());
        }
        got
    }

    fn tally(&mut self, verdict: Option<bool>, held: usize) {
        match verdict {
            Some(true) => self.answers.green += 1,
            Some(false) => {
                self.answers.red += 1;
                self.answers.reproduced |= held == self.size;
            }
            None => self.answers.none += 1,
        }
    }

    /// Whether a probe of exactly `members` came back green on the failing tests.
    fn full_green(&self, members: &[Member]) -> bool {
        let mut ids: Vec<Id> = members.iter().map(|m| m.id.clone()).collect();
        ids.sort();
        self.seen
            .iter()
            .any(|((_, held), p)| *held == ids && p.verdict == Some(true))
    }

    /// Takes a probe already run elsewhere as had, uncharged.
    fn seed(&mut self, key: ProbeKey, got: Probed) {
        self.tally(got.verdict, key.1.len());
        if got.verdict == Some(false) {
            let ids = key.1.clone();
            if self.smallest_red.as_ref().is_none_or(|r| ids.len() < r.len()) {
                self.smallest_red = Some(ids);
            }
        }
        self.seen.entry(key).or_insert(got);
    }

    fn verdict(&self, scope: &[String], members: &[Member]) -> Option<bool> {
        let mut ids: Vec<Id> = members.iter().map(|m| m.id.clone()).collect();
        ids.sort();
        self.seen
            .get(&(scope.to_vec(), ids))
            .and_then(|p| p.verdict)
    }

    /// How many leading `members` a run at `scope` already found green.
    fn green_prefix(&self, scope: &[String], members: &[Member]) -> usize {
        let ids: Vec<Id> = members.iter().map(|m| m.id.clone()).collect();
        (1..members.len())
            .rev()
            .find(|&k| {
                let mut head = ids[..k].to_vec();
                head.sort();
                self.seen
                    .get(&(scope.to_vec(), head))
                    .is_some_and(|p| p.verdict == Some(true))
            })
            .unwrap_or(0)
    }

    /// Every verdict had, as the run that left out the members it did not hold.
    fn runs(&self, members: &[Member]) -> Vec<ProofRun> {
        self.seen
            .iter()
            .filter_map(|((_, held), p)| {
                Some(ProofRun {
                    removal: members.iter().map(|m| m.id.clone()).filter(|id| !held.contains(id)).collect(),
                    result: if p.verdict? { "green" } else { "red" }.into(),
                })
            })
            .collect()
    }

    /// The full-membership probe that must reproduce the red before anything is searched; a
    /// probe with no verdict is retried once.
    fn control(
        &mut self,
        scopes: &[Vec<String>],
        members: &[Member],
        probe: &mut dyn FnMut(&[Member], usize) -> Probed,
    ) -> Control {
        for attempt in 0..2 {
            let scope = scopes
                .get(attempt)
                .or(scopes.last())
                .map_or(&[][..], |s| s.as_slice());
            let got = self.run(scope, members, || probe(members, attempt));
            match got.verdict {
                Some(true) => return Control::Green,
                Some(false) => return Control::Red,
                None => {}
            }
        }
        Control::Fault
    }

    fn end(&self, red: &str, members: &[Member]) -> RoundEnd {
        RoundEnd::Unconverged {
            red: red.to_string(),
            probes: self.used,
            answers: self.answers,
            suspects: self
                .smallest_red
                .clone()
                .unwrap_or_else(|| members.iter().map(|m| m.id.clone()).collect()),
        }
    }
}

const NOT_IN_PROBE: &str = "red in the corpus, green in the probe on the full membership";

/// A member stacked on one that leaves leaves with it.
fn with_dependents(members: &[Member], out: &mut BTreeMap<Id, Vec<String>>) {
    loop {
        let before = out.len();
        for m in members {
            if let Some(p) = m.stack.keys().find(|p| out.contains_key(*p)) {
                let suites = out[p].clone();
                out.entry(m.id.clone()).or_insert(suites);
            }
        }
        if out.len() == before {
            break;
        }
    }
}

/// A red probe that failed tests, none of them a test the round failed, said nothing about the
/// round's red; with either list empty the verdict stands.
fn told(runner: &mut impl RoundRunner, f: &FilterRed, verdict: Option<bool>) -> Option<bool> {
    if verdict != Some(false) {
        return verdict;
    }
    let round: Vec<&str> = f
        .failed
        .iter()
        .filter_map(|l| unitattr::failing_words(l))
        .map(|[_, _, t]| t)
        .collect();
    let probe = runner.probe_failed();
    if round.is_empty() || probe.is_empty() || probe.iter().any(|t| round.contains(&t.as_str())) {
        return verdict;
    }
    runner.probe_untold(&format!(
        "red on {}, none of the tests the round failed ({})",
        probe.join(", "),
        round.join(", ")
    ));
    None
}

fn filter_green_told<R: RoundRunner>(
    runner: &mut R,
    f: &FilterRed,
    scope: &[String],
    members: &[Member],
    on_host: bool,
) -> Option<bool> {
    let v = if on_host {
        runner.filter_green_on_host(&f.name, scope, members)
    } else {
        runner.filter_green_in(&f.name, scope, members)
    };
    told(runner, f, v)
}

/// Finds the members a filter red belongs to by running `scope` on member subsets: bisection,
/// the lone member, then each member alone.
fn probe_filter_owners<R: RoundRunner>(
    runner: &mut R,
    f: &FilterRed,
    tests: &str,
    scope: &[String],
    members: &[Member],
    probes: &mut Probes,
    follow: Follow,
) -> (Vec<Action>, &'static str, String) {
    let red = format!("{} red{tests}", f.name);
    let known_green = probes.green_prefix(scope, members);
    let full_known_green = probes.verdict(scope, members) == Some(true);
    let mut said: Vec<(Vec<Id>, String)> = vec![];
    let mut base_kept = String::new();
    let mut green_in = |runner: &mut R, m: &[Member]| {
        let got = probes.run(scope, m, || probed(runner, f, scope, m, false));
        if m.is_empty() && got.verdict.is_some() {
            base_kept = got.kept;
        }
        if got.verdict == Some(false) {
            said.push((m.iter().map(|x| x.id.clone()).collect(), got.output));
        }
        got.verdict
    };
    if follow != Follow::Nothing
        && known_green == 0
        && members.len() > 1
        && green_in(runner, members) == Some(true)
    {
        return (vec![], "unattributed", String::new());
    }
    let mut actions = bisect_members(&red, &mut |m| green_in(runner, m), members, known_green)
        .unwrap_or_default();
    if actions.is_empty() {
        actions = sole_member_culprit(&red, members);
    }
    if actions.is_empty() && follow == Follow::Anything && members.len() > 1 {
        return (actions, "unattributed", String::new());
    }
    if actions.is_empty()
        && follow == Follow::Wider
        && members.len() > 1
        && full_known_green
        && green_in(runner, &[]) != Some(false)
    {
        return (actions, "unattributed", String::new());
    }
    if actions.is_empty() && members.len() > 1 {
        match red_alone(&red, &mut |m| green_in(runner, m), members) {
            Alone::Owners(found) => {
                return (
                    with_probe_output(found, &said),
                    "unattributed",
                    String::new(),
                )
            }
            Alone::Base(said) if unitattr::scope_is_exact(scope) => {
                return (actions, "base", with_kept_output(said, &base_kept))
            }
            Alone::Base(_) => {
                let ran = if scope.is_empty() {
                    "workspace".to_string()
                } else {
                    scope.join(" ")
                };
                return (
                    actions,
                    "unattributed",
                    with_kept_output(
                        format!("base red on a wider run than the failing tests (scope: {ran})"),
                        &base_kept,
                    ),
                );
            }
            Alone::Unconverged => return (actions, "unattributed", String::new()),
            Alone::Cleared(said) => {
                return (actions, "unattributed", with_kept_output(said, &base_kept))
            }
            Alone::Flipped(said) => return (actions, "unattributed", said),
        }
    }
    (
        with_probe_output(actions, &said),
        "unattributed",
        String::new(),
    )
}

/// `said` followed by where the base probe's full output was kept, when it was.
fn with_kept_output(said: String, kept: &str) -> String {
    match (said.is_empty(), kept.is_empty()) {
        (_, true) => said,
        (true, false) => format!("output: {kept}"),
        (false, false) => format!("{said}; output: {kept}"),
    }
}

/// How much of a red probe's output an eject note carries: the tail, where a failing check says why.
const MAX_PROBE_OUTPUT: usize = 1500;

/// Appends to each ejection the output of the red probe that convicted it: the probe of that
/// member alone when there was one, else the last red probe.
fn with_probe_output(actions: Vec<Action>, said: &[(Vec<Id>, String)]) -> Vec<Action> {
    actions
        .into_iter()
        .map(|a| {
            let id = action_id(&a).clone();
            let out = said
                .iter()
                .find(|(subset, _)| subset.as_slice() == [id.clone()])
                .or(said.last())
                .map(|(_, o)| o.trim())
                .filter(|o| !o.is_empty());
            let Some(out) = out else { return a };
            let from = (out.len().saturating_sub(MAX_PROBE_OUTPUT)..=out.len())
                .find(|i| out.is_char_boundary(*i))
                .unwrap_or(0);
            let tail = &out[from..];
            match a {
                Action::Eject { id, line } => Action::Eject {
                    id,
                    line: format!("{line}\n{tail}"),
                },
                Action::Sequence { id, behind, line } => Action::Sequence {
                    id,
                    behind,
                    line: format!("{line}\n{tail}"),
                },
            }
        })
        .collect()
}

fn sorted(lines: &[String]) -> Vec<String> {
    let mut v = lines.to_vec();
    v.sort();
    v
}

/// The members present at the same tip in this red and the previous red that named no member on
/// the same tests, when the round without them is green: a green run without them is the evidence.
fn convict_recurring<R: RoundRunner, O: RoundOps>(
    runner: &mut R,
    ops: &O,
    f: &FilterRed,
    tests: &str,
    scope: &[String],
    members: &[Member],
    probes: &mut Probes,
) -> Vec<Action> {
    let Some(prior) = ops.prior_unnamed_red() else {
        return vec![];
    };
    if prior.filter != f.name || prior.failed != sorted(&f.failed) {
        return vec![];
    }
    let recurring: Vec<Member> = members
        .iter()
        .filter(|m| {
            prior
                .members
                .iter()
                .any(|(id, tip)| *id == m.id && *tip == m.tip)
        })
        .cloned()
        .collect();
    if recurring.is_empty() {
        return vec![];
    }
    let without = |gone: &[Member]| -> Vec<Member> {
        members
            .iter()
            .filter(|m| !gone.iter().any(|g| g.id == m.id))
            .cloned()
            .collect()
    };
    let rest = without(&recurring);
    if probes
        .run(scope, &rest, || probed(runner, f, scope, &rest, false))
        .verdict
        != Some(true)
    {
        return vec![];
    }
    let mut convicted = recurring.clone();
    let mut said: Vec<(Vec<Id>, String)> = vec![];
    if recurring.len() > 1 {
        let alone: Vec<Member> = recurring
            .iter()
            .filter(|m| {
                let rest = without(std::slice::from_ref(m));
                let got = probes.run(scope, &rest, || probed(runner, f, scope, &rest, false));
                if got.verdict == Some(false) {
                    said.push((vec![], got.output));
                }
                got.verdict == Some(true)
            })
            .cloned()
            .collect();
        if !alone.is_empty() {
            convicted = alone;
        }
    }
    let this = ops.round_name();
    let actions = convicted
        .iter()
        .map(|m| Action::Eject {
            id: m.id.clone(),
            line: format!(
                "{} red{tests} in rounds {} and {this} on the same tests, each with {} at {}; green without it (run: {} over {})",
                f.name,
                prior.batch,
                m.id,
                m.tip,
                f.name,
                scope.join(" ")
            ),
        })
        .collect();
    with_probe_output(actions, &said)
}

/// Probes the members a diff mapping names as suspects. A lone suspect is run by itself: it is
/// ejected only when the filter is red with it merged alone, never because nothing else is left.
fn probe_suspects<R: RoundRunner>(
    runner: &mut R,
    f: &FilterRed,
    tests: &str,
    scope: &[String],
    suspects: &[Member],
    probes: &mut Probes,
    follow: Follow,
) -> Vec<Action> {
    match suspects {
        [] => vec![],
        [only] => {
            let got = probes.run(scope, suspects, || {
                probed(runner, f, scope, suspects, false)
            });
            if got.verdict != Some(false) {
                return vec![];
            }
            let said = vec![(vec![only.id.clone()], got.output)];
            let line = format!(
                "{} red{tests} with only {} merged (bisected by running member subsets)",
                f.name, only.id
            );
            with_probe_output(
                vec![Action::Eject {
                    id: only.id.clone(),
                    line,
                }],
                &said,
            )
        }
        _ => probe_filter_owners(runner, f, tests, scope, suspects, probes, follow).0,
    }
}

fn tag_first_line(line: &str, note: &str) -> String {
    match line.split_once('\n') {
        Some((head, rest)) => format!("{head} {note}\n{rest}"),
        None => format!("{line} {note}"),
    }
}

fn base_lines_why(f: &FilterRed) -> Option<String> {
    if f.name != "spira-lint" {
        return None;
    }
    let first = f.unnamed.first()?;
    let more = match f.unnamed.len() - 1 {
        0 => String::new(),
        n => format!(" (and {n} more)"),
    };
    Some(format!(
        "{} red on a line no member owns: {first}{more}",
        f.name
    ))
}

/// A filter's red names its owners: they leave with the red as their evidence and the survivors
/// run the corpus again. A red naming no member cannot be attributed: it is filed (which holds
/// this membership) instead of re-cut — unless the runner can run the filter on member subsets,
/// which bisects the members.
fn eject_filter_owners<R: RoundRunner, O: RoundOps>(
    runner: &mut R,
    ops: &mut O,
    f: &FilterRed,
    members: &[Member],
) -> Result<FilterEject, String> {
    let mut probes = Probes::new(members.len());
    let ejected = eject_filter_owners_probing(runner, ops, f, members, &mut probes);
    record_ran_probes(ops, f, members, &probes);
    ejected
}

/// Leaves each probe the search ran at the failing tests' own scope on the failure, as the batcher's.
fn record_ran_probes<O: RoundOps>(ops: &mut O, f: &FilterRed, members: &[Member], probes: &Probes) {
    let scope = unitattr::rerun_scope(&f.failed, ops.package_graph().as_ref());
    for ((ran_at, kept_ids), got) in &probes.ran {
        let answer = match got.verdict {
            Some(true) => "green",
            Some(false) => "red",
            None => continue,
        };
        if *ran_at != scope || f.failed.is_empty() {
            continue;
        }
        let mut without: Vec<Id> = members.iter().map(|m| m.id.clone()).filter(|id| !kept_ids.contains(id)).collect();
        without.sort();
        let record = lifecycle::mending::ProbeRecord {
            call: "rerun".into(),
            by: lifecycle::mending::BATCHER.into(),
            without,
            tests: f.failed.clone(),
            answer: answer.into(),
            kept: got.kept.clone(),
            ..Default::default()
        };
        ops.record_probe(&f.name, record);
    }
}

fn eject_filter_owners_probing<R: RoundRunner, O: RoundOps>(
    runner: &mut R,
    ops: &mut O,
    f: &FilterRed,
    members: &[Member],
    probes: &mut Probes,
) -> Result<FilterEject, String> {
    let mut named: Vec<&(Id, String)> = f
        .named
        .iter()
        .filter(|(id, _)| members.iter().any(|m| &m.id == id))
        .filter(|_| !(is_test_phase(&f.name) && members.len() > 1))
        .collect();
    if !named.is_empty() && members.len() > 1 {
        match ask_mender(runner, ops, &f.name, members) {
            MenderSays::Returned { members: ids, diagnosis } => {
                let cut = eject_mender_return(ops, members, &f.name, &ids, &diagnosis)?;
                return Ok(if cut.survivors.is_empty() {
                    FilterEject::Emptied(cut.left)
                } else {
                    FilterEject::Survivors(cut.survivors)
                });
            }
            MenderSays::Silent { why } => {
                println!("batcher: {} red: {why}; the members its output names are suspects, not ejected", f.name);
                named.clear();
            }
        }
    }
    let base_lines = base_lines_why(f);
    if named.is_empty() {
        if let Some(why) = &base_lines {
            return Ok(FilterEject::BaseLines(why.clone()));
        }
    }
    if named.is_empty() && !f.harness.is_empty() {
        return Ok(FilterEject::Harness(format!(
            "{} on round commit {}",
            f.name,
            f.harness.join("; ")
        )));
    }
    if named.is_empty() {
        let mut heard = None;
        if is_test_phase(&f.name) && members.len() > 1 {
            let (probe_dir, graph) = (ops.probe_dir(), ops.package_graph());
            let mut serve = || {
                if let Some(dir) = &probe_dir {
                    serve_probe_requests(runner, dir, members, graph.as_ref());
                }
            };
            if let Some(outcome) = ops.await_mender(&f.name, &mut serve) {
                if outcome.outcome == crate::mender::Outcome::Returned {
                    if let Some((out, survivors)) = eject_returned_failure(ops, members, &outcome)? {
                        let left = who_left(members, &out);
                        if survivors.is_empty() {
                            return Ok(FilterEject::Emptied(left));
                        }
                        let rebuilt = ops.rebuild(&survivors)?;
                        return Ok(if rebuilt.is_empty() {
                            FilterEject::Emptied(left)
                        } else {
                            FilterEject::Survivors(rebuilt)
                        });
                    }
                }
                if outcome.outcome == crate::mender::Outcome::Returned {
                    println!(
                        "batcher: the mender of {} returned {:?}, which no member of the round is: searching by rerun instead",
                        f.name, outcome.members
                    );
                }
                heard = probe_dir.map(|dir| (dir, ops.mender_pass()));
            }
        }
        let ids: Vec<Id> = members.iter().map(|m| m.id.clone()).collect();
        let graph = ops.package_graph();
        let mut packages = unitattr::failing_packages(&f.failed);
        if let Some(g) = &graph {
            let mut owned: Vec<String> = vec![];
            for p in packages.iter().flat_map(|p| g.owners(p)) {
                if !owned.contains(&p) {
                    owned.push(p);
                }
            }
            packages = owned;
        }
        let tests = noted_tests(&f.failed);
        let scope = unitattr::rerun_scope(&f.failed, graph.as_ref());
        let mapped = graph
            .as_ref()
            .map(|g| unitattr::reaching(g, &packages, &ops.diffs(&ids)))
            .unwrap_or_default();
        let vias: BTreeMap<Id, String> = mapped.into_iter().collect();
        let mut actions: Vec<Action> = vec![];
        let mut kind = "unattributed";
        let mut cleared = String::new();
        if let Some((dir, pass)) = &heard {
            for (key, got) in answered_probes(dir, *pass, &f.name, members, graph.as_ref()) {
                probes.seed(key, got);
            }
        }
        for (key, got) in recorded_probes(&ops.pass_probes(&f.name), &f.failed, members, graph.as_ref()) {
            probes.seed(key, got);
        }
        let moved = match (runner.prior_runner(), runner.green_runner(&f.name)) {
            (Some(red_on), Some(green_on)) if red_on != green_on && members.len() > 1 => {
                Some((red_on, green_on))
            }
            _ => None,
        };
        let host_key = |s: &[String]| {
            let mut key = s.to_vec();
            if moved.is_some() {
                key.push("@host".into());
            }
            key
        };
        let reproduced = |runner: &mut R, probes: &mut Probes| {
            probes.control(
                &[host_key(&packages), host_key(&scope)],
                members,
                &mut |m, attempt| {
                    let ran = if attempt == 0 { &packages } else { &scope };
                    probed(runner, f, ran, m, moved.is_some())
                },
            )
        };
        let control = reproduced(runner, probes);
        let red_again = matches!(control, Control::Red);
        if let (Control::Green, Some((red_on, green_on))) = (&control, &moved) {
            return Ok(FilterEject::RunnerDifference {
                tests: f.failed.clone(),
                red_on: red_on.clone(),
                green_on: green_on.clone(),
            });
        }
        match control {
            Control::Fault => {
                let diffs = ops.diffs(&ids);
                let mut faults = fault_reasons(runner.probe_faults());
                if let Some((red_on, green_on)) = &moved {
                    faults.push_str(&format!("; the red ran on {red_on}, the tier last ran green on {green_on}, and the control on {green_on} gave no verdict either"));
                }
                if let Some((id, line)) = unitattr::assertion_owner(&f.assertion_lines, &diffs, &vias)
                    .filter(|_| members.len() == 1)
                {
                    let via = vias.get(&id).cloned().unwrap_or_default();
                    let why = format!(
                        "{} red{tests}: its diff adds `{line}`, the line the failing assertion's one side holds and the other lacks; it reaches {via}; the control probe gave no verdict{faults}",
                        f.name
                    );
                    let actions = vec![Action::Eject { id, line: why }];
                    let left = who_left(members, &leaving(members, &actions, &f.name));
                    return Ok(
                        match apply_build_actions(ops, members, &actions, &f.name, &f.failed)? {
                            Some(next) => FilterEject::Survivors(next),
                            None => FilterEject::Emptied(left),
                        },
                    );
                }
                let touched: Vec<String> = diffs
                    .iter()
                    .map(|d| {
                        let via = vias.get(&d.id).map_or("none", String::as_str);
                        format!("{}: {} (reach: {via})", d.id, d.paths.join(", "))
                    })
                    .collect();
                return Ok(FilterEject::Faulted(format!(
                    "{} red{tests}: the control probe on the full membership gave no verdict twice{faults}; members: {}; eject the owner with: queue round eject {} <id> {} --by concierge --reason \"<why>\"",
                    f.name,
                    touched.join("; "),
                    ops.round_name(),
                    ops.repo_name()
                )));
            }
            Control::Green => kind = "flipped",
            Control::Red => probes.smallest_red = None,
        }
        let mut base_ran_green = false;
        let unreached = red_again
            && (members.len() == 1 || scope == packages)
            && vias.is_empty()
            && !packages.is_empty()
            && graph
                .as_ref()
                .is_some_and(|g| packages.iter().all(|p| g.dirs.contains_key(p)));
        if unreached {
            let base = probes.run(&scope, &[], || probed(runner, f, &scope, &[], false));
            match base.verdict {
                Some(false) if unitattr::scope_is_exact(&scope) => {
                    let base_kept = base.kept;
                    let said = if base_kept.is_empty() {
                        "base red".to_string()
                    } else {
                        format!("base red; output kept at {base_kept}")
                    };
                    let mut page = vec![f.name.clone()];
                    page.extend(f.failed.iter().take(MAX_NOTED_TESTS).cloned());
                    page.push(format!("run alone: {said}"));
                    ops.incident("base", &page);
                    let mut paths: Vec<String> = packages
                        .iter()
                        .filter_map(|p| graph.as_ref().and_then(|g| g.dirs.get(p)).cloned())
                        .collect();
                    paths.sort();
                    paths.dedup();
                    return Ok(FilterEject::Base(base_why(
                        ops,
                        &paths,
                        &format!("{} red{tests} (run alone: {said})", f.name),
                    )));
                }
                Some(true) => base_ran_green = true,
                Some(false) => {}
                None if members.len() == 1 => {
                    return Ok(FilterEject::Unnamed(format!(
                        "{tests} (the base run gave no verdict)"
                    )));
                }
                None => {}
            }
        }
        if let (true, [only]) = (red_again, members) {
            let base_note = if base_ran_green {
                "; the same tests ran green on the base alone"
            } else {
                ""
            };
            let actions = vec![Action::Eject {
                id: only.id.clone(),
                line: format!(
                    "{} red{tests} in a round whose only member is {}, red again on a rerun of the unchanged tree{base_note}",
                    f.name, only.id
                ),
            }];
            let left = who_left(members, &leaving(members, &actions, &f.name));
            return Ok(
                match apply_build_actions(ops, members, &actions, &f.name, &f.failed)? {
                    Some(next) => FilterEject::Survivors(next),
                    None => FilterEject::Emptied(left),
                },
            );
        }
        if kind == "flipped" {
            cleared = NOT_IN_PROBE.to_string();
            println!("batcher: {} red{tests}: {NOT_IN_PROBE}", f.name);
        }
        if !vias.is_empty() && kind != "flipped" {
            let suspects: Vec<Member> = members
                .iter()
                .filter(|m| vias.contains_key(&m.id))
                .cloned()
                .collect();
            let mut found = probe_suspects(
                runner,
                f,
                &tests,
                &scope,
                &suspects,
                probes,
                if scope != packages {
                    Follow::Wider
                } else {
                    Follow::Anything
                },
            );
            if found.is_empty() && scope != packages {
                found = probe_suspects(
                    runner,
                    f,
                    &tests,
                    &packages,
                    &suspects,
                    probes,
                    Follow::Anything,
                );
            }
            actions = found
                .into_iter()
                .map(|a| {
                    let via = vias.get(action_id(&a)).cloned().unwrap_or_default();
                    let note = format!("(mapped by package: this member's diff touches {via})");
                    match a {
                        Action::Eject { id, line } => Action::Eject {
                            id,
                            line: tag_first_line(&line, &note),
                        },
                        Action::Sequence { id, behind, line } => Action::Sequence {
                            id,
                            behind,
                            line: tag_first_line(&line, &note),
                        },
                    }
                })
                .collect();
        }
        flip_on_full_green(probes, members, &actions, &mut kind, &mut cleared, &tests, &f.name);
        if actions.is_empty() && kind != "flipped" {
            actions = convict_recurring(runner, ops, f, &tests, &scope, members, probes);
        }
        if actions.is_empty() && kind != "flipped" {
            let narrow = probe_filter_owners(
                runner,
                f,
                &tests,
                &scope,
                members,
                probes,
                if scope != packages {
                    Follow::Wider
                } else {
                    Follow::Nothing
                },
            );
            (actions, kind, cleared) = narrow;
            flip_on_full_green(probes, members, &actions, &mut kind, &mut cleared, &tests, &f.name);
            if actions.is_empty() && kind == "unattributed" && scope != packages {
                (actions, kind, cleared) = probe_filter_owners(
                    runner,
                    f,
                    &tests,
                    &packages,
                    members,
                    probes,
                    Follow::Nothing,
                );
            }
        }
        flip_on_full_green(probes, members, &actions, &mut kind, &mut cleared, &tests, &f.name);
        if actions.is_empty() && probes.exhausted && kind != "flipped" {
            return Ok(FilterEject::Unconverged(unconverged(
                ops, &f.name, &f.failed, members, probes,
            )));
        }
        if actions.is_empty() && kind == "flipped" {
            let ids = flip_ids(&f.failed);
            if let Some(ids) = ids.filter(|ids| ids.len() <= MAX_FLIP_TESTS) {
                let judged = ops.flip_judgements();
                if judged.len() >= MAX_FLIP_JUDGEMENTS {
                    let mut tests: Vec<String> = judged.into_iter().flatten().chain(ids).collect();
                    let mut seen = BTreeSet::new();
                    tests.retain(|t| seen.insert(t.clone()));
                    return Ok(FilterEject::FlipLimit(tests));
                }
                println!(
                    "batcher: {} red{tests} is red on the round tree, green on rerun, on the base and on every member alone — shaped like a flip, asking its mender",
                    f.name
                );
                ops.record_flip_proof(&f.name, &probes.runs(members));
                let settled = settled_failures(runner, ops, &Decision::default(), members)?;
                if let Some(said) = settled.into_iter().find(|s| carries_red(&f.name, &s.suite)) {
                    match said.outcome {
                        crate::mender::Outcome::Flaky => {
                            return Ok(FilterEject::Flipped(ids, said.diagnosis));
                        }
                        crate::mender::Outcome::Returned => {
                            let line = format!("{} — returned by the mender of {}", said.diagnosis, f.name);
                            let actions: Vec<Action> = said
                                .members
                                .iter()
                                .filter(|id| members.iter().any(|m| &m.id == *id))
                                .map(|id| Action::Eject { id: id.clone(), line: line.clone() })
                                .collect();
                            if !actions.is_empty() {
                                let left = who_left(members, &leaving(members, &actions, &f.name));
                                return Ok(
                                    match apply_build_actions(ops, members, &actions, &f.name, &f.failed)? {
                                        Some(next) => FilterEject::Survivors(next),
                                        None => FilterEject::Emptied(left),
                                    },
                                );
                            }
                        }
                        _ => {}
                    }
                }
            }
            kind = "unattributed";
        }
        if actions.is_empty() {
            let mut page = vec![f.name.clone()];
            page.extend(f.failed.iter().take(MAX_NOTED_TESTS).cloned());
            if !cleared.is_empty() {
                page.push(format!("run alone: {cleared}"));
            }
            ops.incident(kind, &page);
            if kind != "base" {
                ops.record_unnamed_red(&f.name, &sorted(&f.failed), members);
            }
            if kind == "base" {
                let mut paths: Vec<String> = packages
                    .iter()
                    .filter_map(|p| graph.as_ref().and_then(|g| g.dirs.get(p)).cloned())
                    .collect();
                paths.sort();
                paths.dedup();
                return Ok(FilterEject::Base(base_why(
                    ops,
                    &paths,
                    &format!("{} red{tests} (run alone: {cleared})", f.name),
                )));
            }
            return Ok(FilterEject::Unnamed(format!(
                "{tests}{}",
                if cleared.is_empty() {
                    String::new()
                } else {
                    format!(" (run alone: {cleared})")
                }
            )));
        }
        let left = who_left(members, &leaving(members, &actions, &f.name));
        return Ok(
            match apply_build_actions(ops, members, &actions, &f.name, &f.failed)? {
                Some(next) => FilterEject::Survivors(next),
                None => FilterEject::Emptied(left),
            },
        );
    }
    let mut out: BTreeMap<Id, Vec<String>> = named
        .iter()
        .map(|(id, _)| (id.clone(), vec![f.name.clone()]))
        .collect();
    with_dependents(members, &mut out);
    for m in members {
        if out.contains_key(&m.id) {
            match named.iter().find(|(id, _)| *id == m.id) {
                Some((_, line)) => eject_filter_owner(ops, m, &f.name, line, &f.failed)
                    .map_err(refused)?,
                None => ops
                    .eject(m, std::slice::from_ref(&f.name), false)
                    .map_err(refused)?,
            }
        }
    }
    if let Some(why) = base_lines {
        return Ok(FilterEject::BaseLines(why));
    }
    let survivors: Vec<Member> = members
        .iter()
        .filter(|m| !out.contains_key(&m.id))
        .cloned()
        .collect();
    let left = who_left(members, &out);
    if survivors.is_empty() {
        return Ok(FilterEject::Emptied(left));
    }
    let rebuilt = ops.rebuild(&survivors)?;
    Ok(if rebuilt.is_empty() {
        FilterEject::Emptied(left)
    } else {
        FilterEject::Survivors(rebuilt)
    })
}

fn flips_with(ids: &[String], why: &str) -> Vec<(String, String)> {
    ids.iter().map(|id| (id.clone(), why.to_string())).collect()
}

/// The registry id of each failing test line, `None` when one cannot be named: a line that is
/// not `<STATUS> <binary> <test>`, or whose test name does not end in a test id.
pub fn flip_ids(failed: &[String]) -> Option<Vec<String>> {
    let mut ids: Vec<String> = vec![];
    for line in failed {
        let id = line_id(line)?;
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    (!ids.is_empty()).then_some(ids)
}

fn line_id(line: &str) -> Option<String> {
    let [_, _, test] = crate::unitattr::failing_words(line)?;
    let id = test.rsplit("::").next()?;
    let id_shaped = id.len() == 7
        && id.starts_with('t')
        && id[1..]
            .bytes()
            .all(|b| b.is_ascii_digit() || b.is_ascii_lowercase());
    id_shaped.then(|| format!("test:{id}"))
}

/// How many failing tests an eject note lists before it counts the rest.
const MAX_NOTED_TESTS: usize = 20;

fn noted_tests(failed: &[String]) -> String {
    let named: Vec<String> = failed
        .iter()
        .map(|l| match line_id(l) {
            Some(id) => format!("{l} [{id}]"),
            None => l.clone(),
        })
        .collect();
    let failed = &named[..];
    match failed.len() {
        0 => String::new(),
        n if n <= MAX_NOTED_TESTS => format!(": {}", failed.join("; ")),
        n => format!(
            ": {}; and {} more",
            failed[..MAX_NOTED_TESTS].join("; "),
            n - MAX_NOTED_TESTS
        ),
    }
}

/// A suite's first failing case passed `spira.test_case_deadline`: a hang guard, not a verdict
/// on the diff, so it ejects no one whose diff does not reach the suite.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeadlineRed {
    pub case: u64,
    pub secs: u64,
    pub load: Option<String>,
}

/// Splits a sole member's `reds` into the suites still to eject on and the harness-fault
/// descriptions of the deadline reds the member's diff does not reach.
fn deadline_faults<R: RoundRunner, O: RoundOps>(
    runner: &mut R,
    ops: &O,
    only: &Member,
    reds: &[String],
) -> (Vec<String>, Vec<String>) {
    let mut eject = vec![];
    let mut faults = vec![];
    for suite in reds {
        match runner.deadline_red(suite) {
            Some(d)
                if ops
                    .touching(suite, std::slice::from_ref(&only.id))
                    .is_empty() =>
            {
                let load = d.load.as_deref().unwrap_or("load unknown");
                faults.push(format!(
                    "{suite} case {} exceeded its {}s deadline ({load}); {}'s diff does not reach {suite}",
                    d.case, d.secs, only.id
                ));
            }
            _ => eject.push(suite.clone()),
        }
    }
    (eject, faults)
}

fn harness_fault(faults: &[String]) -> RoundEnd {
    let why = faults.join("; ");
    println!("batcher: harness fault — {why}; no member charged");
    RoundEnd::Faulted(format!("harness fault: {why}; no member charged"))
}

/// Files a ceiling-reached attribution: the red is kept for the next round to convict, an
/// `unattributed` incident is filed, and the round ends `Unconverged`.
fn unconverged<O: RoundOps>(
    ops: &mut O,
    red: &str,
    failed: &[String],
    members: &[Member],
    probes: &Probes,
) -> RoundEnd {
    println!(
        "batcher: {red} red: probe ceiling {} reached after {} probes without naming a member",
        probes.ceiling, probes.used
    );
    ops.record_unnamed_red(red, &sorted(failed), members);
    let mut page = vec![red.to_string()];
    page.extend(failed.iter().take(MAX_NOTED_TESTS).cloned());
    ops.incident("unattributed", &page);
    probes.end(red, members)
}

/// A round of one member has no one else to blame: a red nothing else names, and that a rerun reproduced, is that member's.
fn sole_member_culprit(red: &str, members: &[Member]) -> Vec<Action> {
    match members {
        [only] => vec![Action::Eject {
            id: only.id.clone(),
            line: format!("{red} in a round whose only member is {}", only.id),
        }],
        _ => vec![],
    }
}

/// A one-member round red that a rerun reproduced (or red on a build) ends by ejecting that member.
fn eject_sole_member<O: RoundOps>(
    ops: &mut O,
    members: &[Member],
    red: &str,
    filter: &str,
) -> Result<RoundEnd, String> {
    let actions = sole_member_culprit(red, members);
    let left = who_left(members, &leaving(members, &actions, filter));
    apply_build_actions(ops, members, &actions, filter, &[])?;
    Ok(RoundEnd::Emptied(format!("{filter} red {left}")))
}

/// A one-member round red on several suites ejects that member on the suites themselves, so
/// the record reads each suite's own failing lines.
fn eject_sole_member_on_suites<O: RoundOps>(
    ops: &mut O,
    members: &[Member],
    red: &str,
    suites: &[String],
) -> Result<RoundEnd, String> {
    let [only] = members else {
        return Err("a sole-member eject needs exactly one member".to_string());
    };
    let named = suites.join(",");
    let left = who_left(
        members,
        &leaving(members, &sole_member_culprit(red, members), &named),
    );
    eject_owner(ops, only, suites, &[], None, true).map_err(refused)?;
    Ok(RoundEnd::Emptied(format!("{named} red {left}")))
}

/// A red that survived its attribution belongs to the members whose diffs the red suites cover:
/// one suspect leaves; several are each run alone; none, or none red alone, runs every member alone.
fn confirmed_attribution<R: RoundRunner, O: RoundOps>(
    runner: &mut R,
    ops: &mut O,
    members: &[Member],
    reds: &[String],
) -> Result<RoundEnd, String> {
    let ids: Vec<Id> = members.iter().map(|m| m.id.clone()).collect();
    let touched: Vec<(&String, Vec<Id>)> =
        reds.iter().map(|s| (s, ops.touching(s, &ids))).collect();
    let suspects: Vec<Member> = members
        .iter()
        .filter(|m| touched.iter().any(|(_, t)| t.contains(&m.id)))
        .cloned()
        .collect();
    let named = reds.join(",");
    let mut found: Vec<Action> = vec![];
    let mut base_red: Vec<String> = vec![];
    let mut said: Vec<String> = vec![];
    let mut pools: Vec<&[Member]> = vec![];
    if suspects.len() > 1 {
        pools.push(&suspects);
    }
    pools.push(members);
    for pool in pools {
        said.clear();
        for suite in reds {
            let (alone, probes) = suite_alone(runner, suite, pool);
            match alone {
                Alone::Unconverged => {
                    return Ok(unconverged(ops, suite, &[], members, &probes));
                }
                Alone::Owners(a) => {
                    for act in a {
                        if !found.iter().any(|f| action_id(f) == action_id(&act)) {
                            found.push(act);
                        }
                    }
                }
                Alone::Base(w) => {
                    base_red.push(suite.clone());
                    said.push(format!("{suite}: {w}"));
                }
                Alone::Cleared(w) | Alone::Flipped(w) => said.push(format!("{suite}: {w}")),
            }
        }
        if !found.is_empty() || !base_red.is_empty() {
            break;
        }
    }
    if !found.is_empty() {
        return Ok(
            match apply_build_actions(ops, members, &found, &named, &[])? {
                Some(next) => RoundEnd::Land {
                    members: next,
                    attribution_secs: None,
                },
                None => RoundEnd::Emptied(format!("{named} red ejected every member")),
            },
        );
    }
    if !base_red.is_empty() {
        ops.incident("base", &base_red);
        let paths: Vec<String> = base_red.iter().map(|s| format!(":(glob)**/{s}")).collect();
        return Ok(RoundEnd::BaseRed {
            base: ops.base_sha(),
            why: base_why(
                ops,
                &paths,
                &format!("{} (run alone: {})", base_red.join(","), said.join("; ")),
            ),
        });
    }
    ops.judge(reds, &ids);
    Ok(RoundEnd::Blocked(format!(
        "unattributed red: {named} (run alone: {})",
        said.join("; ")
    )))
}

/// A red whose search found no owner and whose full membership came back green on the failing
/// tests is judged as a flip, whichever probe it was.
fn flip_on_full_green(
    probes: &Probes,
    members: &[Member],
    actions: &[Action],
    kind: &mut &'static str,
    cleared: &mut String,
    tests: &str,
    red: &str,
) {
    if *kind != "flipped" && actions.is_empty() && members.len() > 1 && probes.full_green(members) {
        *kind = "flipped";
        *cleared = NOT_IN_PROBE.to_string();
        println!("batcher: {red} red{tests}: {NOT_IN_PROBE}");
    }
}

/// The base-red reason: what failed, then the last commit on the base that touched it.
fn base_why<O: RoundOps>(ops: &O, paths: &[String], red: &str) -> String {
    match ops.last_touching(paths) {
        Some(line) => format!("{red}; last change touching it: {line}"),
        None => red.to_string(),
    }
}

enum FilterEject {
    Base(String),
    Unnamed(String),
    /// The red's culprit is a commit the round made itself: no member is charged.
    Harness(String),
    /// Nothing is left to land; who left and who stayed.
    Emptied(String),
    Survivors(Vec<Member>),
    /// Lint lines no member owns were left after the named members were ejected.
    BaseLines(String),
    /// The registry ids of tests whose mender answered `flaky`, and its diagnosis: they are
    /// disabled and the same members certify again.
    Flipped(Vec<String>, String),
    /// The control probe on the full membership gave no verdict twice: the round is not judged.
    Faulted(String),
    /// Green on the host the tier last ran green on: nobody is charged.
    RunnerDifference {
        tests: Vec<String>,
        red_on: String,
        green_on: String,
    },
    /// The probe ceiling was reached: the end the round takes.
    Unconverged(RoundEnd),
    /// The round's third flip judgement: every test it flipped, the new ones last.
    FlipLimit(Vec<String>),
}

/// The smallest `k` for which the first `k` of `members` fail to build, given that all of them do.
fn first_failing_prefix(
    green: &mut dyn FnMut(&[Member]) -> Option<bool>,
    members: &[Member],
    known_green: usize,
) -> Option<usize> {
    let (mut lo, mut hi) = (known_green, members.len());
    while hi - lo > 1 {
        let mid = (lo + hi) / 2;
        if green(&members[..mid])? {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    Some(hi)
}

/// Finds by prefix search what turns `red` on when no output names a member: one member alone,
/// or a pair, whose later member is held behind the earlier. `None` for three or more, or when
/// the runner cannot probe subsets.
fn bisect_members(
    red: &str,
    green: &mut dyn FnMut(&[Member]) -> Option<bool>,
    members: &[Member],
    known_green: usize,
) -> Option<Vec<Action>> {
    let k = first_failing_prefix(green, members, known_green)?;
    if k == 1 && members.len() > 1 && !green(&[])? {
        return None;
    }
    let last = &members[k - 1];
    let line = |what: &str| format!("{red} {what} (bisected by running member subsets)");
    if !green(std::slice::from_ref(last))? {
        return Some(vec![Action::Eject {
            id: last.id.clone(),
            line: line(&format!("with only {} merged", last.id)),
        }]);
    }
    let with_last = |n: usize| -> Vec<Member> {
        members[..n]
            .iter()
            .chain(std::iter::once(last))
            .cloned()
            .collect()
    };
    let (mut lo, mut hi) = (0, k - 1);
    while hi - lo > 1 {
        let mid = (lo + hi) / 2;
        if green(&with_last(mid))? {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    let partner = members.get(hi.checked_sub(1)?)?;
    if green(&[partner.clone(), last.clone()])? {
        return None;
    }
    Some(vec![Action::Sequence {
        id: last.id.clone(),
        behind: vec![partner.id.clone()],
        line: line(&format!("only with {} merged", partner.id)),
    }])
}

/// Members taken out of a round: who stayed, re-cut (empty when the round is emptied), and who
/// left, for the reason an emptied round carries.
struct Cut {
    survivors: Vec<Member>,
    left: String,
}

/// A red nobody was ejected for: the mender returned no member and no run without a member
/// proved it green.
fn red_held(red: &str, members: &[Member], why: &str) -> String {
    let ids: Vec<&str> = members.iter().map(|m| m.id.as_str()).collect();
    format!(
        "{red} red: {why}; nobody ejected; members: {}; suspect: the harness, the round or main",
        ids.join(",")
    )
}

fn ask_mender<R: RoundRunner, O: RoundOps>(
    runner: &mut R,
    ops: &mut O,
    red: &str,
    members: &[Member],
) -> MenderSays {
    let probe_dir = ops.probe_dir();
    let graph = probe_dir.as_ref().and_then(|_| ops.package_graph());
    let mut serve = || {
        if let Some(dir) = &probe_dir {
            serve_probe_requests(runner, dir, members, graph.as_ref());
        }
    };
    println!("batcher: {red} red: waiting for its mender before any member is ejected");
    match ops.await_red_mender(red, members, &mut serve) {
        MenderSays::Returned { members: named, diagnosis } => {
            let named: Vec<Id> = named
                .into_iter()
                .filter(|id| members.iter().any(|m| &m.id == id))
                .collect();
            if named.is_empty() {
                MenderSays::Silent { why: format!("its mender returned no member of this round: {diagnosis}") }
            } else {
                MenderSays::Returned { members: named, diagnosis }
            }
        }
        silent => silent,
    }
}

/// The members a mender returned leave with its diagnosis as their reason, their dependents
/// with them, and the rest are re-cut.
fn eject_mender_return<O: RoundOps>(
    ops: &mut O,
    members: &[Member],
    red: &str,
    named: &[Id],
    diagnosis: &str,
) -> Result<Cut, String> {
    let mut out: BTreeMap<Id, Vec<String>> = named
        .iter()
        .map(|id| (id.clone(), vec![red.to_string()]))
        .collect();
    with_dependents(members, &mut out);
    let evidence = format!("{diagnosis} — returned by the mender of {red}");
    println!("batcher: the mender returned {} for {red}: {evidence}", named.join(","));
    for m in members.iter().filter(|m| out.contains_key(&m.id)) {
        if named.contains(&m.id) {
            ops.eject_returned(m, &out[&m.id], &evidence)
        } else {
            ops.eject(m, &out[&m.id], false)
        }
        .map_err(refused)?;
    }
    let left = who_left(members, &out);
    let rest: Vec<Member> = members.iter().filter(|m| !out.contains_key(&m.id)).cloned().collect();
    let survivors = if rest.is_empty() { rest } else { ops.rebuild(&rest)? };
    Ok(Cut { survivors, left })
}

/// Applies the actions a green run without a member proved, and re-cuts the rest.
fn apply_proved<O: RoundOps>(
    ops: &mut O,
    members: &[Member],
    actions: &[Action],
    filter: &str,
) -> Result<Cut, String> {
    let left = who_left(members, &leaving(members, actions, filter));
    let survivors = apply_build_actions(ops, members, actions, filter, &[])?.unwrap_or_default();
    Ok(Cut { survivors, left })
}

/// A workspace-build or image-build red in a round of several members: the mender's return
/// names who leaves; without one, only a green subset build proves a member. A round of one
/// is judged by what its compiler errors and recipe say.
fn settle_build_red<R: RoundRunner, O: RoundOps>(
    runner: &mut R,
    ops: &mut O,
    members: &[Member],
    output: &str,
) -> Result<Result<Cut, String>, String> {
    let image = buildattr::is_image_build_red(output);
    if members.len() == 1 {
        let actions = if image {
            recipe_culprit(ops, members, output)
        } else {
            build_culprits(runner, ops, members, output)
        };
        return Ok(if actions.is_empty() {
            Err(red_held(WORKSPACE_BUILD, members, "no member can be named"))
        } else {
            Ok(apply_proved(ops, members, &actions, WORKSPACE_BUILD)?)
        });
    }
    let why = match ask_mender(runner, ops, WORKSPACE_BUILD, members) {
        MenderSays::Returned { members: named, diagnosis } => {
            return Ok(Ok(eject_mender_return(ops, members, WORKSPACE_BUILD, &named, &diagnosis)?));
        }
        MenderSays::Silent { why } => why,
    };
    let proved = if image {
        vec![]
    } else {
        bisect_members("the workspace fails to build", &mut |m| runner.builds(m), members, 0).unwrap_or_default()
    };
    Ok(if proved.is_empty() {
        let tail = buildattr::error_tail(output);
        Err(red_held(WORKSPACE_BUILD, members, &format!("the mender gave no verdict ({why}) and no run without a member is green: {tail}")))
    } else {
        Ok(apply_proved(ops, members, &proved, WORKSPACE_BUILD)?)
    })
}

/// A round image build red ejects the one member that changes the image recipe; no action when
/// no single member does.
fn recipe_culprit<O: RoundOps>(ops: &O, members: &[Member], output: &str) -> Vec<Action> {
    let diffs = ops.diffs(&members.iter().map(|m| m.id.clone()).collect::<Vec<_>>());
    let [owner] = buildattr::recipe_touchers(&diffs)[..] else {
        return vec![];
    };
    let line = format!(
        "the round image build failed and this member changes its recipe: {}",
        buildattr::error_tail(output)
    );
    vec![Action::Eject {
        id: owner.id.clone(),
        line,
    }]
}

/// What the compiler's errors name, else what building member subsets finds.
fn build_culprits<R: RoundRunner, O: RoundOps>(
    runner: &mut R,
    ops: &O,
    members: &[Member],
    output: &str,
) -> Vec<Action> {
    let ids: Vec<Id> = members.iter().map(|m| m.id.clone()).collect();
    let actions = buildattr::attribute(&buildattr::compile_errors(output), &ops.diffs(&ids));
    if !actions.is_empty() {
        return actions;
    }
    bisect_members(
        "the workspace fails to build",
        &mut |m| runner.builds(m),
        members,
        0,
    )
    .unwrap_or_default()
}

/// Ejects or sequences the members `actions` name, and the members stacked on them, and
/// re-cuts the rest; `None` when there is nothing to name or nobody left.
fn apply_build_actions<O: RoundOps>(
    ops: &mut O,
    members: &[Member],
    actions: &[Action],
    filter: &str,
    failed: &[String],
) -> Result<Option<Vec<Member>>, String> {
    if actions.is_empty() {
        return Ok(None);
    }
    let out = leaving(members, actions, filter);
    for m in members {
        match actions.iter().find(
            |a| matches!(a, Action::Eject { id, .. } | Action::Sequence { id, .. } if *id == m.id),
        ) {
            Some(Action::Eject { line, .. }) => {
                eject_filter_owner(ops, m, filter, line, failed).map_err(refused)?
            }
            Some(Action::Sequence { behind, line, .. }) => {
                ops.sequence(m, behind, line).map_err(refused)?
            }
            None if out.contains_key(&m.id) => ops
                .eject(m, &[filter.to_string()], false)
                .map_err(refused)?,
            None => {}
        }
    }
    let survivors: Vec<Member> = members
        .iter()
        .filter(|m| !out.contains_key(&m.id))
        .cloned()
        .collect();
    if survivors.is_empty() {
        return Ok(None);
    }
    let rebuilt = ops.rebuild(&survivors)?;
    Ok((!rebuilt.is_empty()).then_some(rebuilt))
}

/// The members the actions take out of the round, with the members stacked on them.
fn leaving(members: &[Member], actions: &[Action], filter: &str) -> BTreeMap<Id, Vec<String>> {
    let mut out: BTreeMap<Id, Vec<String>> = BTreeMap::new();
    for a in actions {
        let (Action::Eject { id, .. } | Action::Sequence { id, .. }) = a;
        out.insert(id.clone(), vec![filter.to_string()]);
    }
    with_dependents(members, &mut out);
    out
}

/// Who left a round and who stayed, for the reason a round that ended carries.
fn who_left(members: &[Member], out: &BTreeMap<Id, Vec<String>>) -> String {
    let ids = |left: bool| {
        members
            .iter()
            .filter(|m| out.contains_key(&m.id) == left)
            .map(|m| m.id.as_str())
            .collect::<Vec<_>>()
            .join(",")
    };
    match ids(false).as_str() {
        "" => format!("ejected every member ({})", ids(true)),
        kept => format!("ejected {}, kept {kept}", ids(true)),
    }
}

fn action_id(a: &Action) -> &Id {
    let (Action::Eject { id, .. } | Action::Sequence { id, .. }) = a;
    id
}

/// What running a red check on the base and on the base plus each member alone found.
enum Alone {
    /// Members whose tree alone is red, each with the per-member verdicts as its evidence.
    Owners(Vec<Action>),
    /// The base alone is red: no member is at fault.
    Base(String),
    /// No member's tree alone is red, or a run faulted before one could be named.
    Cleared(String),
    /// The base and every member alone are green: red only together, or a flip.
    Flipped(String),
    /// The probe ceiling was reached before the search named anyone.
    Unconverged,
}

fn fault_reasons(faults: Vec<String>) -> String {
    if faults.is_empty() {
        String::new()
    } else {
        format!(": {}", faults.join("; "))
    }
}

/// `red_alone` for a suite, after a positive control on the full membership and under the probe ceiling.
fn suite_alone<R: RoundRunner>(runner: &mut R, suite: &str, members: &[Member]) -> (Alone, Probes) {
    let mut probes = Probes::new(members.len());
    match probes.control(&[vec![]], members, &mut |m, _| Probed {
        verdict: runner.suite_green(suite, m),
        ..Probed::none()
    }) {
        Control::Green => return (Alone::Flipped(NOT_IN_PROBE.into()), probes),
        Control::Fault => {
            return (
                Alone::Cleared(format!(
                    "control probe gave no verdict{}",
                    fault_reasons(runner.probe_faults())
                )),
                probes,
            )
        }
        Control::Red => {}
    }
    let found = red_alone(
        &format!("{suite} red"),
        &mut |m| {
            probes
                .run(&[], m, || Probed {
                    verdict: runner.suite_green(suite, m),
                    ..Probed::none()
                })
                .verdict
        },
        members,
    );
    let found = match found {
        Alone::Owners(_) => found,
        _ if probes.exhausted => Alone::Unconverged,
        _ => found,
    };
    (found, probes)
}

fn verdict_word(v: Option<bool>) -> &'static str {
    match v {
        Some(true) => "green",
        Some(false) => "red",
        None => "unknown",
    }
}

/// Runs a check no output ties to a member on the base and then on the base plus each member
/// alone, and names every member whose tree is red. The verdicts are printed to the round log.
fn red_alone(
    red: &str,
    green: &mut dyn FnMut(&[Member]) -> Option<bool>,
    members: &[Member],
) -> Alone {
    let base = green(&[]);
    match base {
        None => return Alone::Cleared(String::new()),
        Some(false) => {
            println!("batcher: {red}: run alone: base red");
            return Alone::Base("base red".into());
        }
        Some(true) => {}
    }
    let verdicts: Vec<(&Member, Option<bool>)> = members
        .iter()
        .map(|m| (m, green(std::slice::from_ref(m))))
        .collect();
    let said = std::iter::once("base green".to_string())
        .chain(
            verdicts
                .iter()
                .map(|(m, v)| format!("{} {}", m.id, verdict_word(*v))),
        )
        .collect::<Vec<_>>()
        .join(", ");
    println!("batcher: {red}: run alone: {said}");
    let owners: Vec<Action> = verdicts
        .iter()
        .filter(|(_, v)| *v == Some(false))
        .map(|(m, _)| Action::Eject {
            id: m.id.clone(),
            line: format!(
                "{red} with only {} merged onto the base (run alone: {said})",
                m.id
            ),
        })
        .collect();
    if owners.is_empty() {
        if verdicts.iter().all(|(_, v)| *v == Some(true)) {
            Alone::Flipped(said)
        } else {
            Alone::Cleared(said)
        }
    } else {
        Alone::Owners(owners)
    }
}

/// What became of a run the runner failed.
enum Abort {
    Cut(Cut),
    Held(String),
    /// Neither a signal death nor a config fault: the harness's own error.
    Unowned,
}

/// A main run that died on a signal, or on a config key the merged tree does not declare, in a
/// round of several members: the mender's return names who leaves; without one, only a green
/// run on member subsets proves the signal's member, and a config fault holds the round.
fn eject_runner_abort<R: RoundRunner, O: RoundOps>(
    runner: &mut R,
    ops: &mut O,
    members: &[Member],
    err: &str,
) -> Result<Abort, String> {
    let config = buildattr::is_config_fault(err);
    let signal = buildattr::is_signal_death(err);
    if !config && !signal {
        return Ok(Abort::Unowned);
    }
    let ids: Vec<Id> = members.iter().map(|m| m.id.clone()).collect();
    if members.len() == 1 {
        return sole_member_abort(runner, ops, members, err);
    }
    if config && ops.config_key_changes(&ids).is_empty() {
        return Ok(Abort::Unowned);
    }
    let red = if config { CONFIG_FAULT } else { RUNNER_ABORT };
    let why = match ask_mender(runner, ops, red, members) {
        MenderSays::Returned { members: named, diagnosis } => {
            return Ok(Abort::Cut(eject_mender_return(ops, members, red, &named, &diagnosis)?));
        }
        MenderSays::Silent { why } => why,
    };
    let tail = buildattr::error_tail(err);
    if signal {
        let red_line = format!("testenv was killed by a signal ({tail})");
        let proved = bisect_members(&red_line, &mut |m| runner.runner_survives(m), members, 0)
            .unwrap_or_default()
            .into_iter()
            .find(|a| matches!(a, Action::Eject { .. }));
        if let Some(action) = proved {
            return Ok(Abort::Cut(apply_proved(ops, members, &[action], RUNNER_ABORT)?));
        }
    }
    Ok(Abort::Held(red_held(red, members, &format!("the mender gave no verdict ({why}) and no run without a member is green: {tail}"))))
}

/// A round of one member is judged by what the failure says: the config keys its diff changes,
/// the runner code it touches, or the member itself.
fn sole_member_abort<R: RoundRunner, O: RoundOps>(
    runner: &mut R,
    ops: &mut O,
    members: &[Member],
    err: &str,
) -> Result<Abort, String> {
    if let Some(next) = eject_config_fault(ops, members, err)? {
        let gone: BTreeMap<Id, Vec<String>> = members.iter().filter(|m| !next.iter().any(|n| n.id == m.id)).map(|m| (m.id.clone(), vec![])).collect();
        return Ok(Abort::Cut(Cut { left: who_left(members, &gone), survivors: next }));
    }
    if !buildattr::is_signal_death(err) {
        return Ok(Abort::Unowned);
    }
    let tail = buildattr::error_tail(err);
    let red = format!("testenv was killed by a signal ({tail})");
    let mut found = sole_member_culprit(&red, members);
    if found.is_empty() {
        found = bisect_members(&red, &mut |m| runner.runner_survives(m), members, 0).unwrap_or_default();
    }
    let Some(action) = found.into_iter().find(|a| matches!(a, Action::Eject { .. })) else {
        return Ok(Abort::Unowned);
    };
    Ok(Abort::Cut(apply_proved(ops, members, &[action], RUNNER_ABORT)?))
}

/// An image or config-resolution fault names the members whose diff adds or retires a config
/// key and ejects them with the fault's own lines; with no such member it stays a harness fault.
fn eject_config_fault<O: RoundOps>(
    ops: &mut O,
    members: &[Member],
    err: &str,
) -> Result<Option<Vec<Member>>, String> {
    if !buildattr::is_config_fault(err) {
        return Ok(None);
    }
    let tail = buildattr::error_tail(err);
    let actions: Vec<Action> = ops
        .config_key_changes(&members.iter().map(|m| m.id.clone()).collect::<Vec<_>>())
        .into_iter()
        .map(|(id, change)| Action::Eject {
            id,
            line: format!("this member's diff changes config keys ({change}) and the merged tree cannot resolve its config: {tail}"),
        })
        .collect();
    if actions.is_empty() {
        return Ok(None);
    }
    Ok(Some(
        apply_build_actions(ops, members, &actions, CONFIG_FAULT, &[])?.unwrap_or_default(),
    ))
}

/// In a round of one member, a red the reruns could not attribute belongs to it when its diff
/// touches the suite; in a round of several, touching names no one.
fn own_by_touch<O: RoundOps>(ops: &O, d: &mut Decision, members: &[Member]) {
    let ids: Vec<Id> = members.iter().map(|m| m.id.clone()).collect();
    for suite in std::mem::take(&mut d.unattributed) {
        match ops.touching(&suite, &ids)[..] {
            [ref owner] => {
                println!("batcher: red {suite} could not be attributed by rerun; only {owner}'s diff touches it");
                d.owners.entry(owner.clone()).or_default().push(suite);
            }
            _ => d.unattributed.push(suite),
        }
    }
}

const EJECT_REFUSED: &str = "\u{1}eject-refused\u{1}";

/// The lifted rows whose owner is still in the round.
fn lifted_in<O: RoundOps + ?Sized>(ops: &O, members: &[Member]) -> Vec<(String, Id)> {
    ops.lifted()
        .into_iter()
        .filter(|(_, o)| members.iter().any(|m| &m.id == o))
        .collect()
}

enum Check {
    Suite(String),
    Filter {
        name: String,
        scope: Vec<String>,
        lines: Vec<String>,
    },
}

struct LiftedRed {
    test: String,
    owner: Id,
    check: Check,
}

enum Lifted {
    Blocked(String),
    Emptied(String),
    Members { members: Vec<Member>, ejected: bool },
}

/// A filter red split into the failing lines that belong to lifted rows and the filter's own remainder.
fn split_lifted_filter<O: RoundOps>(
    ops: &O,
    f: &FilterRed,
    members: &[Member],
) -> (Vec<LiftedRed>, FilterRed) {
    let lifted = lifted_in(ops, members);
    if lifted.is_empty() {
        return (vec![], f.clone());
    }
    let graph = ops.package_graph();
    let mut reds: Vec<LiftedRed> = vec![];
    let mut rest = f.clone();
    rest.failed.clear();
    for line in &f.failed {
        let hit = line_id(line).and_then(|id| lifted.iter().find(|(t, _)| *t == id).cloned());
        match hit {
            Some((test, owner)) => reds.push(LiftedRed {
                check: Check::Filter {
                    name: f.name.clone(),
                    scope: unitattr::rerun_scope(std::slice::from_ref(line), graph.as_ref()),
                    lines: vec![line.clone()],
                },
                test,
                owner,
            }),
            None => rest.failed.push(line.clone()),
        }
    }
    (reds, rest)
}

fn suite_reds<O: RoundOps>(ops: &O, suites: &[String], members: &[Member]) -> Vec<LiftedRed> {
    let lifted = lifted_in(ops, members);
    suites
        .iter()
        .filter_map(|s| {
            let id = format!("suite:{s}");
            lifted
                .iter()
                .find(|(t, _)| *t == id)
                .map(|(t, o)| LiftedRed {
                    test: t.clone(),
                    owner: o.clone(),
                    check: Check::Suite(s.clone()),
                })
        })
        .collect()
}

/// Judges each lifted red on the base before any member is named for it. Red there too, the row
/// is kept and the round goes on; green there, the red came from the round: the members whose tree
/// alone is red leave, and when none is, the row's owner did not fix its flip and leaves.
fn settle_lifted<R: RoundRunner, O: RoundOps>(
    runner: &mut R,
    ops: &mut O,
    reds: &[LiftedRed],
    members: &[Member],
) -> Result<Lifted, String> {
    let mut actions: Vec<Action> = vec![];
    let mut tests: Vec<&str> = vec![];
    for red in reds {
        let mut green = |on: &[Member]| match &red.check {
            Check::Suite(s) => runner.suite_green(s, on),
            Check::Filter { name, scope, .. } => runner.filter_green_in(name, scope, on),
        };
        match green(&[]) {
            Some(false) => {
                let base_lines: Vec<String> = Some(runner.probe_output())
                    .filter(|t| !t.trim().is_empty())
                    .into_iter()
                    .collect();
                let merged: &[String] = match &red.check {
                    Check::Filter { lines, .. } => lines,
                    Check::Suite(_) => &[],
                };
                println!(
                    "batcher: {} red on the base too — the row stays, its owner {} lands",
                    red.test, red.owner
                );
                match ops.keep_lifted(&red.test, &red.owner, merged, &base_lines) {
                    Ok(bead) => println!("batcher: {} kept, re-pointed at {bead}", red.test),
                    Err(e) => {
                        return Ok(Lifted::Blocked(format!(
                            "cannot keep the row of {}: {e}",
                            red.test
                        )));
                    }
                }
            }
            Some(true) => {
                let culprits: Vec<&Member> = if members.len() > 1 {
                    members
                        .iter()
                        .filter(|m| green(std::slice::from_ref(m)) == Some(false))
                        .collect()
                } else {
                    vec![]
                };
                let named: Vec<(Id, String)> = if culprits.is_empty() {
                    vec![(
                        red.owner.clone(),
                        format!(
                            "{} still red on the merged tree with {}'s fix, green on the base",
                            red.test, red.owner
                        ),
                    )]
                } else {
                    culprits
                        .iter()
                        .map(|m| {
                            (
                                m.id.clone(),
                                format!("{} red with only {} merged onto the base", red.test, m.id),
                            )
                        })
                        .collect()
                };
                for (id, line) in named {
                    if !actions.iter().any(|a| *action_id(a) == id) {
                        actions.push(Action::Eject { id, line });
                    }
                }
                tests.push(&red.test);
            }
            None => {
                return Ok(Lifted::Blocked(format!(
                    "cannot tell whether {} is red on the base",
                    red.test
                )));
            }
        }
    }
    if actions.is_empty() {
        return Ok(Lifted::Members {
            members: members.to_vec(),
            ejected: false,
        });
    }
    Ok(
        match apply_build_actions(ops, members, &actions, &tests.join(","), &[])? {
            Some(next) => Lifted::Members {
                members: next,
                ejected: true,
            },
            None => Lifted::Emptied(format!("{} red with the owner's fix", tests.join(","))),
        },
    )
}

/// Ejects an owner of `suites`; one that entered at a resolution leaves naming whose lines the red is in.
fn eject_owner<O: RoundOps>(
    ops: &mut O,
    member: &Member,
    suites: &[String],
    failed: &[String],
    evidence: Option<&str>,
    owner: bool,
) -> Result<(), String> {
    let Some(resolution) = ops.resolution_of(&member.id) else {
        return ops.eject(member, suites, owner);
    };
    let evidence = evidence.map_or_else(|| ops.red_evidence(suites), str::to_string);
    let fault = pathattr::fault(&evidence, &resolution, &ops.member_paths(&member.id));
    ops.eject_resolved(member, suites, failed, &evidence, (&resolution, fault), owner)
}

/// [`eject_owner`] for the owner of a filter's red, the line that names it being the evidence.
fn eject_filter_owner<O: RoundOps>(
    ops: &mut O,
    member: &Member,
    filter: &str,
    line: &str,
    failed: &[String],
) -> Result<(), String> {
    if ops.resolution_of(&member.id).is_none() {
        return ops.eject_on(member, filter, line, failed, true);
    }
    eject_owner(ops, member, &[filter.to_string()], failed, Some(line), true)
}

fn refused(reason: String) -> String {
    format!("{EJECT_REFUSED}{reason}")
}

/// The whole round: corpus with concurrent attribution; then, while anyone was ejected, the
/// owners' suites (only those) on the survivors' release build, attributed the same way. A
/// refused eject ends it `Blocked` with the refusal as the reason.
pub fn attribute_round<R: RoundRunner, O: RoundOps>(
    runner: &mut R,
    ops: &mut O,
    corpus: &[String],
    starting: Vec<Member>,
    budget: Budget,
) -> Result<RoundEnd, String> {
    let end = match attribute_members(runner, ops, corpus, starting, budget) {
        Err(e) => match e.strip_prefix(EJECT_REFUSED) {
            Some(reason) => Ok(RoundEnd::Blocked(reason.to_string())),
            None => Err(e),
        },
        ok => ok,
    };
    if matches!(end, Ok(RoundEnd::Land { .. })) {
        ops.clear_unnamed_red();
    }
    end
}

pub const RUNNER_DIFFERENCE: &str = "runner-difference";

fn runner_difference<O: RoundOps>(
    ops: &mut O,
    tests: Vec<String>,
    red_on: String,
    green_on: String,
) -> RoundEnd {
    let named: Vec<String> = tests
        .iter()
        .map(|t| t.rsplit(' ').next().unwrap_or(t).to_string())
        .collect();
    ops.incident(
        RUNNER_DIFFERENCE,
        &[format!(
            "{}: red on {red_on}, green on {green_on}",
            named.join(", ")
        )],
    );
    RoundEnd::RunnerDifference {
        tests,
        red_on,
        green_on,
    }
}

pub fn is_test_phase(name: &str) -> bool {
    matches!(name, "unit-tests" | "integration-tests")
}

/// The mender is filed per corpus suite, so a red named by either test phase is carried by the
/// `unit-tests` failure.
fn carries_red(red: &str, failure_suite: &str) -> bool {
    failure_suite == red || (is_test_phase(red) && failure_suite == "unit-tests")
}

pub fn is_filter_suite(name: &str) -> bool {
    matches!(name, "unit-tests" | "integration-tests" | "spira-lint") || name.starts_with("fence-")
}

/// A mender's return naming members of the round owns its red suite: they leave with the
/// diagnosis, their dependents with them, and nobody else leaves for that red. A return of a
/// suite that is not red in the attributed pass, or naming a stranger, is not acted on.
fn eject_returned_owners<O: RoundOps>(
    ops: &mut O,
    members: &[Member],
    red_suites: &[String],
    red_filter: Option<&FilterRed>,
) -> Result<Option<RoundEnd>, String> {
    let returned = ops.returned_for_attribution();
    eject_returns(ops, members, red_suites, red_filter, &returned)
}

fn eject_returns<O: RoundOps>(
    ops: &mut O,
    members: &[Member],
    red_suites: &[String],
    red_filter: Option<&FilterRed>,
    returned: &[crate::mender::Failure],
) -> Result<Option<RoundEnd>, String> {
    for f in returned {
        use crate::mender::Outcome as Said;
        if f.outcome != Said::Returned {
            continue;
        }
        let red = if is_filter_suite(&f.suite) {
            red_filter.is_some_and(|r| carries_red(&r.name, &f.suite))
        } else {
            red_suites.contains(&f.suite)
        };
        if !red {
            continue;
        }
        let Some((_, survivors)) = eject_returned_failure(ops, members, f)? else {
            continue;
        };
        if survivors.is_empty() {
            return Ok(Some(RoundEnd::Emptied("round emptied by ejection".into())));
        }
        return Ok(Some(RoundEnd::Land {
            members: survivors,
            attribution_secs: None,
        }));
    }
    Ok(None)
}

type Returned = (BTreeMap<Id, Vec<String>>, Vec<Member>);

/// Ejects the members one returned failure names, their dependents with them; `None` when it
/// names nobody or a stranger. Answers who left and who stays.
fn eject_returned_failure<O: RoundOps>(
    ops: &mut O,
    members: &[Member],
    f: &crate::mender::Failure,
) -> Result<Option<Returned>, String> {
    let in_round = |id: &Id| members.iter().any(|m| &m.id == id);
    if f.members.is_empty() || !f.members.iter().all(in_round) {
        return Ok(None);
    }
    let mut out: BTreeMap<Id, Vec<String>> = f
        .members
        .iter()
        .map(|id| (id.clone(), vec![f.suite.clone()]))
        .collect();
    with_dependents(members, &mut out);
    let survivors: Vec<Member> = members
        .iter()
        .filter(|m| !out.contains_key(&m.id))
        .cloned()
        .collect();
    let named = f.members.join(",");
    let evidence = format!("{} — returned by the mender of {}", f.diagnosis, f.suite);
    println!(
        "batcher: the mender returned {named} for {}: {evidence}",
        f.suite
    );
    for m in members.iter().filter(|m| out.contains_key(&m.id)) {
        if f.members.contains(&m.id) {
            ops.eject_returned(m, &out[&m.id], &evidence)
        } else {
            ops.eject(m, &out[&m.id], false)
        }
        .map_err(refused)?;
    }
    Ok(Some((out, survivors)))
}

fn attribute_members<R: RoundRunner, O: RoundOps>(
    runner: &mut R,
    ops: &mut O,
    corpus: &[String],
    starting: Vec<Member>,
    budget: Budget,
) -> Result<RoundEnd, String> {
    let start: Vec<Id> = starting.iter().map(|m| m.id.clone()).collect();
    let mut members = starting;
    let mut suites = corpus.to_vec();
    let mut kind = MainKind::Corpus;
    let mut worst: Option<u64> = None;
    let mut fixed = false;
    let bound = members.len() as u32 + 2;
    let mut retried = false;
    let mut image_retried = false;
    let mut base_retried = false;
    let t0 = runner.now();
    runner.set_members(&members);
    if runner.abandoned() {
        return Ok(RoundEnd::Abandoned);
    }
    if let Some(settled) = ops.settle_merges(&members) {
        let m = settled?;
        match m.next {
            crate::mender::Next::Stop { page } => return Ok(RoundEnd::Blocked(page)),
            crate::mender::Next::Pass { members: next, left, .. } => {
                for l in &left {
                    if let Some(member) = members.iter().find(|x| x.id == l.id) {
                        if l.is_stacked_dependent(&members) {
                            ops.eject(member, &[], false)
                        } else {
                            ops.eject_unmerged(member, &l.why)
                        }
                        .map_err(refused)?;
                    }
                }
                if next.is_empty() {
                    return Ok(RoundEnd::Emptied("round emptied by ejection".into()));
                }
                members = ops.rebuild(&next)?;
                if members.is_empty() {
                    return Ok(RoundEnd::Emptied("round emptied rebuilding the tree after the merge menders".into()));
                }
                runner.set_members(&members);
            }
        }
    }
    let mut build_unnamed = false;
    if let Some(out) = runner.prior_build_output() {
        let image = buildattr::is_image_build_red(&out);
        if let ([_], false) = (&members[..], image) {
            let first = buildattr::compile_errors(&out)
                .first()
                .map(|e| format!("{} at {}:{}: {}", e.head, e.file, e.line, e.message))
                .unwrap_or_else(|| buildattr::error_tail(&out));
            return eject_sole_member(ops, &members, &first, WORKSPACE_BUILD);
        }
        if members.len() > 1 {
            return Ok(match settle_build_red(runner, ops, &members, &out)? {
                Ok(cut) if cut.survivors.is_empty() => {
                    RoundEnd::Emptied(format!("{WORKSPACE_BUILD} red {}", cut.left))
                }
                Ok(cut) => {
                    println!(
                        "batcher: the corpus pass was red in workspace-build — {}, re-certifying {} member(s)",
                        cut.left,
                        cut.survivors.len()
                    );
                    RoundEnd::Land {
                        members: cut.survivors,
                        attribution_secs: None,
                    }
                }
                Err(why) => {
                    let faults = runner.probe_faults();
                    if !faults.is_empty() {
                        return Ok(harness_fault(&faults));
                    }
                    ops.incident(WORKSPACE_BUILD, &[WORKSPACE_BUILD.to_string()]);
                    RoundEnd::Blocked(why)
                }
            });
        }
        let actions = if image {
            recipe_culprit(ops, &members, &out)
        } else {
            build_culprits(runner, ops, &members, &out)
        };
        let next = apply_build_actions(ops, &members, &actions, WORKSPACE_BUILD, &[])?;
        if next.is_none() && !actions.is_empty() {
            let left = who_left(&members, &leaving(&members, &actions, WORKSPACE_BUILD));
            return Ok(RoundEnd::Emptied(format!("{WORKSPACE_BUILD} red {left}")));
        }
        build_unnamed = next.is_none();
        if let Some(survivors) = next {
            println!(
                "batcher: the corpus pass was red in workspace-build — attributed from its compiler output without a run, re-certifying {} member(s)",
                survivors.len()
            );
            return Ok(RoundEnd::Land {
                members: survivors,
                attribution_secs: None,
            });
        }
    }
    let prior_suites = runner.prior_red_suites();
    let prior = runner.prior_red();
    if let Some(end) = eject_returned_owners(ops, &members, &prior_suites, prior.as_ref())? {
        return Ok(end);
    }
    if let Some(f) = prior {
        let (reds, rest) = split_lifted_filter(&*ops, &f, &members);
        let f = if reds.is_empty() {
            f
        } else {
            match settle_lifted(runner, ops, &reds, &members)? {
                Lifted::Blocked(why) => return Ok(RoundEnd::Blocked(why)),
                Lifted::Emptied(why) => return Ok(RoundEnd::Emptied(why)),
                Lifted::Members { members: next, .. } => members = next,
            }
            if rest.failed.is_empty() {
                return Ok(RoundEnd::Land {
                    members,
                    attribution_secs: None,
                });
            }
            rest
        };
        println!(
            "batcher: {} red in the corpus pass — attributing it by its failing tests, without running the corpus again",
            f.name
        );
        match eject_filter_owners(runner, ops, &f, &members)? {
            FilterEject::Flipped(ids, why) => {
                if let Err(e) = ops.disable_flips(&flips_with(&ids, &why)) {
                    return Ok(RoundEnd::Blocked(format!(
                        "cannot disable the flip {}: {e}",
                        ids.join(", ")
                    )));
                }
                if !prior_suites.iter().any(|s| corpus.contains(s)) {
                    return Ok(RoundEnd::Land {
                        members,
                        attribution_secs: None,
                    });
                }
            }
            FilterEject::BaseLines(why) => return Ok(RoundEnd::Blocked(why)),
            FilterEject::Survivors(members) => {
                return Ok(RoundEnd::Land {
                    members,
                    attribution_secs: None,
                })
            }
            FilterEject::Emptied(left) => {
                return Ok(RoundEnd::Emptied(format!("{} red {left}", f.name)))
            }
            FilterEject::Base(why) => {
                return Ok(RoundEnd::BaseRed {
                    base: ops.base_sha(),
                    why,
                })
            }
            FilterEject::Harness(why) => {
                ops.incident("harness", std::slice::from_ref(&why));
                return Ok(harness_fault(&[why]));
            }
            FilterEject::Unnamed(tests) => {
                return Ok(RoundEnd::Blocked(format!(
                    "{} red{tests} names no member that can be ejected",
                    f.name
                )))
            }
            FilterEject::Faulted(why) => return Ok(RoundEnd::Faulted(why)),
            FilterEject::RunnerDifference {
                tests,
                red_on,
                green_on,
            } => return Ok(runner_difference(ops, tests, red_on, green_on)),
            FilterEject::Unconverged(end) => return Ok(end),
            FilterEject::FlipLimit(tests) => return Ok(RoundEnd::FlipLimit { tests }),
        }
    }
    let prior_reds: Vec<String> = prior_suites
        .into_iter()
        .filter(|s| corpus.contains(s))
        .collect();
    let lifted_prior = suite_reds(&*ops, &prior_reds, &members);
    let prior_reds: Vec<String> = prior_reds
        .into_iter()
        .filter(|s| {
            !lifted_prior
                .iter()
                .any(|r| matches!(&r.check, Check::Suite(x) if x == s))
        })
        .collect();
    if !lifted_prior.is_empty() {
        match settle_lifted(runner, ops, &lifted_prior, &members)? {
            Lifted::Blocked(why) => return Ok(RoundEnd::Blocked(why)),
            Lifted::Emptied(why) => return Ok(RoundEnd::Emptied(why)),
            Lifted::Members { members: next, .. } => members = next,
        }
        if prior_reds.is_empty() {
            return Ok(RoundEnd::Land {
                members,
                attribution_secs: None,
            });
        }
    }
    if !prior_reds.is_empty() {
        println!(
            "batcher: {} suite(s) red in the corpus pass — attributing them alone, without the corpus again",
            prior_reds.len()
        );
        if let [only] = &members[..] {
            let (eject, faults) = deadline_faults(runner, &*ops, only, &prior_reds);
            if eject.is_empty() {
                return Ok(harness_fault(&faults));
            }
            let touched: Vec<String> = eject
                .iter()
                .filter(|s| !ops.touching(s, std::slice::from_ref(&only.id)).is_empty())
                .cloned()
                .collect();
            if !touched.is_empty() {
                let red = format!("{} red in the corpus pass", touched.join(","));
                return eject_sole_member_on_suites(ops, &members, &red, &touched);
            }
        }
        if runner.confirmed() {
            return confirmed_attribution(runner, ops, &members, &prior_reds);
        }
        suites = prior_reds;
        kind = MainKind::Seeded;
    }
    // With no suite to run, nothing would build the tree again, and an empty list reads as green.
    if build_unnamed && suites.is_empty() {
        ops.incident(WORKSPACE_BUILD, &[WORKSPACE_BUILD.to_string()]);
        return Ok(RoundEnd::Blocked(
            "the round's workspace failed to build".into(),
        ));
    }
    for iteration in 0..bound {
        if runner.abandoned() {
            return Ok(RoundEnd::Abandoned);
        }
        suites = present_on(&*ops, suites, &start, &members);
        if suites.is_empty() {
            return Ok(RoundEnd::Land {
                members,
                attribution_secs: worst,
            });
        }
        let s = match drive(runner, &*ops, kind, &suites, &members, budget) {
            Ok(s) => s,
            Err(_) if runner.abandoned() => return Ok(RoundEnd::Abandoned),
            Err(e) if e.starts_with(BASE_MOVED) && !base_retried => {
                base_retried = true;
                println!("batcher: {e} — rebuilding the round once on the new base");
                let _ = runner.stop_main();
                match ops.base_moved(&members)? {
                    Some((sha, rebuilt)) => {
                        runner.set_base(&sha);
                        members = rebuilt;
                    }
                    None => members = ops.rebuild(&members)?,
                }
                continue;
            }
            Err(e) => match eject_runner_abort(runner, ops, &members, &e)? {
                Abort::Cut(cut) if cut.survivors.is_empty() => {
                    return Ok(RoundEnd::Emptied(
                        "the runner failed and every member left".into(),
                    ))
                }
                Abort::Cut(cut) => {
                    println!("batcher: the runner failed — the member the failure belongs to left, re-cutting {} member(s)", cut.survivors.len());
                    let _ = runner.stop_main();
                    members = cut.survivors;
                    continue;
                }
                Abort::Held(why) => {
                    ops.incident("unattributed", std::slice::from_ref(&why));
                    return Ok(RoundEnd::Blocked(why));
                }
                Abort::Unowned => return Err(e),
            },
        };
        if s.end == MainEnd::Abandoned {
            return Ok(RoundEnd::Abandoned);
        }
        if let MainEnd::Ejected(gone) = &s.end {
            let survivors: Vec<Member> = members.iter().filter(|m| !gone.contains(&m.id)).cloned().collect();
            println!(
                "batcher: iteration {iteration}: {} left beside the running pass — the pass stopped, re-cutting {} member(s)",
                gone.join(","),
                survivors.len()
            );
            if survivors.is_empty() {
                return Ok(RoundEnd::Emptied("every member left beside the running pass".into()));
            }
            members = ops.rebuild(&survivors)?;
            if members.is_empty() {
                return Ok(RoundEnd::Emptied("round emptied rebuilding the tree after an eject beside the pass".into()));
            }
            continue;
        }
        if let MainEnd::Stalled { waiting, idle_secs } = &s.end {
            ops.incident(ATTRIBUTION_STALLED, waiting);
            return Ok(RoundEnd::Stalled(format!(
                "attribution stalled: no progress for {idle_secs}s, waiting on {}",
                waiting.join(", ")
            )));
        }
        if s.end == MainEnd::ConfigDelta {
            let actions = bisect_members(
                "the merged config delta does not apply",
                &mut |m| runner.config_applies(m),
                &members,
                0,
            )
            .unwrap_or_default();
            if let Some(next) = apply_build_actions(ops, &members, &actions, CONFIG_DELTA, &[])? {
                println!("batcher: the merged config delta does not apply — culprits left, re-cutting {} member(s)", next.len());
                runner.stop_main()?;
                members = next;
                continue;
            }
            ops.incident(CONFIG_DELTA, &[CONFIG_DELTA.to_string()]);
            return Ok(RoundEnd::Blocked(
                "the merged config delta does not apply and no member's merge is to blame".into(),
            ));
        }
        if s.end == MainEnd::WorkspaceBuild {
            let output = runner.build_output();
            if buildattr::is_image_build_red(&output) && !image_retried {
                let diffs = ops.diffs(&members.iter().map(|m| m.id.clone()).collect::<Vec<_>>());
                if buildattr::recipe_touchers(&diffs).is_empty() {
                    image_retried = true;
                    println!("batcher: the round image build failed and no member changes its recipe — a harness fault, retrying once");
                    runner.stop_main()?;
                    continue;
                }
            }
            match settle_build_red(runner, ops, &members, &output)? {
                Ok(cut) if cut.survivors.is_empty() && members.len() == 1 => {
                    ops.incident("workspace-build", &[WORKSPACE_BUILD.to_string()]);
                    return Ok(RoundEnd::Blocked("the round's workspace failed to build".into()));
                }
                Ok(cut) if cut.survivors.is_empty() => {
                    return Ok(RoundEnd::Emptied(format!("{WORKSPACE_BUILD} red {}", cut.left)));
                }
                Ok(cut) => {
                    println!("batcher: the round's workspace failed to build — {}, re-cutting {} member(s)", cut.left, cut.survivors.len());
                    runner.stop_main()?;
                    members = cut.survivors;
                    continue;
                }
                Err(why) => {
                    let faults = runner.probe_faults();
                    if !faults.is_empty() {
                        return Ok(harness_fault(&faults));
                    }
                    ops.incident("workspace-build", &[WORKSPACE_BUILD.to_string()]);
                    return Ok(RoundEnd::Blocked(why));
                }
            }
        }
        if let Some(f) = &s.filter {
            let (reds, rest) = split_lifted_filter(&*ops, f, &members);
            let f = &if reds.is_empty() {
                f.clone()
            } else {
                match settle_lifted(runner, ops, &reds, &members)? {
                    Lifted::Blocked(why) => return Ok(RoundEnd::Blocked(why)),
                    Lifted::Emptied(why) => return Ok(RoundEnd::Emptied(why)),
                    Lifted::Members { members: next, .. } => members = next,
                }
                if rest.failed.is_empty() {
                    runner.stop_main()?;
                    continue;
                }
                rest
            };
            println!(
                "batcher: {} red before any suite ran, naming {} member(s)",
                f.name,
                f.named.len()
            );
            let next = match eject_filter_owners(runner, ops, f, &members)? {
                FilterEject::Survivors(next) => next,
                FilterEject::BaseLines(why) => return Ok(RoundEnd::Blocked(why)),
                FilterEject::Flipped(ids, why) => {
                    if let Err(e) = ops.disable_flips(&flips_with(&ids, &why)) {
                        return Ok(RoundEnd::Blocked(format!(
                            "cannot disable the flip {}: {e}",
                            ids.join(", ")
                        )));
                    }
                    members.clone()
                }
                FilterEject::Emptied(left) => {
                    return Ok(RoundEnd::Emptied(format!("{} red {left}", f.name)))
                }
                FilterEject::Base(why) => {
                    return Ok(RoundEnd::BaseRed {
                        base: ops.base_sha(),
                        why,
                    })
                }
                FilterEject::Harness(why) => {
                    ops.incident("harness", std::slice::from_ref(&why));
                    return Ok(harness_fault(&[why]));
                }
                FilterEject::Unnamed(tests) => {
                    return Ok(RoundEnd::Blocked(format!(
                        "{} red{tests} names no member that can be ejected",
                        f.name
                    )))
                }
                FilterEject::Faulted(why) => return Ok(RoundEnd::Faulted(why)),
                FilterEject::RunnerDifference {
                    tests,
                    red_on,
                    green_on,
                } => return Ok(runner_difference(ops, tests, red_on, green_on)),
                FilterEject::Unconverged(end) => return Ok(end),
                FilterEject::FlipLimit(tests) => return Ok(RoundEnd::FlipLimit { tests }),
            };
            runner.stop_main()?;
            members = next;
            continue;
        }
        if !s.returned.is_empty() {
            let mut out: BTreeMap<Id, Vec<String>> = BTreeMap::new();
            let mut why: BTreeMap<Id, String> = BTreeMap::new();
            for f in &s.returned {
                for id in f
                    .members
                    .iter()
                    .filter(|id| members.iter().any(|m| &m.id == *id))
                {
                    let suites = out.entry(id.clone()).or_default();
                    if !suites.contains(&f.suite) {
                        suites.push(f.suite.clone());
                    }
                    why.entry(id.clone()).or_insert_with(|| f.diagnosis.clone());
                }
            }
            let named: Vec<Id> = out.keys().cloned().collect();
            with_dependents(&members, &mut out);
            println!(
                "batcher: iteration {iteration}: a mender returned {} mid-pass — the pass stops and they leave",
                named.join(",")
            );
            for m in members.iter().filter(|m| out.contains_key(&m.id)) {
                match why.get(&m.id) {
                    Some(why) => ops.eject_returned(m, &out[&m.id], why),
                    None => ops.eject(m, &out[&m.id], false),
                }
                .map_err(refused)?;
            }
            let mut next_suites: Vec<String> = s.returned.iter().map(|f| f.suite.clone()).collect();
            next_suites.extend(s.decision.records.iter().map(|r| r.suite.clone()));
            next_suites.sort();
            next_suites.dedup();
            let survivors: Vec<Member> = members
                .iter()
                .filter(|m| !out.contains_key(&m.id))
                .cloned()
                .collect();
            if survivors.is_empty() {
                return Ok(RoundEnd::Emptied("round emptied by ejection".into()));
            }
            members = ops.rebuild(&survivors)?;
            if members.is_empty() {
                return Ok(RoundEnd::Emptied(
                    "round emptied rebuilding the tree after the menders".into(),
                ));
            }
            suites = next_suites;
            kind = MainKind::Verify;
            continue;
        }
        let mut d = s.decision;
        let lifted_reds = suite_reds(&*ops, &s.lifted_reds, &members);
        if !lifted_reds.is_empty() {
            match settle_lifted(runner, ops, &lifted_reds, &members)? {
                Lifted::Blocked(why) => return Ok(RoundEnd::Blocked(why)),
                Lifted::Emptied(why) => return Ok(RoundEnd::Emptied(why)),
                Lifted::Members {
                    members: next,
                    ejected: true,
                } => {
                    println!(
                        "batcher: an owner left for its lifted row — re-cutting {} member(s)",
                        next.len()
                    );
                    runner.stop_main()?;
                    members = next;
                    suites = d.records.iter().map(|r| r.suite.clone()).collect();
                    kind = MainKind::Verify;
                    continue;
                }
                Lifted::Members { ejected: false, .. } => {}
            }
        }
        if !d.records.is_empty() {
            println!(
                "batcher: iteration {iteration}: main run ended at +{}s, decision at +{}s",
                s.main_end_at.saturating_sub(t0),
                s.settled_at.saturating_sub(t0)
            );
        }
        ops.record(iteration, &d);
        for r in &d.records {
            worst = worst.max(r.attribution_secs());
            println!(
                "batcher: red {} → {}{} after {}s, {} rerun(s){}",
                r.suite,
                r.outcome.as_ref().map(Outcome::word).unwrap_or("unsettled"),
                match &r.outcome {
                    Some(Outcome::Owner(o)) => format!(" {}", o.join(",")),
                    _ => String::new(),
                },
                r.attribution_secs().unwrap_or(0),
                r.reruns,
                if r.settled_before_main_end {
                    ", settled before the main run ended"
                } else {
                    ""
                }
            );
        }
        if !d.base.is_empty() {
            ops.incident("base", &d.base);
        }
        let integration = d.integration_suites();
        if !integration.is_empty() && !fixed && ops.fix_integration(&members, &integration) {
            fixed = true;
            suites = integration;
            kind = MainKind::Verify;
            continue;
        }
        if fixed && !integration.is_empty() {
            ops.incident("integration", &integration);
            return Ok(RoundEnd::Blocked(format!(
                "integration red survived the in-round fix: {}",
                integration.join(",")
            )));
        }
        let faulted: Vec<&String> = d
            .unattributed
            .iter()
            .filter(|s| d.faulted.contains(s))
            .collect();
        if !faulted.is_empty() {
            let why = format!(
                "attribution faulted: its reruns of {} could not run",
                faulted
                    .iter()
                    .map(|s| s.as_str())
                    .collect::<Vec<_>>()
                    .join(",")
            );
            println!("batcher: {why}");
            return Ok(RoundEnd::Faulted(why));
        }
        if members.len() == 1 {
            own_by_touch(&*ops, &mut d, &members);
        }
        if !d.unattributed.is_empty() {
            if !retried && d.owners.is_empty() {
                retried = true;
                if let Some((sha, rebuilt)) = ops.base_moved(&members)? {
                    println!(
                        "batcher: unattributed red {} — base moved, retrying once on {sha}",
                        d.unattributed.join(",")
                    );
                    runner.set_base(&sha);
                    members = rebuilt;
                    suites = d.unattributed.clone();
                    kind = MainKind::Verify;
                    continue;
                }
            }
            let mut unattributed = d.unattributed.clone();
            if let [only] = &members[..] {
                let (eject, faults) = deadline_faults(runner, &*ops, only, &unattributed);
                if eject.is_empty() {
                    return Ok(harness_fault(&faults));
                }
                unattributed = eject;
            }
            let red = format!("unattributed red {}", unattributed.join(","));
            let alone = sole_member_culprit(&red, &members);
            if !alone.is_empty() {
                let named = unattributed.join(",");
                println!(
                    "batcher: {named} red names no member; the round's only member is the culprit"
                );
                eject_sole_member_on_suites(ops, &members, &red, &unattributed)?;
                return Ok(RoundEnd::Emptied(format!(
                    "{named} red ejected the only member"
                )));
            }
            let mut found: Vec<Action> = vec![];
            let mut base_red: Vec<String> = vec![];
            let mut said: Vec<String> = vec![];
            if members.len() > 1 {
                for suite in &d.unattributed {
                    let (alone, probes) = suite_alone(runner, suite, &members);
                    match alone {
                        Alone::Unconverged => {
                            return Ok(unconverged(ops, suite, &[], &members, &probes));
                        }
                        Alone::Owners(a) => {
                            for act in a {
                                if !found.iter().any(|f| action_id(f) == action_id(&act)) {
                                    found.push(act);
                                }
                            }
                        }
                        Alone::Base(w) => {
                            base_red.push(suite.clone());
                            said.push(format!("{suite}: {w}"));
                        }
                        Alone::Cleared(w) | Alone::Flipped(w) => said.push(format!("{suite}: {w}")),
                    }
                }
            }
            if !found.is_empty() {
                let named = d.unattributed.join(",");
                match apply_build_actions(ops, &members, &found, &named, &[])? {
                    Some(next) => {
                        println!("batcher: {named} red names no member; run alone it was red for {} — re-cutting {} member(s)", found.iter().map(|a| action_id(a).as_str()).collect::<Vec<_>>().join(","), next.len());
                        runner.stop_main()?;
                        members = next;
                        suites = d.unattributed.clone();
                        kind = MainKind::Verify;
                        continue;
                    }
                    None => {
                        return Ok(RoundEnd::Emptied(format!(
                            "{named} red ejected every member"
                        )))
                    }
                }
            }
            if !base_red.is_empty() {
                ops.incident("base", &base_red);
                let paths: Vec<String> =
                    base_red.iter().map(|s| format!(":(glob)**/{s}")).collect();
                return Ok(RoundEnd::BaseRed {
                    base: ops.base_sha(),
                    why: base_why(
                        ops,
                        &paths,
                        &format!("{} (run alone: {})", base_red.join(","), said.join("; ")),
                    ),
                });
            }
            let ids: Vec<Id> = members.iter().map(|m| m.id.clone()).collect();
            ops.judge(&d.unattributed, &ids);
            let alone = if said.is_empty() {
                String::new()
            } else {
                format!(" (run alone: {})", said.join("; "))
            };
            return Ok(RoundEnd::Blocked(format!(
                "unattributed red: {}{alone}",
                d.unattributed.join(",")
            )));
        }
        if d.owners.is_empty() {
            if !d.flaky.is_empty() {
                if let Some(end) = settle_flips(runner, ops, &d, &members, budget)? {
                    return Ok(end);
                }
            }
            return Ok(RoundEnd::Land {
                members,
                attribution_secs: worst,
            });
        }
        let (probe_dir, graph) = (ops.probe_dir(), ops.package_graph());
        let mut serve = || {
            if let Some(dir) = &probe_dir {
                serve_probe_requests(runner, dir, &members, graph.as_ref());
            }
        };
        let mended = ops.settle_mending(&d, &members, &mut serve);
        if let Some(settled) = mended {
            let m = settled?;
            if !m.unattributed.is_empty() {
                println!(
                    "batcher: ALARM mender returns named no member: {}",
                    m.unattributed.join(",")
                );
                ops.incident("unattributed", &m.unattributed);
            }
            match m.next {
                crate::mender::Next::Stop { page } => {
                    ops.incident("mender-page", &m.suites);
                    return Ok(RoundEnd::Blocked(page));
                }
                crate::mender::Next::Pass {
                    members: next,
                    left,
                    retry,
                } => {
                    for l in &left {
                        if let Some(member) = members.iter().find(|x| x.id == l.id) {
                            let own = d
                                .owners
                                .get(&l.id)
                                .cloned()
                                .unwrap_or_else(|| m.suites.clone());
                            if l.is_stacked_dependent(&members) {
                                ops.eject(member, &own, false)
                            } else {
                                ops.eject_returned(member, &own, &l.why)
                            }
                            .map_err(refused)?;
                        }
                    }
                    if next.is_empty() {
                        return Ok(RoundEnd::Emptied("round emptied by ejection".into()));
                    }
                    members = if retry && left.is_empty() {
                        next
                    } else {
                        ops.rebuild(&next)?
                    };
                    if members.is_empty() {
                        return Ok(RoundEnd::Emptied(
                            "round emptied rebuilding the tree after the menders".into(),
                        ));
                    }
                    suites = m.suites;
                    kind = MainKind::Verify;
                    continue;
                }
            }
        }
        // Every owner leaves with its suites; a member stacked on an owner leaves with it.
        let mut out: BTreeMap<Id, Vec<String>> = d.owners.clone();
        with_dependents(&members, &mut out);
        for m in &members {
            if let Some(s) = out.get(&m.id) {
                if d.owners.contains_key(&m.id) {
                    eject_owner(ops, m, s, &[], None, true)
                } else {
                    ops.eject(m, s, false)
                }
                .map_err(refused)?;
            }
        }
        let survivors: Vec<Member> = members
            .iter()
            .filter(|m| !out.contains_key(&m.id))
            .cloned()
            .collect();
        if survivors.is_empty() {
            return Ok(RoundEnd::Emptied("round emptied by ejection".into()));
        }
        members = ops.rebuild(&survivors)?;
        if members.is_empty() {
            return Ok(RoundEnd::Emptied(
                "round emptied rebuilding the tree after ejection".into(),
            ));
        }
        suites = d.owned_suites();
        kind = MainKind::Verify;
    }
    Ok(RoundEnd::Blocked(format!(
        "still ejecting after {bound} iterations"
    )))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::collections::BTreeSet;

    pub fn member(id: &str) -> Member {
        Member {
            id: id.into(),
            tip: format!("{id}-tip"),
            title: String::new(),
            priority: None,
            express: false,
            base_fix: false,
            certified_at: 0,
            stack: BTreeMap::new(),
            blocked_by: Vec::new(),
            provisional: false,
            entangled: vec![],
        }
    }

    /// Whether suite S is red on a tree holding these members.
    pub type RedFn = Box<dyn Fn(&str, &BTreeSet<String>) -> bool>;

    /// A round on a simulated clock. Main-run suite i finishes at `start + dur[i]` in a
    /// maxpar-wide pool; a job takes `job_secs`; `red(suite, members in the tree)` decides
    /// every result, `flaky` suites are red exactly once.
    pub struct Fake {
        pub t: u64,
        pub maxpar: usize,
        pub job_secs: u64,
        pub dur: BTreeMap<String, u64>,
        pub red: RedFn,
        pub flaky: BTreeSet<String>,
        /// Suites whose first flip-proof run on the whole round tree is red, once.
        pub flips_again: BTreeSet<String>,
        pub members: Vec<String>,
        pub main: Vec<(String, u64, bool)>,
        pub main_kind: Vec<(MainKind, Vec<String>)>,
        pub jobs: Vec<(Job, u64, JobResult)>,
        pub launched: Vec<Job>,
        pub reported: BTreeSet<String>,
        pub main_ended: Option<u64>,
        pub first_launch: Option<u64>,
        /// (t, corpus suites running, attribution jobs running)
        pub use_log: Vec<(u64, usize, usize)>,
        pub done_jobs: BTreeSet<u64>,
        pub bases: Vec<String>,
        pub stopped: u32,
        pub on_base: Option<std::rc::Rc<std::cell::Cell<bool>>>,
        /// A lint-like filter: red for a tree holding these members, naming the given ones.
        pub filter: Option<FilterFn>,
        pub filtered: Option<FilterRed>,
        /// What a red filter probe prints.
        pub probe_said: String,
        pub probe_kept: String,
        /// A compiler: the error text for a tree holding these members, if it does not build.
        pub compiler: Option<BuildFn>,
        pub build_failed: Option<String>,
        /// A runner that dies with this text while the member is in the tree.
        pub aborts_with: Option<(String, String)>,
        /// The next main run's poll fails with this, once.
        pub fails_once: Option<String>,
        /// Whether the fake can build a member subset, and each subset it was asked to build.
        pub bisects: bool,
        pub probes: Vec<Vec<String>>,
        /// Whether the fake can run a suite on a member subset, and each (suite, subset) it was asked for.
        pub runs_alone: bool,
        pub faults: Vec<String>,
        pub alone: Vec<(String, Vec<String>)>,
        /// The packages each scoped filter probe was asked to judge.
        pub scoped: Vec<Vec<String>>,
        /// The filter red of the corpus pass this attribution follows.
        pub prior: Option<FilterRed>,
        /// The suites the corpus pass this attribution follows ran red.
        pub prior_suites: Vec<String>,
        pub deadlines: BTreeMap<String, DeadlineRed>,
        pub confirmed: bool,
        /// The compiler output of the corpus pass this attribution follows, red in workspace-build.
        pub prior_build: Option<String>,
        /// Like the real runner: nothing answers a verify main or a job until a corpus main started.
        pub needs_runner: bool,
        pub runner_started: bool,
        /// A probe scoped to named tests finds nothing red: the red needs its whole package.
        pub narrow_clears: bool,
        /// The failing scope rerun on every member together comes back green.
        pub rerun_green: bool,
        /// Only a rerun narrowed to the failing tests, on every member together, comes back green.
        pub green_at_named_scope: bool,
        /// A scoped probe is red unless every token is `package=test`, and then red exactly when
        /// the tree holds m3.
        pub m3_alone_fails_named_tests: bool,
        /// A red filter probe fails this test, not the round's: on every scope, or only a wide one.
        pub fails_other: Option<String>,
        pub fails_other_wide_only: bool,
        pub last_failed: Vec<String>,
        pub untold: Vec<String>,
        /// A filter probe of exactly this member alone has no verdict.
        pub unknown_alone: Option<String>,
        /// A runner that cannot build a tree with members taken out: every such job fails to launch.
        pub refuses_removals: bool,
        /// Suite → the members whose diff adds it: a run naming it on a tree holding none of them dies as round-vm does.
        pub added_by: BTreeMap<String, Vec<String>>,
        /// The round is abandoned from this many main runs started, or from this time.
        pub abandoned_after_starts: Option<usize>,
        pub abandoned_at: Option<u64>,
        pub ejected_beside_pass: Vec<(u64, Vec<String>)>,
        /// Mirrors the clock for an `Ops` that answers by time.
        pub clock: Option<std::rc::Rc<std::cell::Cell<u64>>>,
        /// From this time on no main result, job result or end is ever answered.
        pub stalls_at: Option<u64>,
        pub stall: Option<u64>,
        /// Where the red pass ran, and where `tier` last ran green.
        pub prior_runner: Option<String>,
        pub green_runner: Option<String>,
        /// What a control probe on the host answers; `None` is no verdict.
        pub host_verdict: Option<bool>,
        /// A serving VM on the host was started; every probe since runs there.
        pub on_host: bool,
        pub host_asked: Vec<Vec<String>>,
    }

    pub type BuildFn = Box<dyn Fn(&BTreeSet<String>) -> Option<String>>;

    pub type FilterFn = Box<dyn Fn(&BTreeSet<String>) -> Option<FilterRed>>;

    impl Fake {
        pub fn new(red: impl Fn(&str, &BTreeSet<String>) -> bool + 'static) -> Fake {
            Fake {
                t: 0,
                maxpar: 2,
                job_secs: 3,
                dur: BTreeMap::new(),
                red: Box::new(red),
                flaky: BTreeSet::new(),
                flips_again: BTreeSet::new(),
                members: vec![],
                main: vec![],
                main_kind: vec![],
                jobs: vec![],
                launched: vec![],
                reported: BTreeSet::new(),
                main_ended: None,
                first_launch: None,
                use_log: vec![],
                done_jobs: BTreeSet::new(),
                bases: vec![],
                stopped: 0,
                on_base: None,
                filter: None,
                filtered: None,
                probe_said: String::new(),
                probe_kept: String::new(),
                compiler: None,
                build_failed: None,
                aborts_with: None,
                fails_once: None,
                bisects: false,
                probes: vec![],
                runs_alone: false,
                faults: Vec::new(),
                alone: vec![],
                scoped: vec![],
                prior: None,
                prior_suites: vec![],
                deadlines: BTreeMap::new(),
                confirmed: false,
                prior_build: None,
                needs_runner: false,
                runner_started: false,
                narrow_clears: false,
                rerun_green: false,
                green_at_named_scope: false,
                m3_alone_fails_named_tests: false,
                fails_other: None,
                fails_other_wide_only: false,
                last_failed: vec![],
                untold: vec![],
                unknown_alone: None,
                refuses_removals: false,
                added_by: BTreeMap::new(),
                abandoned_after_starts: None,
                abandoned_at: None,
                ejected_beside_pass: vec![],
                clock: None,
                stalls_at: None,
                stall: None,
                prior_runner: None,
                green_runner: None,
                host_verdict: None,
                on_host: false,
                host_asked: vec![],
            }
        }
        fn verdict(&mut self, suite: &str, tree: &BTreeSet<String>) -> bool {
            if self.flaky.remove(suite) {
                return false;
            }
            !(self.red)(suite, tree)
        }
        fn corpus_running(&self) -> usize {
            self.main
                .iter()
                .filter(|(_, fin, _)| *fin > self.t)
                .count()
                .min(self.maxpar)
        }
        fn jobs_running(&self) -> usize {
            self.jobs
                .iter()
                .filter(|(j, fin, _)| *fin > self.t && !self.done_jobs.contains(&j.id))
                .count()
        }
    }

    impl Fake {
        fn filter_green_in_say(
            &mut self,
            name: &str,
            packages: &[String],
            members: &[Member],
        ) -> Option<bool> {
            self.scoped.push(packages.to_vec());
            if self.on_host {
                self.host_asked
                    .push(members.iter().map(|m| m.id.clone()).collect());
            }
            if self.rerun_green && members.len() == self.members.len() {
                self.probes
                    .push(members.iter().map(|m| m.id.clone()).collect());
                return Some(true);
            }
            if self.green_at_named_scope
                && members.len() == self.members.len()
                && packages.iter().any(|p| p.contains('='))
            {
                self.probes
                    .push(members.iter().map(|m| m.id.clone()).collect());
                return Some(true);
            }
            if let [only] = members {
                if self.unknown_alone.as_deref() == Some(only.id.as_str()) {
                    return None;
                }
            }
            if self.m3_alone_fails_named_tests {
                let named = packages.iter().all(|p| p.contains('='));
                return Some(named && !members.iter().any(|m| m.id == "m3"));
            }
            if self.narrow_clears && packages.iter().any(|p| p.contains('=')) {
                self.probes.push(vec![]);
                return Some(true);
            }
            self.filter_green(name, members)
        }
    }

    impl RoundRunner for Fake {
        fn set_members(&mut self, members: &[Member]) {
            self.members = members.iter().map(|m| m.id.clone()).collect();
        }
        fn set_base(&mut self, sha: &str) {
            self.bases.push(sha.to_string());
            if let Some(c) = &self.on_base {
                c.set(true);
            }
        }
        fn start_main(&mut self, kind: MainKind, suites: &[String]) -> Result<(), String> {
            self.main_kind.push((kind, suites.to_vec()));
            if kind == MainKind::Corpus {
                self.runner_started = true;
            } else if self.needs_runner && !self.runner_started {
                return Err("no round-vm is running to answer the verify request".into());
            }
            self.main.clear();
            self.done_jobs.clear();
            self.jobs.clear();
            self.reported.clear();
            self.main_ended = None;
            let tree: BTreeSet<String> = self.members.iter().cloned().collect();
            if let Some(s) = suites.iter().find(|s| {
                self.added_by
                    .get(*s)
                    .is_some_and(|a| !a.iter().any(|m| tree.contains(m)))
            }) {
                return Err(format!("round-vm: suite list mismatch, not a harness fault — batch: unknown suite: {s}"));
            }
            self.filtered = self.filter.as_ref().and_then(|f| f(&tree));
            if self.filtered.is_some() {
                return Ok(());
            }
            self.build_failed = self.compiler.as_ref().and_then(|c| c(&tree));
            if self.build_failed.is_some() {
                return Ok(());
            }
            // LPT-free simple list scheduling: maxpar lanes, suites in the given order.
            let mut lanes = vec![self.t; self.maxpar];
            for s in suites {
                let d = *self.dur.get(s).unwrap_or(&5);
                let i = (0..lanes.len()).min_by_key(|&i| lanes[i]).unwrap();
                lanes[i] += d;
                let green = self.verdict(s, &tree);
                self.main.push((s.clone(), lanes[i], green));
            }
            Ok(())
        }
        fn poll_main(&mut self) -> Result<MainPoll, String> {
            let mut p = MainPoll::default();
            if self.stalls_at.is_some_and(|at| self.t >= at) {
                return Ok(p);
            }
            if let Some(text) = self.fails_once.take() {
                return Err(text);
            }
            if let Some((m, text)) = &self.aborts_with {
                if self.members.contains(m) {
                    return Err(text.clone());
                }
            }
            if let Some(out) = &self.build_failed {
                p.done = Some(if buildattr::is_config_delta_red(out) {
                    MainEnd::ConfigDelta
                } else {
                    MainEnd::WorkspaceBuild
                });
                return Ok(p);
            }
            for (s, fin, g) in &self.main {
                if *fin <= self.t && self.reported.insert(s.clone()) {
                    p.results.push((s.clone(), *g));
                }
            }
            if self.reported.len() == self.main.len() {
                self.main_ended.get_or_insert(self.t);
                p.done = Some(MainEnd::Ran);
            }
            Ok(p)
        }
        fn probe_output(&mut self) -> String {
            self.probe_said.clone()
        }
        fn probe_kept(&self) -> String {
            self.probe_kept.clone()
        }
        fn filter_red(&mut self) -> Option<FilterRed> {
            self.filtered.take()
        }
        fn prior_red(&mut self) -> Option<FilterRed> {
            self.prior.take()
        }
        fn confirmed(&self) -> bool {
            self.confirmed
        }
        fn prior_red_suites(&mut self) -> Vec<String> {
            std::mem::take(&mut self.prior_suites)
        }
        fn probe_label(&self) -> String {
            "b9".into()
        }
        fn prior_runner(&mut self) -> Option<String> {
            self.prior_runner.clone()
        }
        fn green_runner(&mut self, _tier: &str) -> Option<String> {
            self.green_runner.clone()
        }
        fn filter_green_on_host(
            &mut self,
            _name: &str,
            _scope: &[String],
            members: &[Member],
        ) -> Option<bool> {
            self.on_host = true;
            self.host_asked
                .push(members.iter().map(|m| m.id.clone()).collect());
            self.host_verdict
        }
        fn deadline_red(&mut self, suite: &str) -> Option<DeadlineRed> {
            self.deadlines.get(suite).cloned()
        }
        fn prior_build_output(&mut self) -> Option<String> {
            self.prior_build.take()
        }
        fn build_output(&mut self) -> String {
            self.build_failed.clone().unwrap_or_default()
        }
        fn builds(&mut self, members: &[Member]) -> Option<bool> {
            let tree: BTreeSet<String> = members.iter().map(|m| m.id.clone()).collect();
            self.probes.push(tree.iter().cloned().collect());
            let told = self
                .bisects
                .then(|| self.compiler.as_ref().and_then(|c| c(&tree)).is_none());
            if told.is_none() {
                self.faults.push("b1 workspace: rc 2".to_string());
            }
            told
        }
        fn config_applies(&mut self, members: &[Member]) -> Option<bool> {
            self.builds(members)
        }
        fn suite_green(&mut self, suite: &str, members: &[Member]) -> Option<bool> {
            let tree: BTreeSet<String> = members.iter().map(|m| m.id.clone()).collect();
            self.alone
                .push((suite.to_string(), tree.iter().cloned().collect()));
            self.runs_alone.then(|| !(self.red)(suite, &tree))
        }
        fn filter_green(&mut self, _name: &str, members: &[Member]) -> Option<bool> {
            let tree: BTreeSet<String> = members.iter().map(|m| m.id.clone()).collect();
            self.probes.push(tree.iter().cloned().collect());
            (self.bisects || self.runs_alone)
                .then(|| self.filter.as_ref().is_none_or(|f| f(&tree).is_none()))
        }
        fn probe_faults(&mut self) -> Vec<String> {
            std::mem::take(&mut self.faults)
        }
        fn probe_failed(&mut self) -> Vec<String> {
            self.last_failed.clone()
        }
        fn probe_untold(&mut self, why: &str) {
            self.untold.push(why.to_string());
            self.faults.push(why.to_string());
        }
        fn filter_green_in(
            &mut self,
            name: &str,
            packages: &[String],
            members: &[Member],
        ) -> Option<bool> {
            let v = self.filter_green_in_say(name, packages, members);
            let wide = !packages.iter().any(|p| p.contains('='));
            self.last_failed = match &self.fails_other {
                Some(t) if v == Some(false) && (wide || !self.fails_other_wide_only) => {
                    vec![t.clone()]
                }
                _ => vec![],
            };
            v
        }
        fn runner_survives(&mut self, members: &[Member]) -> Option<bool> {
            self.probes
                .push(members.iter().map(|m| m.id.clone()).collect());
            self.bisects.then(|| {
                self.aborts_with
                    .as_ref()
                    .is_none_or(|(m, _)| !members.iter().any(|x| &x.id == m))
            })
        }
        fn stop_main(&mut self) -> Result<(), String> {
            self.stopped += 1;
            self.main.clear();
            self.jobs.clear();
            Ok(())
        }
        fn launch(&mut self, job: &Job) -> Result<(), String> {
            self.runner_started = true;
            self.launched.push(job.clone());
            if self.refuses_removals && !job.removal.is_empty() {
                return Err("no tree without those members".into());
            }
            self.first_launch.get_or_insert(self.t);
            let tree: BTreeSet<String> = self
                .members
                .iter()
                .filter(|m| !job.removal.contains(m))
                .cloned()
                .collect();
            let flips_again = job.id >= FLIP_JOB_BASE
                && job.purpose == Purpose::Plain
                && self.flips_again.remove(&job.suite);
            let green = !flips_again && self.verdict(&job.suite, &tree);
            self.jobs.push((
                job.clone(),
                self.t + self.job_secs,
                if green {
                    JobResult::Green
                } else {
                    JobResult::Red
                },
            ));
            Ok(())
        }
        fn poll_jobs(&mut self) -> Vec<(u64, JobResult)> {
            let mut out = vec![];
            if self.stalls_at.is_some_and(|at| self.t >= at) {
                return out;
            }
            for (j, fin, r) in &self.jobs {
                if *fin <= self.t && self.done_jobs.insert(j.id) {
                    out.push((j.id, *r));
                }
            }
            out
        }
        fn now(&self) -> u64 {
            self.t
        }
        fn abandoned(&mut self) -> bool {
            self.abandoned_after_starts
                .is_some_and(|n| self.main_kind.len() >= n)
                || self.abandoned_at.is_some_and(|t| self.t >= t)
        }
        fn pass_ejected(&mut self) -> Vec<String> {
            let t = self.t;
            let (due, later): (Vec<_>, Vec<_>) = std::mem::take(&mut self.ejected_beside_pass).into_iter().partition(|(at, _)| *at <= t);
            self.ejected_beside_pass = later;
            due.into_iter().flat_map(|(_, ids)| ids).collect()
        }
        fn wait(&mut self) {
            self.use_log
                .push((self.t, self.corpus_running(), self.jobs_running()));
            self.t += 1;
            if let Some(c) = &self.clock {
                c.set(self.t);
            }
            assert!(self.t < 100_000, "the loop never settled");
            if let Some(at) = self.stalls_at {
                assert!(self.t < at + 10_000, "the loop never ended");
            }
        }
        fn stall_secs(&self) -> Option<u64> {
            self.stall
        }
    }

    #[derive(Default)]
    pub struct Ops {
        pub touch: BTreeMap<String, Vec<String>>,
        pub ejected: Vec<(String, Vec<String>)>,
        pub eject_evidence: Vec<(String, String)>,
        pub eject_failed: Vec<(String, Vec<String>)>,
        pub returned: Vec<(String, String)>,
        pub owner_flags: Vec<(String, bool)>,
        pub rebuilt: Vec<Vec<String>>,
        pub incidents: Vec<(String, Vec<String>)>,
        pub can_fix: bool,
        pub fix_calls: u32,
        pub fixed: Option<std::rc::Rc<std::cell::Cell<bool>>>,
        pub recorded: Vec<(u32, Decision)>,
        pub disabled: Vec<Vec<String>>,
        /// Each disabled registry id with the reason its row carries.
        pub disabled_why: Vec<(String, String)>,
        /// The flip proof runs left for each suite's mender.
        pub proofs: Vec<(String, Vec<ProofRun>)>,
        /// The probes the pass's failure already holds, and those the search leaves on it.
        pub held_probes: Vec<lifecycle::mending::ProbeRecord>,
        pub left_probes: Vec<(String, lifecycle::mending::ProbeRecord)>,
        pub judged: Vec<(Vec<String>, Vec<String>)>,
        /// Base shas the base will move to, one per `base_moved` call; empty means it never moves.
        pub moves: Vec<String>,
        /// Suite → the members whose diff adds it.
        pub adds: BTreeMap<String, Vec<String>>,
        /// The next pass the menders decide, once per red pass; empty means no mender owns it.
        pub menders: Vec<crate::mender::Next>,
        /// Failures the menders settle per red pass, decided by the real `mender::decide`.
        pub mender_failures: Vec<Vec<crate::mender::Failure>>,
        pub mender_prior: crate::mender::Prior,
        /// The first pass the merge menders decide, once; empty means the cut left no conflict to a mender.
        pub merge_menders: Vec<crate::mender::Next>,
        pub unmerged: Vec<(String, String)>,
        pub rebuilt_tips: Vec<Vec<(String, String)>>,
        pub diffs: Vec<MemberDiff>,
        pub config_changes: Vec<(Id, String)>,
        pub sequenced: Vec<(String, Vec<String>)>,
        pub resolutions: BTreeMap<Id, pathattr::ResolutionPaths>,
        pub member_own: BTreeMap<Id, Vec<String>>,
        pub red_text: String,
        pub resolved: Vec<(Id, pathattr::Fault)>,
        pub graph: Option<PackageGraph>,
        /// The re-cut of the survivors merges none of them.
        pub rebuilt_empty: bool,
        /// Every eject is refused with this line.
        pub refuse_eject: Option<String>,
        /// Every disable is refused with this line.
        pub refuse_disable: Option<String>,
        /// (time it settles, failure): what `mender_returns` answers once the fake clock reaches it.
        pub returns: Vec<(u64, crate::mender::Failure)>,
        pub attributed_returns: Vec<crate::mender::Failure>,
        pub clock: Option<std::rc::Rc<std::cell::Cell<u64>>>,
        pub returned_at: Vec<u64>,
        /// The kept red that named no member.
        pub unnamed: Option<UnnamedRed>,
        pub lifted: Vec<(String, String)>,
        pub kept: Vec<(String, String, Vec<String>, Vec<String>)>,
        pub keep_refused: Option<String>,
        /// Red → what its mender says; a red with no entry has a mender that never answers.
        pub mender_says: BTreeMap<String, MenderSays>,
        pub asked_menders: Vec<String>,
        /// What the mender of a failing test phase gives, once per ask; `None` is no outcome by its deadline.
        pub awaited: Vec<Option<crate::mender::Failure>>,
        /// How many members had been ejected when each await began.
        pub ejected_at_await: Vec<usize>,
        pub probe_dir_at: Option<std::path::PathBuf>,
    }

    pub fn returns(ids: &[&str], diagnosis: &str) -> MenderSays {
        MenderSays::Returned {
            members: ids.iter().map(|s| s.to_string()).collect(),
            diagnosis: diagnosis.into(),
        }
    }

    impl RoundOps for Ops {
        fn await_red_mender(&mut self, red: &str, _: &[Member], _: &mut dyn FnMut()) -> MenderSays {
            self.asked_menders.push(red.to_string());
            self.mender_says.get(red).cloned().unwrap_or(MenderSays::Silent {
                why: "no verdict by the deadline".into(),
            })
        }
        fn await_mender(&mut self, suite: &str, _serve: &mut dyn FnMut()) -> Option<crate::mender::Failure> {
            self.ejected_at_await.push(self.ejected.len());
            if self.awaited.is_empty() {
                return None;
            }
            self.awaited.remove(0).or(Some(crate::mender::Failure {
                suite: suite.to_string(),
                outcome: crate::mender::Outcome::Unsure,
                diagnosis: "no mender outcome by the deadline".into(),
                members: vec![],
            }))
        }
        fn probe_dir(&self) -> Option<std::path::PathBuf> {
            self.probe_dir_at.clone()
        }
        fn pass_probes(&self, _suite: &str) -> Vec<lifecycle::mending::ProbeRecord> {
            self.held_probes.clone()
        }
        fn record_probe(&mut self, suite: &str, record: lifecycle::mending::ProbeRecord) {
            self.left_probes.push((suite.to_string(), record));
        }

        fn suspects(&self, suite: &str, members: &[Id]) -> Vec<Id> {
            let t = self.touch.get(suite).cloned().unwrap_or_default();
            let mut v: Vec<Id> = members.iter().filter(|m| t.contains(m)).cloned().collect();
            v.extend(members.iter().filter(|m| !t.contains(m)).cloned());
            v
        }
        fn eject(&mut self, member: &Member, suites: &[String], owner: bool) -> Result<(), String> {
            if let Some(line) = &self.refuse_eject {
                return Err(line.clone());
            }
            self.ejected.push((member.id.clone(), suites.to_vec()));
            self.owner_flags.push((member.id.clone(), owner));
            Ok(())
        }
        fn resolution_of(&self, member: &Id) -> Option<pathattr::ResolutionPaths> {
            self.resolutions.get(member).cloned()
        }
        fn member_paths(&self, member: &Id) -> Vec<String> {
            self.member_own.get(member).cloned().unwrap_or_default()
        }
        fn red_evidence(&self, _: &[String]) -> String {
            self.red_text.clone()
        }
        fn eject_resolved(
            &mut self,
            member: &Member,
            suites: &[String],
            _failed: &[String],
            _evidence: &str,
            (_, fault): (&pathattr::ResolutionPaths, pathattr::Fault),
            owner: bool,
        ) -> Result<(), String> {
            self.resolved.push((member.id.clone(), fault));
            self.eject(member, suites, owner && fault == pathattr::Fault::Member)
        }
        fn eject_returned(
            &mut self,
            member: &Member,
            suites: &[String],
            why: &str,
        ) -> Result<(), String> {
            self.returned.push((member.id.clone(), why.to_string()));
            self.returned_at
                .push(self.clock.as_ref().map_or(0, |c| c.get()));
            self.eject(member, suites, true)
        }
        fn eject_on(
            &mut self,
            member: &Member,
            filter: &str,
            line: &str,
            failed: &[String],
            owner: bool,
        ) -> Result<(), String> {
            self.eject_failed.push((member.id.clone(), failed.to_vec()));
            self.eject_evidence
                .push((member.id.clone(), line.to_string()));
            self.eject(member, &[filter.to_string()], owner)
        }
        fn diffs(&self, _: &[Id]) -> Vec<MemberDiff> {
            self.diffs.clone()
        }
        fn config_key_changes(&self, _: &[Id]) -> Vec<(Id, String)> {
            self.config_changes.clone()
        }
        fn package_graph(&self) -> Option<PackageGraph> {
            self.graph.clone()
        }
        fn sequence(&mut self, member: &Member, behind: &[Id], line: &str) -> Result<(), String> {
            self.sequenced.push((member.id.clone(), behind.to_vec()));
            self.eject_evidence
                .push((member.id.clone(), line.to_string()));
            Ok(())
        }
        fn rebuild(&mut self, survivors: &[Member]) -> Result<Vec<Member>, String> {
            self.rebuilt
                .push(survivors.iter().map(|m| m.id.clone()).collect());
            self.rebuilt_tips
                .push(survivors.iter().map(|m| (m.id.clone(), m.tip.clone())).collect());
            Ok(if self.rebuilt_empty {
                vec![]
            } else {
                survivors.to_vec()
            })
        }
        fn fix_integration(&mut self, _: &[Member], _: &[String]) -> bool {
            self.fix_calls += 1;
            if self.can_fix {
                if let Some(f) = &self.fixed {
                    f.set(true);
                }
            }
            self.can_fix
        }
        fn base_moved(
            &mut self,
            members: &[Member],
        ) -> Result<Option<(String, Vec<Member>)>, String> {
            Ok(if self.moves.is_empty() {
                None
            } else {
                Some((self.moves.remove(0), members.to_vec()))
            })
        }
        fn judge(&mut self, suites: &[String], members: &[Id]) {
            self.judged.push((suites.to_vec(), members.to_vec()));
        }
        fn base_sha(&self) -> String {
            "b4se".into()
        }
        fn round_name(&self) -> String {
            "b-now".into()
        }
        fn repo_name(&self) -> String {
            "repo-x".into()
        }
        fn record_unnamed_red(&mut self, name: &str, failed: &[String], members: &[Member]) {
            self.unnamed = Some(UnnamedRed {
                filter: name.into(),
                failed: failed.to_vec(),
                batch: self.round_name(),
                members: members
                    .iter()
                    .map(|m| (m.id.clone(), m.tip.clone()))
                    .collect(),
            });
        }
        fn prior_unnamed_red(&self) -> Option<UnnamedRed> {
            self.unnamed.clone()
        }
        fn clear_unnamed_red(&mut self) {
            self.unnamed = None;
        }
        fn last_touching(&self, paths: &[String]) -> Option<String> {
            Some(format!("c0de fixes {}", paths.join(",")))
        }
        fn incident(&mut self, kind: &str, suites: &[String]) {
            self.incidents.push((kind.into(), suites.to_vec()));
        }
        fn adding(&self, suite: &str, members: &[Id]) -> Vec<Id> {
            let a = self.adds.get(suite).cloned().unwrap_or_default();
            members.iter().filter(|m| a.contains(m)).cloned().collect()
        }
        fn touching(&self, suite: &str, members: &[Id]) -> Vec<Id> {
            let t = self.touch.get(suite).cloned().unwrap_or_default();
            members.iter().filter(|m| t.contains(m)).cloned().collect()
        }
        fn disable_flips(&mut self, flips: &[(String, String)]) -> Result<(), String> {
            if let Some(line) = &self.refuse_disable {
                return Err(line.clone());
            }
            self.disabled.push(flips.iter().map(|(t, _)| t.clone()).collect());
            self.disabled_why.extend(flips.iter().cloned());
            Ok(())
        }
        fn flip_judgements(&self) -> Vec<Vec<String>> {
            self.disabled.clone()
        }
        fn record_flip_proof(&mut self, suite: &str, runs: &[ProofRun]) {
            self.proofs.push((suite.to_string(), runs.to_vec()));
        }
        fn lifted(&self) -> Vec<(String, Id)> {
            self.lifted.clone()
        }
        fn keep_lifted(
            &mut self,
            test: &str,
            owner: &Id,
            merged: &[String],
            base: &[String],
        ) -> Result<String, String> {
            if let Some(why) = &self.keep_refused {
                return Err(why.clone());
            }
            self.kept.push((
                test.to_string(),
                owner.clone(),
                merged.to_vec(),
                base.to_vec(),
            ));
            Ok(format!("sp-kept{}", self.kept.len()))
        }
        fn record(&mut self, iteration: u32, decision: &Decision) {
            self.recorded.push((iteration, decision.clone()));
        }
        fn eject_unmerged(&mut self, member: &Member, why: &str) -> Result<(), String> {
            self.unmerged.push((member.id.clone(), why.to_string()));
            self.eject(member, &[], true)
        }
        fn settle_merges(&mut self, _: &[Member]) -> Option<Result<Mended, String>> {
            if self.merge_menders.is_empty() {
                return None;
            }
            Some(Ok(Mended { next: self.merge_menders.remove(0), failures: vec![], unattributed: vec![], suites: vec![] }))
        }
        fn settle_mending(&mut self, d: &Decision, members: &[Member], serve: &mut dyn FnMut()) -> Option<Result<Mended, String>> {
            serve();
            if self.menders.is_empty() && !self.mender_failures.is_empty() {
                let failures = self.mender_failures.remove(0);
                let decided = crate::mender::decide(
                    "head",
                    members,
                    &BTreeMap::new(),
                    &failures,
                    &self.mender_prior,
                );
                self.mender_prior = decided.prior;
                return Some(Ok(Mended {
                    next: decided.next,
                    failures,
                    unattributed: decided.unattributed,
                    suites: d.owned_suites(),
                }));
            }
            if self.menders.is_empty() {
                return None;
            }
            Some(Ok(Mended {
                next: self.menders.remove(0),
                failures: vec![],
                unattributed: vec![],
                suites: d.owned_suites(),
            }))
        }
        fn returned_for_attribution(&self) -> Vec<crate::mender::Failure> {
            self.attributed_returns.clone()
        }
        fn mender_returns(&self) -> Vec<crate::mender::Failure> {
            let now = self.clock.as_ref().map_or(0, |c| c.get());
            self.returns
                .iter()
                .filter(|(at, _)| *at <= now)
                .map(|(_, f)| f.clone())
                .collect()
        }
    }

    fn said_flaky(suite: &str) -> crate::mender::Failure {
        crate::mender::Failure {
            suite: suite.into(),
            outcome: crate::mender::Outcome::Flaky,
            diagnosis: format!("{suite} races its own fixture"),
            members: vec![],
        }
    }

    fn corpus(n: usize) -> Vec<String> {
        (0..n).map(|i| format!("test-{i:02}.sh")).collect()
    }

    fn three() -> Vec<Member> {
        vec![member("m1"), member("m2"), member("m3")]
    }

    fn breaks(
        culprit: &'static str,
        suite: &'static str,
    ) -> impl Fn(&str, &BTreeSet<String>) -> bool {
        move |s, tree| s == suite && tree.contains(culprit)
    }

    fn stalling_fake(stall: Option<u64>) -> Fake {
        let mut f = Fake::new(|_, _| false);
        f.dur.insert("test-02.sh".into(), 100);
        f.dur.insert("test-03.sh".into(), 100);
        f.stalls_at = Some(20);
        f.stall = stall;
        f
    }

    #[test_id(teh5ape)]
    #[test]
    fn an_attribution_leg_with_no_progress_for_the_stall_bound_stops_and_names_what_it_waited_on() {
        let mut f = stalling_fake(Some(300));
        let mut ops = Ops::default();
        let budget = Budget {
            slots: 6,
            maxpar: 2,
        };
        let end = attribute_round(&mut f, &mut ops, &corpus(4), three(), budget).unwrap();
        let RoundEnd::Stalled(why) = end else {
            panic!("{end:?}")
        };
        assert!(
            why.contains("test-02.sh") && why.contains("test-03.sh"),
            "{why}"
        );
        assert!(!why.contains("test-00.sh"), "{why}");
        assert!(f.t <= 20 + 300 + 1, "ended at t={}", f.t);
        assert_eq!(f.stopped, 1);
        assert_eq!(
            ops.incidents,
            vec![(
                "attribution-stalled".to_string(),
                vec!["test-02.sh".to_string(), "test-03.sh".to_string()]
            )]
        );
    }

    #[test_id(t57a9le)]
    #[test]
    fn a_run_whose_results_keep_coming_inside_the_stall_bound_is_not_stalled() {
        let mut f = Fake::new(|_, _| false);
        f.maxpar = 1;
        for i in 0..5 {
            f.dur.insert(format!("test-{i:02}.sh"), 100);
        }
        f.stall = Some(150);
        let mut ops = Ops::default();
        let budget = Budget {
            slots: 6,
            maxpar: 1,
        };
        let end = attribute_round(&mut f, &mut ops, &corpus(5), three(), budget).unwrap();
        assert!(matches!(end, RoundEnd::Land { .. }), "{end:?}");
        assert!(f.t > 150, "the run outlasted the bound: t={}", f.t);
        assert!(ops.incidents.is_empty());
    }

    #[test_id(t84oehg)]
    #[test]
    fn flip_proof_jobs_that_stall_are_unproven_within_the_stall_bound() {
        let mut f = stalling_fake(Some(300));
        f.stalls_at = Some(0);
        let mut ops = Ops::default();
        let members = three();
        let budget = Budget {
            slots: 6,
            maxpar: 2,
        };
        let flaky = vec!["test-00.sh".to_string()];
        let Err(e) = remove_flips(&mut f, &mut ops, &flaky, &members, budget) else {
            panic!("proved")
        };
        assert_eq!(e.reds, vec!["test-00.sh".to_string()]);
        assert!(!e.member_owns);
        assert!(f.t <= 301, "gave up at t={}", f.t);
    }

    #[test_id(t25c6xu)]
    #[test]
    fn an_unbounded_runner_waits_as_before() {
        let mut f = stalling_fake(None);
        f.stalls_at = Some(20_000);
        let mut ops = Ops::default();
        let budget = Budget {
            slots: 6,
            maxpar: 2,
        };
        let end = attribute_round(&mut f, &mut ops, &corpus(4), three(), budget).unwrap();
        assert!(matches!(end, RoundEnd::Land { .. }), "{end:?}");
    }

    #[test_id(tu7qfir)]
    #[test]
    fn attribution_starts_on_the_first_streamed_red_and_settles_before_the_corpus_ends() {
        let mut f = Fake::new(breaks("m2", "test-00.sh"));
        f.maxpar = 4;
        f.dur.insert("test-00.sh".into(), 2);
        let budget = Budget {
            slots: 6,
            maxpar: 4,
        };
        let mut ops = Ops::default();
        let end = attribute_round(&mut f, &mut ops, &corpus(40), three(), budget).unwrap();
        let main_end = f.main_ended.unwrap();
        let first = f.first_launch.unwrap();
        assert!(
            first <= 3,
            "first rerun at t={first}, the red landed at t=2"
        );
        assert!(
            first < main_end,
            "attribution began before the corpus ended ({first} < {main_end})"
        );
        let rec = &ops.recorded[0].1.records[0];
        assert!(
            rec.settled_before_main_end,
            "{rec:?} vs corpus end {main_end}"
        );
        assert_eq!(
            ops.ejected,
            vec![("m2".to_string(), vec!["test-00.sh".to_string()])]
        );
        assert!(
            matches!(end, RoundEnd::Land { ref members, .. } if members.iter().map(|m| m.id.as_str()).collect::<Vec<_>>() == ["m1", "m3"])
        );
    }

    #[test_id(tnud4yl)]
    #[test]
    fn a_red_that_also_fails_on_the_base_ejects_no_one() {
        let mut f = Fake::new(|s, _| s == "test-00.sh");
        f.maxpar = 4;
        f.dur.insert("test-00.sh".into(), 2);
        let mut ops = Ops::default();
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(40),
            three(),
            Budget {
                slots: 6,
                maxpar: 4,
            },
        )
        .unwrap();
        assert_eq!(f.stopped, 0);
        assert!(ops.ejected.is_empty());
        assert_eq!(
            ops.incidents,
            vec![("base".to_string(), vec!["test-00.sh".to_string()])]
        );
        assert!(matches!(end, RoundEnd::Land { ref members, .. } if members.len() == 3));
    }

    fn adds(suite: &str, who: &[&str]) -> BTreeMap<String, Vec<String>> {
        BTreeMap::from([(
            suite.to_string(),
            who.iter().map(|w| w.to_string()).collect(),
        )])
    }

    // covers: UC-landing-merge-queue-48
    #[test_id(tv7g9wh)]
    #[test]
    fn a_red_suite_only_one_member_adds_ejects_that_member_and_is_never_run_without_it() {
        let mut f = Fake::new(breaks("m1", "test-01.sh"));
        let mut ops = Ops {
            adds: adds("test-01.sh", &["m1"]),
            ..Ops::default()
        };
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(4),
            vec![member("m1"), member("m2")],
            Budget {
                slots: 6,
                maxpar: 4,
            },
        )
        .unwrap();
        assert_eq!(
            ops.ejected,
            vec![("m1".to_string(), vec!["test-01.sh".to_string()])]
        );
        assert!(
            f.jobs
                .iter()
                .all(|(j, _, _)| j.suite != "test-01.sh" || j.removal.is_empty()),
            "a rerun lacked the adder: {:?}",
            f.jobs.iter().map(|(j, _, _)| j).collect::<Vec<_>>()
        );
        assert!(
            f.main_kind
                .iter()
                .skip(1)
                .all(|(_, s)| !s.contains(&"test-01.sh".to_string())),
            "{:?}",
            f.main_kind
        );
        assert!(ops.incidents.is_empty() && ops.judged.is_empty());
        assert!(
            matches!(end, RoundEnd::Land { ref members, .. } if members.iter().map(|m| m.id.as_str()).collect::<Vec<_>>() == ["m2"]),
            "{end:?}"
        );
    }

    #[test_id(toiarsr)]
    #[test]
    fn a_three_member_round_whose_only_red_suite_member_b_adds_ejects_b_with_no_subset_run_and_no_pause(
    ) {
        let mut f = Fake::new(breaks("m2", "test-01.sh"));
        f.added_by = adds("test-01.sh", &["m2"]);
        let mut ops = Ops {
            adds: adds("test-01.sh", &["m2"]),
            ..Ops::default()
        };
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(4),
            three(),
            Budget {
                slots: 6,
                maxpar: 4,
            },
        )
        .unwrap();
        assert_eq!(
            ops.ejected,
            vec![("m2".to_string(), vec!["test-01.sh".to_string()])]
        );
        assert!(
            f.jobs.is_empty(),
            "no probe runs: {:?}",
            f.jobs.iter().map(|(j, _, _)| j).collect::<Vec<_>>()
        );
        assert!(ops.incidents.is_empty() && ops.judged.is_empty());
        assert!(
            matches!(end, RoundEnd::Land { ref members, .. } if members.len() == 2),
            "{end:?}"
        );
    }

    #[test_id(tpxyb7h)]
    #[test]
    fn a_member_that_leaves_for_a_lint_red_takes_the_suite_it_adds_out_of_the_next_corpus() {
        let mut f = Fake::new(|_, _| false);
        f.added_by = adds("test-01.sh", &["m2"]);
        f.filter = Some(lint_naming("m2"));
        let mut ops = Ops {
            mender_says: BTreeMap::from([("spira-lint".to_string(), returns(&["m2"], "m2's line"))]),
            adds: adds("test-01.sh", &["m2"]),
            ..Ops::default()
        };
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(3),
            three(),
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        assert!(
            matches!(end, RoundEnd::Land { ref members, .. } if members.len() == 2),
            "{end:?}"
        );
        assert!(
            f.main_kind[1].1.iter().all(|s| s != "test-01.sh"),
            "{:?}",
            f.main_kind
        );
    }

    #[test_id(tn709ol)]
    #[test]
    fn a_member_that_leaves_for_a_build_red_takes_the_suite_it_adds_out_of_the_next_corpus() {
        let mut f = Fake::new(|_, _| false);
        f.added_by = adds("test-01.sh", &["m2"]);
        f.compiler = Some(broken_by(&["m2"]));
        let mut ops = Ops {
            mender_says: BTreeMap::from([(WORKSPACE_BUILD.to_string(), returns(&["m2"], "m2 omits the field"))]),
            adds: adds("test-01.sh", &["m2"]),
            diffs: vec![
                md("m1", "doc/x.md", "+p\n"),
                md("m2", "lc/src/callers.rs", "+x\n"),
                md("m3", "doc/y.md", "+q\n"),
            ],
            ..Ops::default()
        };
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(3),
            three(),
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        assert!(
            matches!(end, RoundEnd::Land { ref members, .. } if members.len() == 2),
            "{end:?}"
        );
    }

    #[test_id(tbmk931)]
    #[test]
    fn a_red_suite_no_member_adds_is_still_attributed_by_rerun_after_an_adder_is_ejected() {
        let mut f = Fake::new(|s, tree| {
            (s == "test-01.sh" && tree.iter().any(|m| m == "m1"))
                || (s == "test-02.sh" && tree.iter().any(|m| m == "m2"))
        });
        let mut ops = Ops {
            adds: adds("test-01.sh", &["m1"]),
            ..Ops::default()
        };
        attribute_round(
            &mut f,
            &mut ops,
            &corpus(4),
            three(),
            Budget {
                slots: 6,
                maxpar: 4,
            },
        )
        .unwrap();
        let ejected: Vec<&str> = ops.ejected.iter().map(|(m, _)| m.as_str()).collect();
        assert_eq!(ejected, ["m1", "m2"], "{:?}", ops.ejected);
    }

    #[test_id(tjxi2t0)]
    #[test]
    fn a_stacked_dependent_carrying_the_added_suite_does_not_share_the_blame_with_its_prerequisite()
    {
        let mut f = Fake::new(breaks("m1", "test-01.sh"));
        let mut dep = member("m2");
        dep.stack.insert("m1".into(), "m1-tip".into());
        let mut ops = Ops {
            adds: adds("test-01.sh", &["m1", "m2"]),
            ..Ops::default()
        };
        attribute_round(
            &mut f,
            &mut ops,
            &corpus(4),
            vec![member("m1"), dep],
            Budget {
                slots: 6,
                maxpar: 4,
            },
        )
        .unwrap();
        assert_eq!(
            ops.ejected.first(),
            Some(&("m1".to_string(), vec!["test-01.sh".to_string()])),
            "{:?}",
            ops.ejected
        );
        assert!(
            f.jobs
                .iter()
                .all(|(j, _, _)| j.suite != "test-01.sh" || j.removal.is_empty()),
            "a rerun lacked the adder"
        );
    }

    #[test_id(ttapzmh)]
    #[test]
    fn a_red_suite_two_members_add_is_bisected_between_those_two_only() {
        let mut f = Fake::new(breaks("m2", "test-01.sh"));
        let mut ops = Ops {
            adds: adds("test-01.sh", &["m1", "m2"]),
            ..Ops::default()
        };
        attribute_round(
            &mut f,
            &mut ops,
            &corpus(4),
            three(),
            Budget {
                slots: 6,
                maxpar: 4,
            },
        )
        .unwrap();
        assert_eq!(
            ops.ejected,
            vec![("m2".to_string(), vec!["test-01.sh".to_string()])]
        );
        let removals: Vec<Vec<String>> = f
            .jobs
            .iter()
            .filter(|(j, _, _)| j.suite == "test-01.sh")
            .map(|(j, _, _)| j.removal.clone())
            .collect();
        assert!(
            removals
                .iter()
                .all(|r| r.len() < 2 && !r.contains(&"m3".to_string())),
            "{removals:?}"
        );
    }

        #[test_id(t5tp82q)]
        #[test]
    fn a_red_whose_attribution_reruns_faulted_is_charged_to_no_member_though_one_diff_touches_the_suite() {
        let mut f = Fake::new(breaks("m2", "test-01.sh"));
        f.refuses_removals = true;
        let mut ops = Ops {
            touch: BTreeMap::from([("test-01.sh".to_string(), vec!["m2".to_string()])]),
            ..Ops::default()
        };
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(4),
            vec![member("m1"), member("m2")],
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        assert!(matches!(&end, RoundEnd::Faulted(why) if why.contains("test-01.sh")), "{end:?}");
        assert!(ops.ejected.is_empty() && ops.judged.is_empty(), "{:?}", ops.ejected);
    }

    #[test_id(tyr6zea)]
    #[test]
    fn a_two_member_round_with_one_red_member_ejects_it_and_certifies_the_other() {
        let mut f = Fake::new(breaks("m2", "test-01.sh"));
        let mut ops = Ops::default();
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(4),
            vec![member("m1"), member("m2")],
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        assert_eq!(
            ops.ejected,
            vec![("m2".to_string(), vec!["test-01.sh".to_string()])]
        );
        assert!(
            matches!(end, RoundEnd::Land { ref members, .. } if members.iter().map(|m| m.id.as_str()).collect::<Vec<_>>() == ["m1"]),
            "{end:?}"
        );
    }

    #[test_id(tfxsw4y)]
    #[test]
    fn a_named_two_suite_list_out_of_a_43_suite_tree_ejects_the_member_red_on_both_and_lands_the_other(
    ) {
        let two: Vec<String> = corpus(43).into_iter().take(2).collect();
        let named = two.clone();
        let mut f = Fake::new(move |s, tree| named.iter().any(|n| n == s) && tree.contains("m2"));
        let mut ops = Ops::default();
        let end = attribute_round(
            &mut f,
            &mut ops,
            &two,
            vec![member("m1"), member("m2")],
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        assert_eq!(ops.ejected.len(), 1, "{:?}", ops.ejected);
        assert_eq!(ops.ejected[0].0, "m2");
        assert!(
            matches!(end, RoundEnd::Land { ref members, .. } if members.iter().map(|m| m.id.as_str()).collect::<Vec<_>>() == ["m1"]),
            "{end:?}"
        );
    }

    #[test_id(t25qxg6)]
    #[test]
    fn a_red_whose_attribution_reruns_faulted_is_a_fault_when_two_members_touch_the_suite() {
        let mut f = Fake::new(breaks("m2", "test-01.sh"));
        f.refuses_removals = true;
        let touch = vec!["m1".to_string(), "m2".to_string()];
        let mut ops = Ops {
            touch: BTreeMap::from([("test-01.sh".to_string(), touch)]),
            ..Ops::default()
        };
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(4),
            vec![member("m1"), member("m2")],
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        assert!(
            matches!(&end, RoundEnd::Faulted(why) if why.starts_with("attribution faulted") && why.contains("test-01.sh")),
            "{end:?}"
        );
        assert!(ops.ejected.is_empty() && ops.judged.is_empty());
    }

    #[test_id(t9nf2m3)]
    #[test]
    fn a_one_member_round_whose_attribution_reruns_faulted_charges_nobody() {
        let mut f = Fake::new(breaks("m1", "test-01.sh"));
        f.refuses_removals = true;
        let mut ops = Ops::default();
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(4),
            vec![member("m1")],
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        assert!(matches!(end, RoundEnd::Faulted(_)), "{end:?}");
        assert!(ops.ejected.is_empty() && ops.judged.is_empty());
    }

    #[test_id(tquzt57)]
    #[test]
    fn a_red_no_single_member_owns_ejects_no_one() {
        let mut f = Fake::new(|s, tree| s == "test-00.sh" && tree.len() >= 2);
        f.maxpar = 4;
        f.dur.insert("test-00.sh".into(), 2);
        let mut ops = Ops::default();
        attribute_round(
            &mut f,
            &mut ops,
            &corpus(40),
            three(),
            Budget {
                slots: 6,
                maxpar: 4,
            },
        )
        .unwrap();
        assert_eq!(f.stopped, 0);
        assert!(ops.ejected.is_empty());
        assert_eq!(
            ops.judged.len(),
            1,
            "an unattributed red goes to the judge, not to an eject"
        );
    }

    #[test_id(t1crind)]
    #[test]
    fn a_red_no_rerun_attributes_is_run_on_the_base_and_each_member_alone_and_every_red_member_is_ejected(
    ) {
        let mut f =
            Fake::new(|s, tree| s == "test-00.sh" && (tree.contains("m2") || tree.contains("m3")));
        f.maxpar = 4;
        f.runs_alone = true;
        let mut ops = Ops::default();
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(4),
            three(),
            Budget {
                slots: 6,
                maxpar: 4,
            },
        )
        .unwrap();
        let ejected: Vec<&str> = ops.ejected.iter().map(|(m, _)| m.as_str()).collect();
        assert_eq!(ejected, ["m2", "m3"], "{:?}", ops.eject_evidence);
        assert!(
            ops.eject_evidence
                .iter()
                .all(|(_, l)| l.contains("base green, m1 green, m2 red, m3 red")),
            "{:?}",
            ops.eject_evidence
        );
        assert!(
            matches!(end, RoundEnd::Land { ref members, .. } if members.len() == 1 && members[0].id == "m1"),
            "{end:?}"
        );
        assert!(
            f.alone.contains(&("test-00.sh".to_string(), vec![])),
            "the base was run: {:?}",
            f.alone
        );
        assert!(ops.judged.is_empty());
    }

    #[test_id(tga2uxq)]
    #[test]
    fn a_red_every_member_is_green_alone_for_is_judged_with_the_per_member_verdicts_in_the_reason()
    {
        let mut f = Fake::new(|s, tree| s == "test-00.sh" && tree.len() >= 2);
        f.maxpar = 4;
        f.runs_alone = true;
        let mut ops = Ops::default();
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(4),
            three(),
            Budget {
                slots: 6,
                maxpar: 4,
            },
        )
        .unwrap();
        assert!(
            ops.ejected.is_empty() && ops.judged.len() == 1,
            "{:?}",
            ops.ejected
        );
        assert!(
            matches!(&end, RoundEnd::Blocked(why) if why.contains("run alone: test-00.sh: base green, m1 green, m2 green, m3 green")),
            "{end:?}"
        );
    }

    fn base_red_filter_round(failed: &str) -> (RoundEnd, Ops) {
        let mut f = Fake::new(|_, _| false);
        f.runs_alone = true;
        let failed = failed.to_string();
        f.filter = Some(Box::new(move |_| {
            Some(FilterRed {
                harness: vec![],
                name: "spira-lint".into(),
                named: vec![],
                failed: vec![failed.clone()],
                ..Default::default()
            })
        }));
        let mut ops = Ops::default();
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(3),
            three(),
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        (end, ops)
    }

    #[test_id(tqwz4xp)]
    #[test]
    fn a_filter_red_the_base_fails_only_on_a_wider_run_than_the_failing_tests_is_unattributed_not_base_red(
    ) {
        let (end, ops) = base_red_filter_round("FAIL test:nowhere x::y");
        assert!(
            ops.incidents.iter().all(|(k, _)| k != "base"),
            "{:?}",
            ops.incidents
        );
        assert!(
            matches!(&end, RoundEnd::Blocked(why) if why.contains("wider run than the failing tests")),
            "{end:?}"
        );
    }

    #[test_id(t6qve5b)]
    #[test]
    fn a_filter_red_naming_its_exact_test_whose_base_is_red_still_ends_base_red() {
        let (end, ops) = base_red_filter_round("FAIL spira-lc::bin/spira-lc a::b");
        assert_eq!(ops.incidents.first().map(|(k, _)| k.as_str()), Some("base"));
        assert!(matches!(end, RoundEnd::BaseRed { .. }), "{end:?}");
    }

    #[test_id(tcrj0lo)]
    #[test]
    fn a_filter_red_naming_no_member_whose_base_is_red_is_filed_as_the_base() {
        let mut f = Fake::new(|_, _| false);
        f.runs_alone = true;
        f.filter = Some(Box::new(|_| {
            Some(FilterRed {
                harness: vec![],
                name: "spira-lint".into(),
                named: vec![],
                failed: vec!["FAIL spira-lc::bin/spira-lc a::b".into()],
                ..Default::default()
            })
        }));
        let mut ops = Ops::default();
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(3),
            three(),
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        assert_eq!(
            ops.incidents.first().map(|(k, _)| k.as_str()),
            Some("base"),
            "{:?}",
            ops.incidents
        );
        assert!(ops.ejected.is_empty());
        assert!(matches!(end, RoundEnd::BaseRed { .. }), "{end:?}");
    }

    #[test_id(tc59tkv)]
    #[test]
    fn a_sole_owner_found_after_the_corpus_ended_is_ejected_and_only_its_suites_are_verified() {
        let mut f = Fake::new(breaks("m2", "test-03.sh"));
        f.maxpar = 4;
        f.dur.insert("test-03.sh".into(), 1);
        let mut ops = Ops::default();
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(4),
            three(),
            Budget {
                slots: 6,
                maxpar: 4,
            },
        )
        .unwrap();
        assert_eq!(f.stopped, 0);
        assert_eq!(
            ops.ejected,
            vec![("m2".to_string(), vec!["test-03.sh".to_string()])]
        );
        assert_eq!(
            f.main_kind[1],
            (MainKind::Verify, vec!["test-03.sh".into()])
        );
        assert!(matches!(end, RoundEnd::Land { .. }));
    }

    #[test_id(tqm0ukn)]
    #[test]
    fn a_pass_red_only_on_suites_is_attributed_by_verifying_those_suites_alone() {
        let mut f = Fake::new(breaks("m2", "test-03.sh"));
        f.maxpar = 4;
        f.needs_runner = true;
        f.prior_suites = vec!["test-03.sh".into(), "not-in-the-corpus.sh".into()];
        let mut ops = Ops::default();
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(4),
            three(),
            Budget {
                slots: 6,
                maxpar: 4,
            },
        )
        .unwrap();
        assert!(
            f.main_kind.iter().all(|(k, _)| *k != MainKind::Corpus),
            "{:?}",
            f.main_kind
        );
        assert!(
            f.main_kind
                .iter()
                .all(|(_, s)| !s.contains(&"not-in-the-corpus.sh".to_string())),
            "{:?}",
            f.main_kind
        );
        assert_eq!(
            ops.ejected,
            vec![("m2".to_string(), vec!["test-03.sh".to_string()])]
        );
        assert!(matches!(end, RoundEnd::Land { .. }));
    }

    #[test_id(teqzu5e)]
    #[test]
    fn the_slot_budget_holds_at_every_tick_and_the_corpus_is_never_starved() {
        let mut f = Fake::new(|s, tree| {
            (s == "test-03.sh" && tree.contains("m1")) || (s == "test-07.sh" && tree.contains("m3"))
        });
        f.maxpar = 3;
        f.job_secs = 7;
        let budget = Budget {
            slots: 5,
            maxpar: 3,
        };
        let mut ops = Ops::default();
        attribute_round(&mut f, &mut ops, &corpus(30), three(), budget).unwrap();
        for (t, c, j) in &f.use_log {
            assert!(c + j <= 5, "t={t}: corpus {c} + attribution {j} > 5 slots");
        }
        // The corpus ran maxpar-wide for as long as it had that many suites left: its schedule
        // was fixed at start and attribution never delayed a corpus result.
        let corpus_first_run = &f.main_kind[0];
        assert_eq!(corpus_first_run.1.len(), 30);
        assert!(
            f.use_log.iter().any(|(_, _, j)| *j == 2),
            "the two spare slots were used"
        );
    }

    #[test_id(tfknlno)]
    #[test]
    fn a_flip_is_proven_green_alone_and_deleted_from_the_round_never_landed() {
        let mut f = Fake::new(|_, _| false);
        f.flaky.insert("test-04.sh".into());
        let mut ops = Ops {
            mender_failures: vec![vec![said_flaky("test-04.sh")]],
            ..Ops::default()
        };
        ops.touch.insert("test-04.sh".into(), vec!["m2".into()]);
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(6),
            three(),
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        assert!(matches!(end, RoundEnd::Land { ref members, .. } if members.len() == 3));
        assert_eq!(ops.disabled, vec![vec!["suite:test-04.sh".to_string()]]);
        let proofs: Vec<_> = f
            .jobs
            .iter()
            .filter(|(j, _, _)| j.id >= FLIP_JOB_BASE)
            .map(|(j, _, _)| j.removal.clone())
            .collect();
        assert_eq!(
            proofs.len(),
            4,
            "two alone, the base, one touching member: {proofs:?}"
        );
        assert!(
            proofs.contains(&vec!["m1".to_string(), "m3".to_string()]),
            "the touching member alone: {proofs:?}"
        );
        assert!(
            proofs.contains(&vec!["m1".to_string(), "m2".to_string(), "m3".to_string()]),
            "the base alone: {proofs:?}"
        );
    }

    #[test_id(th4ciq7)]
    #[test]
    fn a_flip_that_flips_again_in_one_proof_run_is_still_a_flip_and_does_not_block_the_round() {
        let mut f = Fake::new(|_, _| false);
        f.flaky.insert("test-04.sh".into());
        f.flips_again.insert("test-04.sh".into());
        let mut ops = Ops {
            mender_failures: vec![vec![said_flaky("test-04.sh")]],
            ..Ops::default()
        };
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(6),
            three(),
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        assert!(
            matches!(end, RoundEnd::Land { ref members, .. } if members.len() == 3),
            "{end:?}"
        );
        assert_eq!(ops.disabled, vec![vec!["suite:test-04.sh".to_string()]]);
        assert!(ops.incidents.is_empty(), "{:?}", ops.incidents);
    }

    fn flipping_suite() -> (Fake, Ops) {
        let mut f = Fake::new(|_, _| false);
        f.flaky.insert("test-04.sh".into());
        let mut ops = Ops::default();
        ops.touch.insert("test-04.sh".into(), vec!["m2".into()]);
        (f, ops)
    }

    fn attribute_flip(f: &mut Fake, ops: &mut Ops, members: Vec<Member>) -> RoundEnd {
        attribute_round(f, ops, &corpus(6), members, Budget { slots: 6, maxpar: 2 }).unwrap()
    }

    #[test_id(toz6bha)]
    #[test]
    fn a_suite_green_on_every_proof_run_is_not_disabled_when_no_mender_answers() {
        let (mut f, mut ops) = flipping_suite();
        let end = attribute_flip(&mut f, &mut ops, three());
        assert!(ops.disabled.is_empty(), "{:?}", ops.disabled);
        assert!(matches!(end, RoundEnd::Blocked(ref why) if why.contains("test-04.sh")), "{end:?}");
        assert_eq!(f.jobs.iter().filter(|(j, _, _)| j.id >= FLIP_JOB_BASE).count(), 4, "the proof still runs");
    }

    #[test_id(ty4c6fg)]
    #[test]
    fn a_lone_member_whose_suite_flipped_with_no_mender_answer_is_ejected_for_it() {
        let (mut f, mut ops) = flipping_suite();
        let end = attribute_flip(&mut f, &mut ops, vec![member("m2")]);
        assert!(ops.disabled.is_empty());
        assert_eq!(ops.ejected, vec![("m2".to_string(), vec!["test-04.sh".to_string()])]);
        assert!(matches!(end, RoundEnd::Emptied(_)), "{end:?}");
    }

    #[test_id(t3qy1ic)]
    #[test]
    fn a_suite_the_mender_answers_flaky_is_disabled_with_its_diagnosis_and_the_round_lands() {
        let (mut f, mut ops) = flipping_suite();
        ops.mender_failures = vec![vec![said_flaky("test-04.sh")]];
        let end = attribute_flip(&mut f, &mut ops, three());
        assert_eq!(ops.disabled, vec![vec!["suite:test-04.sh".to_string()]]);
        assert_eq!(ops.disabled_why, vec![("suite:test-04.sh".to_string(), "test-04.sh races its own fixture".to_string())]);
        assert_eq!(land_ids(end), vec!["m1", "m2", "m3"]);
    }

    #[test_id(tzyo47t)]
    #[test]
    fn a_suite_the_mender_returns_a_member_for_ejects_it_with_the_diagnosis_and_disables_nothing() {
        let (mut f, mut ops) = flipping_suite();
        ops.mender_failures = vec![vec![crate::mender::Failure {
            suite: "test-04.sh".into(),
            outcome: crate::mender::Outcome::Returned,
            diagnosis: "m2 adds the race".into(),
            members: vec!["m2".into()],
        }]];
        let end = attribute_flip(&mut f, &mut ops, three());
        assert!(ops.disabled.is_empty(), "{:?}", ops.disabled);
        assert_eq!(land_ids(end), vec!["m1", "m3"]);
        assert_eq!(ops.ejected, vec![("m2".to_string(), vec!["test-04.sh".to_string()])]);
        assert!(ops.returned.iter().any(|(id, why)| id == "m2" && why.contains("m2 adds the race")), "{:?}", ops.returned);
    }

    #[test_id(tnm42g7)]
    #[test]
    fn a_suite_the_mender_is_unsure_of_blocks_the_round_and_disables_nothing() {
        let (mut f, mut ops) = flipping_suite();
        let mut said = said_flaky("test-04.sh");
        said.outcome = crate::mender::Outcome::Unsure;
        ops.mender_failures = vec![vec![said]];
        let end = attribute_flip(&mut f, &mut ops, three());
        assert!(ops.disabled.is_empty());
        assert!(matches!(end, RoundEnd::Blocked(ref why) if why.contains("test-04.sh")), "{end:?}");
    }

    #[test_id(tct3abz)]
    #[test]
    fn every_proof_run_is_left_for_the_mender_with_its_removal_set_and_result() {
        let (mut f, mut ops) = flipping_suite();
        ops.mender_failures = vec![vec![said_flaky("test-04.sh")]];
        attribute_flip(&mut f, &mut ops, three());
        let [(suite, runs)] = &ops.proofs[..] else { panic!("{:?}", ops.proofs) };
        assert_eq!(suite, "test-04.sh");
        let mut got: Vec<(Vec<String>, String)> = runs.iter().map(|r| (r.removal.clone(), r.result.clone())).collect();
        got.sort();
        let ids = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            got,
            vec![
                (ids(&[]), "green".to_string()),
                (ids(&[]), "green".to_string()),
                (ids(&["m1", "m2", "m3"]), "green".to_string()),
                (ids(&["m1", "m3"]), "green".to_string()),
            ]
        );
    }

    #[test_id(twlli2z)]
    #[test]
    fn a_round_whose_every_member_is_ejected_ends_emptied_not_blocked() {
        let mut f = Fake::new(breaks("m1", "test-01.sh"));
        let mut ops = Ops::default();
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(4),
            vec![member("m1")],
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        assert_eq!(end, RoundEnd::Emptied("round emptied by ejection".into()));
        assert_eq!(ops.ejected.len(), 1);
    }

    const RERUNS_GREEN: i32 = 6;

    #[test_id(tul0pnv)]
    #[test]
    fn a_one_member_round_red_on_a_suite_that_reproduces_ejects_the_member_and_never_blocks() {
        let calls = std::cell::Cell::new(0);
        let mut f = Fake::new(move |s, tree| {
            calls.set(calls.get() + 1);
            s == "test-04.sh" && tree.contains("m1") && calls.get() > RERUNS_GREEN
        });
        f.flaky.insert("test-04.sh".into());
        let mut ops = Ops::default();
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(6),
            vec![member("m1")],
            Budget {
                slots: 1,
                maxpar: 1,
            },
        )
        .unwrap();
        assert_eq!(
            end,
            RoundEnd::Emptied("round emptied by ejection".into()),
            "{end:?}"
        );
        assert_eq!(
            ops.ejected,
            vec![("m1".to_string(), vec!["test-04.sh".to_string()])]
        );
        assert!(ops.disabled.is_empty());
        assert!(ops.incidents.is_empty(), "{:?}", ops.incidents);
    }

    #[test_id(tf77jv8)]
    #[test]
    fn a_one_member_round_red_in_a_prior_filter_runs_one_control_then_ejects_its_member() {
        let red = FilterRed {
            harness: vec![],
            name: "integration-tests".into(),
            named: vec![],
            failed: vec!["FAIL dir:testenv t".into()],
            ..Default::default()
        };
        let mut f = Fake::new(|_, _| false);
        f.bisects = true;
        f.filter = Some(Box::new({
            let red = red.clone();
            move |_| Some(red.clone())
        }));
        f.prior = Some(red);
        let mut ops = Ops::default();
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(4),
            vec![member("m1")],
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        assert!(matches!(end, RoundEnd::Emptied(_)), "{end:?}");
        assert_eq!(
            ops.ejected,
            vec![("m1".to_string(), vec!["integration-tests".to_string()])]
        );
        assert!(
            f.scoped.len() == 1 && f.main_kind.is_empty(),
            "{:?} {:?}",
            f.scoped,
            f.main_kind
        );
        assert!(
            ops.eject_evidence.iter().any(|(id, line)| id == "m1"
                && line.contains("FAIL dir:testenv t")
                && line.contains("red again on a rerun")),
            "{:?}",
            ops.eject_evidence
        );
    }

    fn fence_only_round(refusal: Option<&str>) -> (Fake, Ops) {
        let mut f = Fake::new(|_, _| false);
        let red = FilterRed {
            harness: vec![],
            name: "fence-round-image-preflight".into(),
            named: vec![],
            failed: vec![],
            ..Default::default()
        };
        f.bisects = true;
        f.filter = Some(Box::new({
            let red = red.clone();
            move |_| Some(red.clone())
        }));
        f.prior = Some(red);
        let ops = Ops {
            refuse_eject: refusal.map(String::from),
            ..Ops::default()
        };
        (f, ops)
    }

    #[test_id(txot9x4)]
    #[test]
    fn a_fence_red_ejects_the_sole_member_under_the_fence_name_without_a_pass() {
        let (mut f, mut ops) = fence_only_round(None);
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(4),
            vec![member("m1")],
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        assert!(matches!(end, RoundEnd::Emptied(_)), "{end:?}");
        assert_eq!(
            ops.ejected,
            vec![(
                "m1".to_string(),
                vec!["fence-round-image-preflight".to_string()]
            )]
        );
        assert!(f.main_kind.is_empty(), "{:?}", f.main_kind);
    }

    #[test_id(t818ner)]
    #[test]
    fn a_refused_eject_blocks_the_round_with_the_refusal_and_starts_no_pass() {
        let (mut f, mut ops) =
            fence_only_round(Some("eject of m1 from b refused: --suites names gate"));
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(4),
            vec![member("m1")],
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        match end {
            RoundEnd::Blocked(why) => {
                assert!(why.contains("refused: --suites names gate"), "{why}")
            }
            other => panic!("{other:?}"),
        }
        assert!(f.main_kind.is_empty(), "{:?}", f.main_kind);
    }

    fn reds3() -> Vec<String> {
        vec![
            "test-00.sh".into(),
            "test-01.sh".into(),
            "test-02.sh".into(),
        ]
    }

    fn touching_ops(pairs: &[(&str, &[&str])]) -> Ops {
        let mut ops = Ops::default();
        for (suite, ids) in pairs {
            ops.touch.insert(
                suite.to_string(),
                ids.iter().map(|i| i.to_string()).collect(),
            );
        }
        ops
    }

        #[test_id(tp90lfp)]
        #[test]
    fn a_confirmed_red_whose_suites_only_one_member_touches_ejects_nobody_when_no_run_without_it_is_green()
    {
        let mut f = Fake::new(|_, _| false);
        f.confirmed = true;
        f.runs_alone = true;
        f.prior_suites = reds3();
        let mut ops = touching_ops(&[
            ("test-00.sh", &["m1"]),
            ("test-01.sh", &["m1"]),
            ("test-02.sh", &["m1"]),
        ]);
        ops.menders = vec![crate::mender::Next::Stop {
            page: String::new(),
        }];
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(4),
            vec![member("m1"), member("m2")],
            budget6(),
        )
        .unwrap();
        assert!(ops.ejected.is_empty(), "{:?}", ops.ejected);
        assert!(matches!(&end, RoundEnd::Blocked(_)), "{end:?}");
        assert!(ops.judged.len() == 1, "{:?}", ops.judged);
    }

    fn resolved_ops(red_text: &str) -> Ops {
        let mut ops = touching_ops(&[
            ("test-00.sh", &["m1"]),
            ("test-01.sh", &["m1"]),
            ("test-02.sh", &["m1"]),
        ]);
        ops.resolutions.insert(
            "m1".into(),
            pathattr::ResolutionPaths {
                sha: "res1".into(),
                onto_label: "main".into(),
                paths: vec!["a/src/merged.rs".into()],
            },
        );
        ops.member_own
            .insert("m1".into(), vec!["a/src/own.rs".into()]);
        ops.red_text = red_text.into();
        ops
    }

    fn round_of_resolved(ops: &mut Ops) {
        let mut f = Fake::new(|_, _| false);
        f.confirmed = true;
        f.runs_alone = true;
        f.prior_suites = reds3();
        attribute_round(
            &mut f,
            ops,
            &corpus(4),
            vec![member("m1")],
            budget6(),
        )
        .unwrap();
    }

    #[test_id(tg3z4ln)]
    #[test]
    fn a_red_in_a_file_only_the_resolution_wrote_sends_the_member_back_uncharged() {
        let mut ops = resolved_ops("FAIL a/src/merged.rs:9 assertion failed");
        round_of_resolved(&mut ops);
        assert_eq!(
            ops.resolved,
            vec![("m1".to_string(), pathattr::Fault::Resolution)]
        );
        assert_eq!(ops.owner_flags, vec![("m1".to_string(), false)]);
    }

    #[test_id(tobqgqk)]
    #[test]
    fn a_red_in_the_members_own_commits_is_ejected_as_its_own_red_naming_the_resolution() {
        let mut ops = resolved_ops("FAIL a/src/own.rs:9 assertion failed");
        round_of_resolved(&mut ops);
        assert_eq!(
            ops.resolved,
            vec![("m1".to_string(), pathattr::Fault::Member)]
        );
        assert_eq!(
            ops.owner_flags,
            vec![("m1".to_string(), true)],
            "the site's own flag is kept"
        );
    }

    #[test_id(t48tlhd)]
    #[test]
    fn a_confirmed_red_with_two_suspects_ejects_only_the_one_red_alone() {
        let mut f = Fake::new(|s, tree| s.starts_with("test-0") && tree.contains("m2"));
        f.confirmed = true;
        f.runs_alone = true;
        f.prior_suites = reds3();
        let t: &[&str] = &["m1", "m2"];
        let mut ops = touching_ops(&[("test-00.sh", t), ("test-01.sh", t), ("test-02.sh", t)]);
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(4),
            vec![member("m1"), member("m2"), member("m3")],
            budget6(),
        )
        .unwrap();
        let gone: Vec<&str> = ops.ejected.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(gone, ["m2"]);
        assert!(
            matches!(&end, RoundEnd::Land { members, .. } if members.len() == 2),
            "{end:?}"
        );
        assert!(
            f.alone.iter().all(|(_, t)| !t.contains(&"m3".to_string())),
            "m3 is no suspect: {:?}",
            f.alone
        );
    }

    #[test_id(tsibuun)]
    #[test]
    fn a_confirmed_red_no_member_reproduces_alone_is_blocked() {
        let mut f = Fake::new(|s, tree| s.starts_with("test-0") && tree.len() >= 2);
        f.confirmed = true;
        f.runs_alone = true;
        f.prior_suites = reds3();
        let mut ops = touching_ops(&[]);
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(4),
            vec![member("m1"), member("m2")],
            budget6(),
        )
        .unwrap();
        assert!(ops.ejected.is_empty(), "{:?}", ops.ejected);
        assert!(
            matches!(&end, RoundEnd::Blocked(why) if why.starts_with("unattributed red: test-00.sh,test-01.sh,test-02.sh")),
            "{end:?}"
        );
    }

    #[test_id(tmrrtcl)]
    #[test]
    fn a_confirmed_red_no_suspect_reproduces_alone_runs_every_member_alone() {
        let mut f = Fake::new(|s, tree| s.starts_with("test-0") && tree.contains("m3"));
        f.confirmed = true;
        f.runs_alone = true;
        f.prior_suites = reds3();
        let t: &[&str] = &["m1", "m2"];
        let mut ops = touching_ops(&[("test-00.sh", t), ("test-01.sh", t), ("test-02.sh", t)]);
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(4),
            vec![member("m1"), member("m2"), member("m3")],
            budget6(),
        )
        .unwrap();
        let gone: Vec<&str> = ops.ejected.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(gone, ["m3"]);
        assert!(
            matches!(&end, RoundEnd::Land { members, .. } if members.len() == 2),
            "{end:?}"
        );
    }

    #[test_id(tig5ioo)]
    #[test]
    fn a_confirmed_suite_red_the_full_membership_probe_does_not_reproduce_runs_no_member_alone() {
        let mut f = Fake::new(|_, _| false);
        f.confirmed = true;
        f.runs_alone = true;
        f.prior_suites = reds3();
        let mut ops = touching_ops(&[]);
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(4),
            vec![member("m1"), member("m2")],
            budget6(),
        )
        .unwrap();
        assert!(ops.ejected.is_empty(), "{:?}", ops.ejected);
        assert_eq!(
            f.alone.len(),
            3,
            "one control probe per red suite: {:?}",
            f.alone
        );
        assert!(
            matches!(&end, RoundEnd::Blocked(why) if why.contains(NOT_IN_PROBE)),
            "{end:?}"
        );
    }

    #[test_id(tov3n50)]
    #[test]
    fn a_confirmed_red_the_base_reproduces_is_base_red() {
        let mut f = Fake::new(|s, _| s.starts_with("test-0"));
        f.confirmed = true;
        f.runs_alone = true;
        f.prior_suites = reds3();
        let mut ops = touching_ops(&[]);
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(4),
            vec![member("m1"), member("m2")],
            budget6(),
        )
        .unwrap();
        assert!(matches!(end, RoundEnd::BaseRed { .. }), "{end:?}");
        assert!(ops.ejected.is_empty());
    }

    #[test_id(thafyr1)]
    #[test]
    fn an_unconfirmed_red_in_prior_suites_still_runs_the_attribution_not_the_suspect_path() {
        let mut f = Fake::new(|_, tree| tree.contains("m1"));
        f.needs_runner = true;
        f.prior_suites = reds3();
        let mut ops = touching_ops(&[("test-00.sh", &["m1"])]);
        attribute_round(
            &mut f,
            &mut ops,
            &corpus(4),
            vec![member("m1"), member("m2")],
            budget6(),
        )
        .unwrap();
        assert!(!f.launched.is_empty(), "the attribution ran its jobs");
        assert!(
            f.main_kind.iter().all(|(k, _)| *k != MainKind::Corpus),
            "{:?}",
            f.main_kind
        );
    }

    #[test_id(tiss9nc)]
    #[test]
    fn an_unconfirmed_prior_red_is_attributed_from_its_plain_job_without_a_corpus_main() {
        let mut f = Fake::new(|_, tree| tree.contains("m1"));
        f.needs_runner = true;
        f.prior_suites = vec!["test-01.sh".into()];
        let mut ops = touching_ops(&[("test-01.sh", &["m1"])]);
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(4),
            vec![member("m1"), member("m2")],
            budget6(),
        )
        .unwrap();
        let gone: Vec<&str> = ops.ejected.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(gone, ["m1"]);
        assert!(
            matches!(&end, RoundEnd::Land { members, .. } if members.len() == 1),
            "{end:?}"
        );
        assert!(
            f.main_kind.iter().all(|(k, _)| *k != MainKind::Corpus),
            "{:?}",
            f.main_kind
        );
        let first = &f.launched[0];
        assert_eq!(
            (
                first.suite.as_str(),
                first.purpose.clone(),
                first.removal.is_empty()
            ),
            ("test-01.sh", Purpose::Plain, true)
        );
    }

    #[test_id(t81crsn)]
    #[test]
    fn a_prior_red_that_does_not_reproduce_in_its_plain_job_lands_both_members() {
        let mut f = Fake::new(|_, _| false);
        f.needs_runner = true;
        f.prior_suites = vec!["test-01.sh".into()];
        let mut ops = touching_ops(&[("test-01.sh", &["m1"])]);
        ops.mender_failures = vec![vec![said_flaky("test-01.sh")]];
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(4),
            vec![member("m1"), member("m2")],
            budget6(),
        )
        .unwrap();
        assert!(ops.ejected.is_empty(), "{:?}", ops.ejected);
        assert!(
            matches!(&end, RoundEnd::Land { members, .. } if members.len() == 2),
            "{end:?}"
        );
    }

    #[test_id(tt8x3f8)]
    #[test]
    fn a_one_member_round_red_in_a_prior_suite_its_diff_touches_ejects_without_a_run() {
        let mut f = Fake::new(|_, _| false);
        f.prior_suites = vec!["test-03.sh".into()];
        let mut ops = touching_ops(&[("test-03.sh", &["m1"])]);
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(4),
            vec![member("m1")],
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        assert!(matches!(end, RoundEnd::Emptied(_)), "{end:?}");
        assert_eq!(
            ops.ejected,
            vec![("m1".to_string(), vec!["test-03.sh".to_string()])]
        );
        assert!(f.main_kind.is_empty(), "{:?}", f.main_kind);
    }

    #[test_id(t10q4mf)]
    #[test]
    fn a_one_member_round_red_in_two_prior_suites_its_diff_touches_ejects_on_each_suite() {
        let mut f = Fake::new(|_, _| false);
        f.prior_suites = vec!["test-01.sh".into(), "test-03.sh".into()];
        let mut ops = touching_ops(&[("test-01.sh", &["m1"]), ("test-03.sh", &["m1"])]);
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(4),
            vec![member("m1")],
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        assert!(matches!(end, RoundEnd::Emptied(_)), "{end:?}");
        assert_eq!(
            ops.ejected,
            vec![(
                "m1".to_string(),
                vec!["test-01.sh".to_string(), "test-03.sh".to_string()]
            )]
        );
    }

    fn spike_deadline() -> DeadlineRed {
        DeadlineRed {
            case: 1,
            secs: 45,
            load: Some("load1 75.2 on 32 cores".into()),
        }
    }

    fn deadline_corpus() -> Vec<String> {
        vec!["test-01.sh".into(), "test-spike.sh".into()]
    }

    fn run_sole(f: &mut Fake, ops: &mut Ops) -> RoundEnd {
        attribute_round(
            f,
            ops,
            &deadline_corpus(),
            vec![member("m1")],
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap()
    }

    #[test_id(trxhy00)]
    #[test]
    fn a_sole_member_deadline_red_its_diff_does_not_reach_faults_the_round_and_ejects_no_one() {
        let mut f = Fake::new(|_, _| false);
        f.prior_suites = vec!["test-spike.sh".into()];
        f.deadlines.insert("test-spike.sh".into(), spike_deadline());
        let mut ops = touching_ops(&[]);
        let end = run_sole(&mut f, &mut ops);
        assert!(
            matches!(&end, RoundEnd::Faulted(why) if why.contains("test-spike.sh")
                && why.contains("45s deadline") && why.contains("load1 75.2 on 32 cores")),
            "{end:?}"
        );
        assert!(ops.ejected.is_empty());
    }

    #[test_id(t0wa3jv)]
    #[test]
    fn a_sole_member_deadline_red_its_diff_reaches_still_ejects_it() {
        let mut f = Fake::new(|_, _| false);
        f.prior_suites = vec!["test-spike.sh".into()];
        f.deadlines.insert("test-spike.sh".into(), spike_deadline());
        let mut ops = touching_ops(&[("test-spike.sh", &["m1"])]);
        let end = run_sole(&mut f, &mut ops);
        assert!(matches!(end, RoundEnd::Emptied(_)), "{end:?}");
        assert_eq!(
            ops.ejected,
            vec![("m1".to_string(), vec!["test-spike.sh".to_string()])]
        );
    }

    #[test_id(t353gfj)]
    #[test]
    fn a_sole_member_with_an_untouched_deadline_red_and_an_ordinary_red_is_ejected_on_the_ordinary_one_only(
    ) {
        let mut f = Fake::new(|_, _| false);
        f.prior_suites = vec!["test-01.sh".into(), "test-spike.sh".into()];
        f.deadlines.insert("test-spike.sh".into(), spike_deadline());
        let mut ops = touching_ops(&[("test-01.sh", &["m1"])]);
        let end = run_sole(&mut f, &mut ops);
        assert!(matches!(end, RoundEnd::Emptied(_)), "{end:?}");
        assert_eq!(
            ops.ejected,
            vec![("m1".to_string(), vec!["test-01.sh".to_string()])]
        );
    }

    #[test_id(t32bd4p)]
    #[test]
    fn a_sole_member_non_deadline_red_on_a_suite_its_diff_touches_is_ejected() {
        let mut f = Fake::new(|_, _| false);
        f.prior_suites = vec!["test-01.sh".into()];
        let mut ops = touching_ops(&[("test-01.sh", &["m1"])]);
        let end = run_sole(&mut f, &mut ops);
        assert!(matches!(end, RoundEnd::Emptied(_)), "{end:?}");
        assert_eq!(
            ops.ejected,
            vec![("m1".to_string(), vec!["test-01.sh".to_string()])]
        );
    }

    #[test_id(t8w4snn)]
    #[test]
    fn a_one_member_round_red_on_the_base_too_blocks_instead_of_ejecting() {
        let mut f = Fake::new(|s, tree| s == "test-04.sh" && tree.is_empty());
        f.flaky.insert("test-04.sh".into());
        let mut ops = Ops::default();
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(6),
            vec![member("m1")],
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        assert!(matches!(end, RoundEnd::Blocked(_)), "{end:?}");
        assert!(ops.ejected.is_empty());
    }

    #[test_id(tbfpbis)]
    #[test]
    fn an_unattributed_suite_red_the_base_reproduces_ends_base_red() {
        let bases = std::cell::Cell::new(0u32);
        let mut f = Fake::new(move |s, tree| {
            if s != "test-00.sh" {
                return false;
            }
            if tree.is_empty() {
                bases.set(bases.get() + 1);
                return bases.get() > 1;
            }
            tree.len() >= 2
        });
        f.maxpar = 4;
        f.runs_alone = true;
        let mut ops = Ops::default();
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(4),
            three(),
            Budget {
                slots: 6,
                maxpar: 4,
            },
        )
        .unwrap();
        let RoundEnd::BaseRed { base, why } = end else {
            panic!("{end:?}")
        };
        assert_eq!(base, "b4se");
        assert!(why.contains("test-00.sh"), "{why}");
        assert!(ops.ejected.is_empty());
    }

    #[test_id(tfuljld)]
    #[test]
    fn a_red_on_the_base_is_not_a_flip_and_blocks_the_round() {
        let mut f = Fake::new(|s, tree| s == "test-04.sh" && tree.is_empty());
        f.flaky.insert("test-04.sh".into());
        let mut ops = Ops::default();
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(6),
            three(),
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        assert!(matches!(end, RoundEnd::Blocked(_)), "{end:?}");
        assert!(ops.disabled.is_empty());
        assert_eq!(
            ops.incidents,
            vec![("unattributed".to_string(), vec!["test-04.sh".to_string()])]
        );
    }

    #[test_id(tufw03x)]
    #[test]
    fn owner_and_base_are_told_apart() {
        let mut f = Fake::new(|s, tree| match s {
            "test-01.sh" => tree.contains("m3"),
            "test-02.sh" => true, // red on every tree, the base included
            _ => false,
        });
        let mut ops = Ops::default();
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(8),
            three(),
            Budget {
                slots: 4,
                maxpar: 2,
            },
        )
        .unwrap();
        let all = |pick: fn(&Decision) -> Vec<String>| -> Vec<String> {
            ops.recorded.iter().flat_map(|(_, d)| pick(d)).collect()
        };
        assert_eq!(
            ops.recorded[0].1.owners.get("m3"),
            Some(&vec!["test-01.sh".to_string()])
        );
        assert_eq!(all(|d| d.base.clone()), vec!["test-02.sh".to_string()]);
        assert_eq!(
            ops.incidents,
            vec![("base".to_string(), vec!["test-02.sh".to_string()])]
        );
        assert!(matches!(end, RoundEnd::Land { .. }));
    }

    // covers: UC-landing-merge-queue-48
    #[test_id(t4v6xte)]
    #[test]
    fn a_flaky_red_ejects_no_one() {
        let mut f = Fake::new(|_, _| false);
        f.flaky.insert("test-04.sh".into());
        let mut ops = Ops {
            mender_failures: vec![vec![said_flaky("test-04.sh")]],
            ..Ops::default()
        };
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(8),
            three(),
            Budget {
                slots: 4,
                maxpar: 2,
            },
        )
        .unwrap();
        assert_eq!(f.stopped, 0);
        assert!(ops.ejected.is_empty());
        assert_eq!(ops.recorded[0].1.flaky, vec!["test-04.sh".to_string()]);
        assert!(matches!(end, RoundEnd::Land { ref members, .. } if members.len() == 3));
    }

    #[test_id(t2a0ozu)]
    #[test]
    fn every_owner_is_ejected_with_its_suites() {
        let mut f = Fake::new(|s, tree| match s {
            "test-01.sh" | "test-05.sh" => tree.contains("m1"),
            "test-03.sh" => tree.contains("m3"),
            _ => false,
        });
        let mut ops = Ops::default();
        let members = vec![member("m1"), member("m2"), member("m3"), member("m4")];
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(10),
            members,
            Budget {
                slots: 5,
                maxpar: 2,
            },
        )
        .unwrap();
        let mut ej: Vec<String> = ops.ejected.iter().map(|(id, _)| id.clone()).collect();
        ej.sort();
        assert_eq!(ej, vec!["m1".to_string(), "m3".to_string()]);
        assert_eq!(
            ops.rebuilt.last(),
            Some(&vec!["m2".to_string(), "m4".to_string()])
        );
        assert_eq!(f.stopped, 0, "the pass runs out; no owner stops it");
        assert!(matches!(end, RoundEnd::Land { ref members, .. } if members.len() == 2));
    }

    #[test_id(tflpjtl)]
    #[test]
    fn a_rerun_a_mender_left_is_run_without_the_removed_members_and_answered_beside_it() {
        use lifecycle::mending::{ProbeAnswer, ProbeRequest};
        let scratch = testkit::TempDir::new("serve-probes");
        let dir = scratch.path().to_path_buf();
        let ask = |without: &[&str]| {
            let req = ProbeRequest {
                batch: "b".into(),
                pass: 1,
                suite: "unit-tests".into(),
                tests: vec!["FAIL pkg::bin t".into()],
                without: without.iter().map(|w| w.to_string()).collect(),
            };
            std::fs::write(dir.join(format!("{}.req", req.id())), req.to_json()).unwrap();
            dir.join(format!("{}.ans", req.id()))
        };
        let (with_m3, without_m3) = (ask(&[]), ask(&["m3"]));
        let mut f = Fake::new(|_, _| false);
        f.m3_alone_fails_named_tests = true;
        serve_probe_requests(&mut f, &dir, &three(), None);
        let answer = |p: &std::path::Path| ProbeAnswer::from_json(&std::fs::read_to_string(p).unwrap()).unwrap();
        assert!(matches!(answer(&without_m3), ProbeAnswer::Green { .. }), "{:?}", answer(&without_m3));
        assert!(matches!(answer(&with_m3), ProbeAnswer::Red { .. }), "{:?}", answer(&with_m3));
        let asked = f.scoped.len();
        serve_probe_requests(&mut f, &dir, &three(), None);
        assert_eq!(f.scoped.len(), asked, "an answered request is not run again");
    }

    #[test_id(t5vu5h2)]
    #[test]
    fn a_red_pass_with_menders_takes_its_next_pass_from_their_outcomes_and_ejects_only_the_returned(
    ) {
        use crate::mender::{Left, Next};
        let mut f = Fake::new(|s, tree| match s {
            "test-03.sh" => tree.contains("m1") && tree.contains("m3"),
            _ => false,
        });
        let mut ops = Ops::default();
        let mended = Member {
            tip: "m1-mended".into(),
            ..member("m1")
        };
        ops.menders = vec![Next::Pass {
            members: vec![mended, member("m2")],
            left: vec![Left {
                id: "m3".into(),
                why: "returned".into(),
            }],
            retry: false,
        }];
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(10),
            three(),
            Budget {
                slots: 8,
                maxpar: 2,
            },
        )
        .unwrap();
        assert_eq!(
            ops.ejected[0],
            ("m3".to_string(), vec!["test-03.sh".to_string()])
        );
        assert_eq!(ops.rebuilt[0], vec!["m1".to_string(), "m2".to_string()]);
        assert_eq!(
            f.main_kind[1],
            (MainKind::Verify, vec!["test-03.sh".into()])
        );
        assert!(matches!(end, RoundEnd::Land { .. } | RoundEnd::Blocked(_)));
    }

    #[test_id(trr3rbb)]
    #[test]
    fn a_member_whose_conflict_a_mender_resolved_is_in_the_first_pass_at_its_resolution_tip() {
        use crate::mender::Next;
        let mut f = Fake::new(|_, _| false);
        let resolved = Member { tip: "m1-resolved".into(), ..member("m1") };
        let mut ops = Ops {
            merge_menders: vec![Next::Pass { members: vec![resolved, member("m2"), member("m3")], left: vec![], retry: false }],
            ..Ops::default()
        };
        let end = attribute_round(&mut f, &mut ops, &corpus(4), three(), Budget { slots: 8, maxpar: 2 }).unwrap();
        assert_eq!(ops.rebuilt_tips[0], [("m1".to_string(), "m1-resolved".to_string()), ("m2".into(), "m2-tip".into()), ("m3".into(), "m3-tip".into())]);
        assert!(ops.ejected.is_empty() && ops.unmerged.is_empty(), "nobody is sent back: {:?}", ops.ejected);
        assert_eq!(f.main_kind[0].0, MainKind::Corpus, "the first pass is the corpus, run once the merge settled");
        assert!(matches!(end, RoundEnd::Land { ref members, .. } if members.len() == 3), "{end:?}");
    }

    #[test_id(tz9uw3p)]
    #[test]
    fn a_member_whose_conflict_no_mender_resolved_leaves_before_the_first_pass_and_the_others_run() {
        use crate::mender::{Left, Next};
        let mut f = Fake::new(|_, _| false);
        let mut ops = Ops {
            merge_menders: vec![Next::Pass { members: vec![member("m2"), member("m3")], left: vec![Left { id: "m1".into(), why: "x.rs:4 turns on intent".into() }], retry: false }],
            ..Ops::default()
        };
        let end = attribute_round(&mut f, &mut ops, &corpus(4), three(), Budget { slots: 8, maxpar: 2 }).unwrap();
        assert_eq!(ops.unmerged, [("m1".to_string(), "x.rs:4 turns on intent".to_string())]);
        assert!(ops.returned.is_empty(), "it is not a red pass's return");
        assert!(matches!(end, RoundEnd::Land { ref members, .. } if members.len() == 2), "{end:?}");
    }

    #[test_id(tw1fho9)]
    #[test]
    fn a_round_with_no_merge_conflict_runs_its_first_pass_with_no_hold() {
        let mut f = Fake::new(|_, _| false);
        let mut ops = Ops::default();
        let end = attribute_round(&mut f, &mut ops, &corpus(4), three(), Budget { slots: 8, maxpar: 2 }).unwrap();
        assert!(ops.rebuilt.is_empty());
        assert!(matches!(end, RoundEnd::Land { ref members, .. } if members.len() == 3), "{end:?}");
    }

    fn returned_failure(suite: &str, member: &str) -> crate::mender::Failure {
        crate::mender::Failure {
            suite: suite.into(),
            outcome: crate::mender::Outcome::Returned,
            diagnosis: "bad at x.rs:9".into(),
            members: vec![member.into()],
        }
    }

    fn six_members_with_a_return_of_m3() -> (Fake, Ops, Vec<Member>) {
        let mut f = Fake::new(|s, tree| s == "test-spike.sh" && tree.contains("m3"));
        f.runs_alone = true;
        f.bisects = true;
        f.prior_suites = vec!["test-spike.sh".into()];
        let ops = Ops {
            attributed_returns: vec![returned_failure("test-spike.sh", "m3")],
            ..Ops::default()
        };
        let round = (1..=6).map(|i| member(&format!("m{i}"))).collect();
        (f, ops, round)
    }

    #[test_id(ta0y00f)]
    #[test]
    fn a_returned_member_is_ejected_with_the_diagnosis_and_no_probe_runs() {
        let (mut f, mut ops, round) = six_members_with_a_return_of_m3();
        let end = attribute_round(
            &mut f,
            &mut ops,
            &["test-spike.sh".to_string()],
            round,
            budget6(),
        )
        .unwrap();
        assert!(
            f.alone.is_empty() && f.probes.is_empty(),
            "{:?} {:?}",
            f.alone,
            f.probes
        );
        assert_eq!(ops.returned.len(), 1);
        assert_eq!(ops.returned[0].0, "m3");
        assert!(
            ops.returned[0].1.contains("bad at x.rs:9"),
            "{:?}",
            ops.returned
        );
        let gone: Vec<&str> = ops.ejected.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(gone, ["m3"]);
        match end {
            RoundEnd::Land { members, .. } => assert_eq!(members.len(), 5),
            other => panic!("expected Land, got {other:?}"),
        }
    }

    #[test_id(tt5vvta)]
    #[test]
    fn a_returned_member_is_ejected_though_the_suite_would_stay_red_without_it_and_nobody_else_leaves(
    ) {
        let (mut f, mut ops, round) = six_members_with_a_return_of_m3();
        f.red = Box::new(|s, tree| {
            s == "test-spike.sh" && (tree.contains("m3") || tree.contains("m5"))
        });
        let end = attribute_round(
            &mut f,
            &mut ops,
            &["test-spike.sh".to_string()],
            round,
            budget6(),
        )
        .unwrap();
        assert!(f.alone.is_empty(), "{:?}", f.alone);
        let gone: Vec<&str> = ops.ejected.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(gone, ["m3"]);
        assert!(matches!(end, RoundEnd::Land { members, .. } if members.len() == 5));
    }

    #[test_id(tf6w9lv)]
    #[test]
    fn a_returned_member_is_ejected_when_no_run_could_tell_whether_the_suite_is_green_without_it() {
        let (mut f, mut ops, round) = six_members_with_a_return_of_m3();
        f.runs_alone = false;
        let _ = attribute_round(
            &mut f,
            &mut ops,
            &["test-spike.sh".to_string()],
            round,
            budget6(),
        );
        assert_eq!(
            ops.returned
                .iter()
                .map(|(id, _)| id.as_str())
                .collect::<Vec<_>>(),
            ["m3"]
        );
    }

    #[test_id(tl3r3ep)]
    #[test]
    fn a_return_naming_a_member_outside_the_round_is_not_probed() {
        let (mut f, mut ops, round) = six_members_with_a_return_of_m3();
        ops.attributed_returns = vec![returned_failure("test-spike.sh", "gone")];
        let _ = attribute_round(
            &mut f,
            &mut ops,
            &["test-spike.sh".to_string()],
            round,
            budget6(),
        );
        assert!(ops.returned.is_empty());
        assert!(
            f.alone
                .iter()
                .all(|(_, t)| t.len() != 6 - 1 || t.contains(&"m3".to_string())),
            "{:?}",
            f.alone
        );
    }

    #[test_id(t22v71w)]
    #[test]
    fn a_returned_member_of_a_red_filter_is_ejected_without_a_probe() {
        let (mut f, mut ops, round) = six_members_with_a_return_of_m3();
        ops.attributed_returns = vec![returned_failure("spira-lint", "m3")];
        f.prior = Some(FilterRed {
            name: "spira-lint".into(),
            named: vec![],
            failed: vec![],
            harness: vec![],
            ..Default::default()
        });
        let end = attribute_round(
            &mut f,
            &mut ops,
            &["test-spike.sh".to_string()],
            round,
            budget6(),
        )
        .unwrap();
        assert!(f.probes.is_empty(), "{:?}", f.probes);
        assert_eq!(ops.returned[0].0, "m3");
        assert!(matches!(end, RoundEnd::Land { members, .. } if members.len() == 5));
    }

    #[test_id(tzdz7qb)]
    #[test]
    fn a_returned_filter_that_was_not_red_is_not_probed() {
        let (mut f, mut ops, round) = six_members_with_a_return_of_m3();
        ops.attributed_returns = vec![returned_failure("spira-lint", "m3")];
        let _ = attribute_round(
            &mut f,
            &mut ops,
            &["test-spike.sh".to_string()],
            round,
            budget6(),
        );
        assert!(ops.returned.is_empty(), "{:?}", ops.returned);
        assert!(f
            .probes
            .iter()
            .all(|t| t.len() != 5 || t.contains(&"m3".to_string())));
    }

    fn slow_a_and_a_return_at_30(
        member_of: &str,
        round: Vec<Member>,
    ) -> (Fake, Ops, Result<RoundEnd, String>) {
        let clock = std::rc::Rc::new(std::cell::Cell::new(0));
        let mut f = Fake::new(|_, _| false);
        f.dur.insert("test-a.sh".into(), 600);
        f.clock = Some(clock.clone());
        let mut ops = Ops {
            returns: vec![(30, returned_failure("test-a.sh", member_of))],
            clock: Some(clock),
            ..Ops::default()
        };
        let end = attribute_round(
            &mut f,
            &mut ops,
            &["test-a.sh".to_string()],
            round,
            Budget {
                slots: 8,
                maxpar: 2,
            },
        );
        (f, ops, end)
    }

    #[test_id(tahzb3y)]
    #[test]
    fn a_return_that_settles_while_the_pass_runs_ejects_its_member_and_verifies_the_survivors() {
        let (f, ops, end) = slow_a_and_a_return_at_30("m2", vec![member("m1"), member("m2")]);
        assert_eq!(ops.returned.len(), 1);
        assert_eq!(ops.returned[0].0, "m2");
        assert!(ops.returned[0].1.contains("bad at x.rs:9"));
        assert!(
            ops.returned_at[0] < 60,
            "the leg sat until t+{}",
            ops.returned_at[0]
        );
        assert_eq!(ops.rebuilt[0], vec!["m1".to_string()]);
        assert_eq!(
            f.main_kind[1],
            (MainKind::Verify, vec!["test-a.sh".to_string()])
        );
        match end.unwrap() {
            RoundEnd::Land { members, .. } => {
                assert_eq!(
                    members.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
                    ["m1"]
                )
            }
            other => panic!("the round should land m1, got {other:?}"),
        }
    }

    #[test_id(tm8ull9)]
    #[test]
    fn a_member_ejected_beside_the_running_pass_stops_it_and_the_next_pass_runs_without_it_unjudged() {
        let mut f = Fake::new(|_, _| false);
        f.dur.insert("test-a.sh".into(), 600);
        f.ejected_beside_pass = vec![(30, vec!["m2".into()])];
        let mut ops = Ops::default();
        let end = attribute_round(&mut f, &mut ops, &["test-a.sh".to_string()], vec![member("m1"), member("m2"), member("m3")], budget6());
        assert!(ops.ejected.is_empty(), "the verb recorded the eject: {:?}", ops.ejected);
        assert!(ops.returned.is_empty());
        assert_eq!(ops.rebuilt[0], vec!["m1".to_string(), "m3".to_string()]);
        assert_eq!(f.main_kind.len(), 2, "{:?}", f.main_kind);
        assert_eq!(f.main_kind[1], (MainKind::Corpus, vec!["test-a.sh".to_string()]));
        match end.unwrap() {
            RoundEnd::Land { members, .. } => assert_eq!(members.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["m1", "m3"]),
            other => panic!("the round should land m1 and m3, got {other:?}"),
        }
    }

    #[test_id(t40w42e)]
    #[test]
    fn a_member_ejected_beside_the_pass_with_another_stacked_on_it_takes_both_out_of_the_next_pass() {
        let mut f = Fake::new(|_, _| false);
        f.dur.insert("test-a.sh".into(), 600);
        f.ejected_beside_pass = vec![(30, vec!["m2".into(), "m3".into()])];
        let mut ops = Ops::default();
        let end = attribute_round(&mut f, &mut ops, &["test-a.sh".to_string()], vec![member("m1"), member("m2"), member("m3")], budget6());
        assert_eq!(ops.rebuilt[0], vec!["m1".to_string()]);
        assert!(matches!(end, Ok(RoundEnd::Land { members, .. }) if members.len() == 1 && members[0].id == "m1"));
    }

    #[test_id(twv7n33)]
    #[test]
    fn every_member_ejected_beside_the_running_pass_empties_the_round() {
        let mut f = Fake::new(|_, _| false);
        f.dur.insert("test-a.sh".into(), 600);
        f.ejected_beside_pass = vec![(30, vec!["m1".into(), "m2".into()])];
        let mut ops = Ops::default();
        let end = attribute_round(&mut f, &mut ops, &["test-a.sh".to_string()], vec![member("m1"), member("m2")], budget6());
        assert!(matches!(end, Ok(RoundEnd::Emptied(_))), "{end:?}");
    }

    #[test_id(tsbysg9)]
    #[test]
    fn a_return_naming_a_member_others_are_stacked_on_ejects_the_dependents_too() {
        let mut m1 = member("m1");
        m1.stack.insert("m2".into(), "m2-tip".into());
        let (_, ops, _) = slow_a_and_a_return_at_30("m2", vec![m1, member("m2"), member("m3")]);
        let mut gone: Vec<&str> = ops.ejected.iter().map(|(id, _)| id.as_str()).collect();
        gone.sort();
        assert_eq!(gone, ["m1", "m2"]);
        assert_eq!(
            ops.returned
                .iter()
                .map(|(id, _)| id.as_str())
                .collect::<Vec<_>>(),
            ["m2"]
        );
        assert_eq!(
            ops.owner_flags.iter().find(|(id, _)| id == "m1"),
            Some(&("m1".to_string(), false))
        );
        assert_eq!(ops.rebuilt[0], vec!["m3".to_string()]);
    }

    #[test_id(trnbq3l)]
    #[test]
    fn the_pass_after_a_mid_pass_return_verifies_every_suite_already_red_and_each_return_leaves_its_member(
    ) {
        let clock = std::rc::Rc::new(std::cell::Cell::new(0));
        let mut f = Fake::new(|s, tree| s == "test-b.sh" && tree.contains("m3"));
        f.dur.insert("test-a.sh".into(), 600);
        f.clock = Some(clock.clone());
        let mut ops = Ops {
            returns: vec![
                (6, returned_failure("test-a.sh", "m2")),
                (6, returned_failure("test-c.sh", "m1")),
            ],
            clock: Some(clock),
            ..Ops::default()
        };
        attribute_round(
            &mut f,
            &mut ops,
            &["test-b.sh".to_string(), "test-a.sh".to_string()],
            three(),
            Budget {
                slots: 8,
                maxpar: 2,
            },
        )
        .unwrap();
        let mut gone: Vec<&str> = ops.returned.iter().map(|(id, _)| id.as_str()).collect();
        gone.sort();
        assert_eq!(gone, ["m1", "m2"]);
        assert_eq!(f.main_kind[1].0, MainKind::Verify);
        assert!(
            f.main_kind[1].1.contains(&"test-b.sh".to_string()),
            "{:?}",
            f.main_kind[1]
        );
    }

    #[test_id(t1f6b56)]
    #[test]
    fn a_return_naming_no_round_member_leaves_the_pass_running() {
        let (f, ops, _) = slow_a_and_a_return_at_30("stranger", vec![member("m1"), member("m2")]);
        assert!(ops.ejected.is_empty());
        assert_eq!(f.main_kind.len(), 1);
    }

    #[test_id(to2ff1w)]
    #[test]
    fn a_member_a_mender_returned_is_ejected_with_the_diagnosis_though_attribution_did_not_own_it()
    {
        use crate::mender::{Left, Next};
        let mut f = Fake::new(|s, tree| match s {
            "test-03.sh" => tree.contains("m1") && tree.contains("m3"),
            _ => false,
        });
        let mut ops = Ops {
            menders: vec![Next::Pass {
                members: vec![member("m1")],
                left: vec![Left {
                    id: "m2".into(),
                    why: "bad at x.rs:9".into(),
                }],
                retry: false,
            }],
            ..Ops::default()
        };
        attribute_round(
            &mut f,
            &mut ops,
            &corpus(10),
            three(),
            Budget {
                slots: 8,
                maxpar: 2,
            },
        )
        .unwrap();
        assert_eq!(
            ops.returned,
            vec![("m2".to_string(), "bad at x.rs:9".to_string())]
        );
        assert_eq!(
            ops.owner_flags.iter().find(|(id, _)| id == "m2"),
            Some(&("m2".to_string(), true))
        );
        assert_eq!(ops.rebuilt[0], vec!["m1".to_string()]);
    }

    #[test_id(th64yar)]
    #[test]
    fn a_mender_pass_that_returns_the_adder_does_not_verify_the_suite_it_adds_on_the_tree_without_it(
    ) {
        use crate::mender::{Left, Next};
        let mut f =
            Fake::new(|s, tree| s == "test-03.sh" && tree.contains("m1") && tree.contains("m3"));
        f.added_by = adds("test-03.sh", &["m3"]);
        let menders = vec![Next::Pass {
            members: vec![member("m1"), member("m2")],
            left: vec![Left {
                id: "m3".into(),
                why: "returned".into(),
            }],
            retry: false,
        }];
        let mut ops = Ops {
            menders,
            adds: adds("test-03.sh", &["m3"]),
            ..Ops::default()
        };
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(10),
            three(),
            Budget {
                slots: 8,
                maxpar: 2,
            },
        )
        .unwrap();
        assert!(
            matches!(end, RoundEnd::Land { ref members, .. } if members.len() == 2),
            "{end:?}"
        );
    }

    #[test_id(tfw9n3i)]
    #[test]
    fn a_page_from_the_menders_stops_the_round() {
        use crate::mender::Next;
        let mut f =
            Fake::new(|s, tree| s == "test-01.sh" && tree.contains("m1") && tree.contains("m3"));
        let mut ops = Ops {
            menders: vec![Next::Stop { page: "box".into() }],
            ..Ops::default()
        };
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(10),
            three(),
            Budget {
                slots: 8,
                maxpar: 2,
            },
        )
        .unwrap();
        assert_eq!(end, RoundEnd::Blocked("box".into()));
        assert!(ops.ejected.is_empty());
        assert_eq!(ops.incidents.len(), 1);
    }

    #[test_id(t7dt7qk)]
    #[test]
    fn a_suite_the_menders_settle_unsure_on_two_passes_blocks_the_round_and_ejects_nobody() {
        use crate::mender::{Failure, Outcome};
        let unsure = |diagnosis: &str| Failure {
            suite: "test-03.sh".into(),
            outcome: Outcome::Unsure,
            diagnosis: diagnosis.into(),
            members: vec!["m1".into()],
        };
        let mut f = Fake::new(|s, tree| s == "test-03.sh" && tree.contains("m1"));
        let mut ops = Ops {
            mender_failures: vec![vec![unsure("first")], vec![unsure("second")]],
            ..Ops::default()
        };
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(10),
            three(),
            Budget {
                slots: 8,
                maxpar: 2,
            },
        )
        .unwrap();
        let RoundEnd::Blocked(page) = end else {
            panic!("want Blocked, got {end:?}")
        };
        assert!(page.contains("first") && page.contains("second"), "{page}");
        assert!(ops.ejected.is_empty(), "{:?}", ops.ejected);
        assert_eq!(ops.incidents.len(), 1);
        assert_eq!(ops.incidents[0].0, "mender-page");
        assert!(page.contains("test-03.sh"), "{page}");
    }

    #[test_id(t71xmyv)]
    #[test]
    fn a_stacked_dependent_leaves_with_its_owner() {
        let mut f = Fake::new(breaks("m1", "test-02.sh"));
        let mut dep = member("m2");
        dep.stack.insert("m1".into(), "m1-tip".into());
        let mut ops = Ops::default();
        attribute_round(
            &mut f,
            &mut ops,
            &corpus(4),
            vec![member("m1"), dep, member("m3")],
            Budget {
                slots: 4,
                maxpar: 2,
            },
        )
        .unwrap();
        let ids: Vec<&str> = ops.ejected.iter().map(|(i, _)| i.as_str()).collect();
        assert_eq!(ids, ["m1", "m2"]);
        assert_eq!(ops.rebuilt, vec![vec!["m3".to_string()]]);
        assert_eq!(
            ops.owner_flags,
            [("m1".to_string(), true), ("m2".to_string(), false)],
            "the owner keeps its charge; the dependent is collateral"
        );
    }

    #[test_id(thwhsqf)]
    #[test]
    fn nothing_is_ejected_when_every_red_is_a_flake_or_the_base_s() {
        let mut f = Fake::new(|s, _| s == "test-06.sh");
        f.flaky.insert("test-02.sh".into());
        let mut ops = Ops {
            mender_failures: vec![vec![said_flaky("test-02.sh")]],
            ..Ops::default()
        };
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(8),
            three(),
            Budget {
                slots: 4,
                maxpar: 2,
            },
        )
        .unwrap();
        assert!(ops.ejected.is_empty());
        assert!(ops.rebuilt.is_empty());
        assert_eq!(f.main_kind.len(), 1, "no verification run");
        assert!(matches!(end, RoundEnd::Land { ref members, .. } if members.len() == 3));
    }

    // Two members each fine alone, red together until the round-level fix lands (stale
    // coverage.json shape): both would be named owners today and the round emptied.
    #[test_id(tzwvz3d)]
    #[test]
    fn an_integration_red_is_fixed_in_the_round_and_every_member_lands() {
        let fixed = std::rc::Rc::new(std::cell::Cell::new(false));
        let flag = fixed.clone();
        let mut f = Fake::new(move |s, tree| {
            s == "test-01.sh" && !flag.get() && tree.contains("m1") && tree.contains("m2")
        });
        let mut ops = Ops {
            can_fix: true,
            fixed: Some(fixed),
            ..Ops::default()
        };
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(4),
            three(),
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        assert!(
            matches!(end, RoundEnd::Land { ref members, .. } if members.len() == 3),
            "{end:?}"
        );
        assert_eq!(ops.fix_calls, 1);
        assert!(ops.ejected.is_empty());
        assert!(ops.incidents.is_empty());
    }

    #[test_id(t4axpqe)]
    #[test]
    fn an_integration_red_the_fix_does_not_clear_is_held_not_ejected() {
        let mut f =
            Fake::new(|s, tree| s == "test-01.sh" && tree.contains("m1") && tree.contains("m2"));
        let mut ops = Ops {
            can_fix: true,
            ..Ops::default()
        };
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(4),
            three(),
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        assert!(matches!(end, RoundEnd::Blocked(_)), "{end:?}");
        assert_eq!(ops.fix_calls, 1, "the fix is tried once");
        assert_eq!(
            ops.incidents,
            vec![("integration".to_string(), vec!["test-01.sh".to_string()])]
        );
        assert!(ops.ejected.is_empty());
    }

    fn mender_says(outcome: crate::mender::Outcome, members: &[&str], diagnosis: &str) -> Option<crate::mender::Failure> {
        Some(crate::mender::Failure {
            suite: "unit-tests".into(),
            outcome,
            diagnosis: diagnosis.into(),
            members: members.iter().map(|m| m.to_string()).collect(),
        })
    }

    fn config_round_with_mender(
        awaited: Vec<Option<crate::mender::Failure>>,
        probe_dir_at: Option<std::path::PathBuf>,
        red_everywhere: bool,
    ) -> (Ops, Fake, RoundEnd) {
        config_round_holding(awaited, probe_dir_at, red_everywhere, vec![])
    }

    fn config_round_holding(
        awaited: Vec<Option<crate::mender::Failure>>,
        probe_dir_at: Option<std::path::PathBuf>,
        red_everywhere: bool,
        held_probes: Vec<lifecycle::mending::ProbeRecord>,
    ) -> (Ops, Fake, RoundEnd) {
        let mut f = Fake::new(|_, _| false);
        f.bisects = true;
        f.filter = Some(if red_everywhere {
            Box::new(|_| {
                Some(FilterRed {
                    name: "unit-tests".into(),
                    failed: vec![CONFIG_FAILING.to_string()],
                    ..Default::default()
                })
            })
        } else {
            config_red_when("m2")
        });
        let mut ops = Ops {
            graph: Some(config_graph()),
            diffs: vec![
                diff_paths("m1", &["spira-config/tests/task_reads_observed.rs"]),
                diff_paths("m2", &["spira-config/src/lib.rs"]),
                diff_paths("m3", &["docs/x.md"]),
            ],
            awaited,
            probe_dir_at,
            held_probes,
            ..Ops::default()
        };
        let end = attribute_round(&mut f, &mut ops, &corpus(3), three(), budget6()).unwrap();
        (ops, f, end)
    }

    fn held_rerun(without: &[&str], answer: &str, by: &str) -> lifecycle::mending::ProbeRecord {
        lifecycle::mending::ProbeRecord {
            call: "rerun".into(),
            by: by.into(),
            without: without.iter().map(|s| s.to_string()).collect(),
            tests: vec![CONFIG_FAILING.to_string()],
            answer: answer.into(),
            ..Default::default()
        }
    }

    fn round_holding_probes(held: Vec<lifecycle::mending::ProbeRecord>) -> (Ops, Fake) {
        use crate::mender::Outcome;
        let (ops, f, _) = config_round_holding(vec![mender_says(Outcome::Unsure, &[], "ran one rerun")], None, false, held);
        (ops, f)
    }

    fn ran(f: &Fake, subset: &[&str]) -> usize {
        f.probes.iter().filter(|p| **p == subset).count()
    }

    #[test_id(tybsosv)]
    #[test]
    fn a_green_rerun_recorded_on_the_failure_is_not_run_again_by_the_search() {
        let (_, fresh) = round_holding_probes(vec![]);
        let (ops, held) = round_holding_probes(vec![held_rerun(&["m2", "m3"], "green", "")]);
        assert!(ran(&fresh, &["m1"]) > 0, "the search runs it unless told: {:?}", fresh.probes);
        assert_eq!(ran(&held, &["m1"]), 0, "{:?}", held.probes);
        assert!(held.probes.len() < fresh.probes.len());
        assert_eq!(ops.ejected.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(), ["m2"]);
    }

    #[test_id(t9bii0r)]
    #[test]
    fn a_red_rerun_recorded_on_the_failure_is_not_run_again_by_the_search() {
        let (_, fresh) = round_holding_probes(vec![]);
        let (ops, held) = round_holding_probes(vec![held_rerun(&["m3"], "red", "")]);
        assert!(ran(&fresh, &["m1", "m2"]) > 0, "{:?}", fresh.probes);
        assert_eq!(ran(&held, &["m1", "m2"]), 0, "{:?}", held.probes);
        assert_eq!(ops.ejected.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(), ["m2"]);
    }

    #[test_id(ttuxzaw)]
    #[test]
    fn a_recorded_rerun_with_no_verdict_or_other_tests_or_another_member_set_is_run_again() {
        let (_, fresh) = round_holding_probes(vec![]);
        let mut other_tests = held_rerun(&["m2", "m3"], "green", "");
        other_tests.tests = vec!["FAIL spira-config::other::t".into()];
        let held = [held_rerun(&["m2"], "no verdict: deadline", ""), other_tests, held_rerun(&["m2"], "green", "")];
        for record in held {
            let (_, f) = round_holding_probes(vec![record.clone()]);
            assert_eq!(ran(&f, &["m1"]), ran(&fresh, &["m1"]), "{record:?}: {:?}", f.probes);
        }
    }

    #[test_id(tisljsh)]
    #[test]
    fn a_probe_the_search_runs_is_recorded_on_the_failure_as_the_batchers() {
        let (ops, f) = round_holding_probes(vec![]);
        assert!(ran(&f, &["m1"]) > 0, "{:?}", f.probes);
        let (suite, rec) = ops.left_probes.iter().find(|(_, r)| r.without == ["m2", "m3"]).expect("the without-m2 probe is recorded");
        assert_eq!(suite, "unit-tests");
        assert_eq!((rec.call.as_str(), rec.by.as_str(), rec.answer.as_str()), ("rerun", lifecycle::mending::BATCHER, "green"));
        assert_eq!(rec.tests, [CONFIG_FAILING.to_string()]);
        let red = ops.left_probes.iter().find(|(_, r)| r.without == ["m3"]).expect("the without-m3 probe is recorded").1.clone();
        assert_eq!((red.answer.as_str(), red.by.as_str()), ("red", lifecycle::mending::BATCHER));
        let (_, held) = round_holding_probes(vec![held_rerun(&["m2", "m3"], "green", "")]);
        assert_eq!(ran(&held, &["m1"]), 0);
    }

    #[test_id(t2p61q8)]
    #[test]
    fn a_probe_answered_from_the_failures_record_is_not_recorded_again() {
        let (ops, _) = round_holding_probes(vec![held_rerun(&["m2", "m3"], "green", "")]);
        assert!(ops.left_probes.iter().all(|(_, r)| r.without != ["m2", "m3"]), "{:?}", ops.left_probes);
    }

    #[test_id(tm8bj94)]
    #[test]
    fn a_unit_red_in_a_round_of_several_ejects_the_member_its_mender_returns_with_the_evidence_and_no_other() {
        use crate::mender::Outcome;
        let said = "m2 changed the lib the failing test reads; rerun --without m2 ran green";
        let (ops, _f, end) = config_round_with_mender(vec![mender_says(Outcome::Returned, &["m2"], said)], None, false);
        assert_eq!(ops.returned.len(), 1, "{:?}", ops.returned);
        assert_eq!(ops.returned[0].0, "m2");
        assert!(ops.returned[0].1.contains("rerun --without m2 ran green"), "{}", ops.returned[0].1);
        assert_eq!(ops.ejected.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(), ["m2"]);
        assert!(matches!(end, RoundEnd::Land { ref members, .. } if members.len() == 2), "{end:?}");
    }

    #[test_id(t7sh4g9)]
    #[test]
    fn a_unit_red_whose_mender_gives_no_outcome_by_its_deadline_is_searched_and_nobody_leaves_before_it() {
        let (ops, f, end) = config_round_with_mender(vec![None], None, false);
        assert_eq!(ops.ejected_at_await, [0], "nobody is ejected before the verdict or its deadline");
        assert_eq!(ops.ejected, vec![("m2".to_string(), vec!["unit-tests".to_string()])]);
        assert!(ops.returned.is_empty(), "{:?}", ops.returned);
        assert!(!f.probes.is_empty(), "the rerun search ran");
        assert!(matches!(end, RoundEnd::Land { ref members, .. } if members.len() == 2), "{end:?}");
    }

    #[test_id(tz4cxeq)]
    #[test]
    fn an_unsure_mender_and_a_search_that_names_nobody_eject_nobody() {
        use crate::mender::Outcome;
        let (ops, _f, end) = config_round_with_mender(vec![mender_says(Outcome::Unsure, &["m1"], "could not tell")], None, true);
        assert!(ops.ejected.is_empty(), "{:?}", ops.ejected);
        assert!(!matches!(end, RoundEnd::Land { .. }), "{end:?}");
    }

    #[test_id(tsk6kw1)]
    #[test]
    fn a_return_naming_no_member_of_the_round_is_searched_by_rerun_and_ejects_only_a_proven_owner() {
        use crate::mender::Outcome;
        let (ops, _f, _end) = config_round_with_mender(vec![mender_says(Outcome::Returned, &["sp-stranger"], "x")], None, false);
        assert!(ops.returned.is_empty(), "{:?}", ops.returned);
        assert_eq!(ops.ejected.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(), ["m2"]);
    }

    #[test_id(txkjj6v)]
    #[test]
    fn a_rerun_the_mender_made_is_not_run_again_by_the_search_after_unsure() {
        use crate::mender::Outcome;
        use lifecycle::mending::{ProbeAnswer, ProbeRequest};
        let dir = testkit::TempDir::new("mender-probes");
        let req = ProbeRequest {
            batch: "b".into(),
            pass: 1,
            suite: "unit-tests".into(),
            tests: vec![CONFIG_FAILING.to_string()],
            without: vec!["m3".into()],
        };
        std::fs::write(dir.path().join("1.req"), req.to_json()).unwrap();
        std::fs::write(dir.path().join("1.ans"), ProbeAnswer::Red { failed: vec![CONFIG_FAILING.to_string()], kept: String::new() }.to_json()).unwrap();
        let said = vec![mender_says(Outcome::Unsure, &[], "ran one rerun")];
        let (_, fresh, _) = config_round_with_mender(said.clone(), None, false);
        let (ops, seeded, _) = config_round_with_mender(said, Some(dir.path().to_path_buf()), false);
        let without_m3 = |f: &Fake| f.probes.iter().filter(|p| **p == ["m1", "m2"]).count();
        assert!(without_m3(&fresh) > 0, "the search runs it unless told: {:?}", fresh.probes);
        assert_eq!(without_m3(&seeded), 0, "{:?}", seeded.probes);
        assert_eq!(ops.ejected.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(), ["m2"]);
    }

    fn lint_naming(culprit: &'static str) -> FilterFn {
        Box::new(move |tree| {
            tree.contains(culprit).then(|| FilterRed {
                harness: vec![],
                name: "spira-lint".into(),
                named: vec![(
                    culprit.to_string(),
                    format!(
                        "member={culprit} ffx-vocabulary: dwarf/src/lib.rs:26: the term \"banned\""
                    ),
                )],
                failed: vec![],
                ..Default::default()
            })
        })
    }

    const FAILING: [&str; 2] = [
        "FAIL loom factory::tests::a_refused_dwell_blinds",
        "FAIL loom factory::tests::a_round_open_elsewhere",
    ];

    fn unit_red_when(culprit: &'static str) -> FilterFn {
        Box::new(move |tree| {
            tree.contains(culprit).then(|| FilterRed {
                harness: vec![],
                name: "unit-tests".into(),
                named: vec![],
                failed: FAILING.iter().map(|l| l.to_string()).collect(),
                ..Default::default()
            })
        })
    }

    fn loom_graph() -> PackageGraph {
        PackageGraph {
            dirs: [
                ("loom", "loom"),
                ("runtime", "spira-runtime"),
                ("gate", "gate"),
            ]
            .iter()
            .map(|(p, d)| (p.to_string(), d.to_string()))
            .collect(),
            deps: std::collections::BTreeMap::from([(
                "loom".to_string(),
                vec!["runtime".to_string()],
            )]),
            ..Default::default()
        }
    }

    fn diff_of(id: &str, path: &str) -> MemberDiff {
        MemberDiff {
            id: id.into(),
            paths: vec![path.into()],
            added: String::new(),
        }
    }

    fn four() -> Vec<Member> {
        vec![member("m1"), member("m2"), member("m3"), member("m4")]
    }

    #[test_id(td7x11v)]
    #[test]
    fn a_unit_red_in_a_package_only_the_last_members_dependency_touches_ejects_that_member_and_no_other(
    ) {
        let mut f = Fake::new(|_, _| false);
        f.bisects = true;
        f.filter = Some(unit_red_when("m4"));
        let mut ops = Ops {
            graph: Some(loom_graph()),
            diffs: vec![
                diff_of("m1", "gate/src/engine.rs"),
                diff_of("m2", "docs/x.md"),
                diff_of("m3", "gate/src/tests.rs"),
                diff_of("m4", "spira-runtime/src/tasks/e/watch.rs"),
            ],
            ..Ops::default()
        };
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(3),
            four(),
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        assert_eq!(
            ops.ejected,
            vec![("m4".to_string(), vec!["unit-tests".to_string()])]
        );
        assert!(
            !f.probes.is_empty(),
            "a mapped red is probed before it ejects"
        );
        let note = &ops.eject_evidence[0].1;
        assert!(
            note.contains("mapped by package") && FAILING.iter().all(|l| note.contains(l)),
            "{note}"
        );
        assert!(
            matches!(end, RoundEnd::Land { ref members, .. } if members.len() == 3),
            "{end:?}"
        );
    }

    const CONFIG_FAILING: &str =
        "FAIL spira-config runes::tests::the_shipped_runes_declare_build_disk";

    fn config_red_when(culprit: &'static str) -> FilterFn {
        Box::new(move |tree| {
            tree.contains(culprit).then(|| FilterRed {
                harness: vec![],
                name: "unit-tests".into(),
                named: vec![],
                failed: vec![CONFIG_FAILING.to_string()],
                ..Default::default()
            })
        })
    }

    fn config_graph() -> PackageGraph {
        PackageGraph {
            dirs: [("spira-config", "spira-config"), ("gate", "gate")]
                .iter()
                .map(|(p, d)| (p.to_string(), d.to_string()))
                .collect(),
            deps: std::collections::BTreeMap::new(),
            ..Default::default()
        }
    }

    fn run_config_red(
        culprit: &'static str,
        diffs: Vec<MemberDiff>,
        members: Vec<Member>,
    ) -> (Ops, Fake, RoundEnd) {
        let mut f = Fake::new(|_, _| false);
        f.bisects = true;
        f.filter = Some(config_red_when(culprit));
        let mut ops = Ops {
            graph: Some(config_graph()),
            diffs,
            ..Ops::default()
        };
        let end = attribute_round(&mut f, &mut ops, &corpus(3), members, budget6()).unwrap();
        (ops, f, end)
    }

    #[test_id(t8hrpgb)]
    #[test]
    fn mapped_suspects_cleared_by_their_probes_stay_and_the_unmapped_culprit_alone_is_ejected() {
        let (ops, _f, end) = run_config_red(
            "m3",
            vec![
                diff_paths("m1", &["spira/conf.d/SPIRA_X"]),
                diff_paths("m2", &["spira-config/src/lib.rs"]),
                diff_paths("m3", &["docs/x.md"]),
            ],
            three(),
        );
        assert_eq!(
            ops.ejected,
            vec![("m3".to_string(), vec!["unit-tests".to_string()])]
        );
        assert!(ops.eject_evidence[0].1.contains("with only m3 merged"));
        assert!(
            matches!(end, RoundEnd::Land { ref members, .. } if members.len() == 2),
            "{end:?}"
        );
    }

    #[test_id(tk08xe9)]
    #[test]
    fn a_member_deleting_a_shipped_rune_is_mapped_and_convicted_by_a_probe_and_no_other_leaves() {
        let (ops, f, end) = run_config_red(
            "m3",
            vec![
                diff_paths("m1", &["spira/conf.d/SPIRA_X"]),
                diff_paths("m2", &["spira-config/src/lib.rs"]),
                diff_paths("m3", &["spira/runes/disabled/qa.rune"]),
            ],
            three(),
        );
        assert_eq!(
            ops.ejected,
            vec![("m3".to_string(), vec!["unit-tests".to_string()])]
        );
        assert!(!f.probes.is_empty());
        assert!(
            ops.eject_evidence[0]
                .1
                .contains("spira/runes/disabled/qa.rune"),
            "{}",
            ops.eject_evidence[0].1
        );
        assert!(
            matches!(end, RoundEnd::Land { ref members, .. } if members.len() == 2),
            "{end:?}"
        );
    }

    #[test_id(tcwhsbe)]
    #[test]
    fn a_lone_mapped_member_the_red_does_not_follow_is_not_ejected_on_the_mapping() {
        let (ops, f, end) = run_config_red(
            "m3",
            vec![
                diff_paths("m1", &["spira/conf.d/SPIRA_X"]),
                diff_paths("m2", &["docs/y.md"]),
                diff_paths("m3", &["docs/x.md"]),
            ],
            three(),
        );
        assert_eq!(
            ops.ejected,
            vec![("m3".to_string(), vec!["unit-tests".to_string()])]
        );
        assert!(
            f.probes.iter().any(|p| p == &["m1".to_string()]),
            "{:?}",
            f.probes
        );
        assert!(matches!(end, RoundEnd::Land { ref members, .. } if members.len() == 2));
    }

    const RELEASE_FAILING: &str =
        "FAIL release tests::the_shipped_delta_carries_every_required_key_with_every_task_in_act_on_systemd";

    fn release_red_when(culprit: &'static str) -> FilterFn {
        Box::new(move |tree| {
            tree.contains(culprit).then(|| FilterRed {
                harness: vec![],
                name: "unit-tests".into(),
                named: vec![],
                failed: vec![RELEASE_FAILING.to_string()],
                ..Default::default()
            })
        })
    }

    fn release_graph() -> PackageGraph {
        PackageGraph {
            dirs: [
                ("release", "release"),
                ("runtime", "spira-runtime"),
                ("gate", "gate"),
            ]
            .iter()
            .map(|(p, d)| (p.to_string(), d.to_string()))
            .collect(),
            deps: std::collections::BTreeMap::new(),
            ..Default::default()
        }
    }

    fn diff_paths(id: &str, paths: &[&str]) -> MemberDiff {
        MemberDiff {
            id: id.into(),
            paths: paths.iter().map(|p| p.to_string()).collect(),
            added: String::new(),
        }
    }

    fn budget6() -> Budget {
        Budget {
            slots: 6,
            maxpar: 2,
        }
    }

    #[test_id(tugna77)]
    #[test]
    fn a_unit_red_in_a_crate_that_reads_a_file_outside_its_dir_ejects_the_member_touching_that_file_and_no_other(
    ) {
        let mut f = Fake::new(|_, _| false);
        f.bisects = true;
        f.filter = Some(release_red_when("m6"));
        let mut ops = Ops {
            graph: Some(release_graph()),
            diffs: vec![
                diff_paths("m1", &["spira-config/src/x.rs"]),
                diff_paths("m2", &["runtime/src/y.rs"]),
                diff_paths("m3", &["testenv/src/z.rs"]),
                diff_paths("m4", &["batcher-cut/src/a.rs", "spira-runtime/src/b.rs"]),
                diff_paths(
                    "m5",
                    &[
                        "queue/src/c.rs",
                        "spira-lint/src/d.rs",
                        "spira-runtime/src/e.rs",
                    ],
                ),
                diff_paths(
                    "m6",
                    &[
                        "spira-runtime/src/f.rs",
                        "spira/conf.d/SPIRA_TASK_MODES",
                        "spira/config-delta.toml",
                    ],
                ),
            ],
            ..Ops::default()
        };
        let members: Vec<Member> = (1..=6).map(|i| member(&format!("m{i}"))).collect();
        let end = attribute_round(&mut f, &mut ops, &corpus(3), members, budget6()).unwrap();
        assert_eq!(
            ops.ejected,
            vec![("m6".to_string(), vec!["unit-tests".to_string()])]
        );
        assert!(!f.probes.is_empty(), "the one mapped suspect is probed");
        let note = &ops.eject_evidence[0].1;
        assert!(note.contains("read by release's tests"), "{note}");
        assert!(
            matches!(end, RoundEnd::Land { ref members, .. } if members.len() == 5),
            "{end:?}"
        );
    }

    #[test_id(tfv4upt)]
    #[test]
    fn a_unit_red_pinned_on_one_member_ejects_it_with_the_failing_test_lines() {
        let mut f = Fake::new(|_, _| false);
        f.bisects = true;
        f.filter = Some(release_red_when("m2"));
        let mut ops = Ops {
            graph: Some(release_graph()),
            diffs: vec![
                diff_paths("m1", &["spira-config/src/x.rs"]),
                diff_paths(
                    "m2",
                    &["spira-runtime/src/f.rs", "spira/conf.d/SPIRA_TASK_MODES"],
                ),
            ],
            ..Ops::default()
        };
        let members: Vec<Member> = (1..=2).map(|i| member(&format!("m{i}"))).collect();
        attribute_round(&mut f, &mut ops, &corpus(3), members, budget6()).unwrap();
        assert_eq!(
            ops.eject_failed,
            vec![("m2".to_string(), vec![RELEASE_FAILING.to_string()])]
        );
    }

    fn two_suspects() -> Ops {
        Ops {
            graph: Some(release_graph()),
            diffs: vec![
                diff_paths("m1", &["spira-config/src/x.rs"]),
                diff_paths("m2", &["spira/conf.d/SPIRA_TASK_MODES"]),
                diff_paths("m3", &["spira/config-delta.d/m3.toml"]),
                diff_paths("m4", &["docs/x.md"]),
            ],
            ..Ops::default()
        }
    }

    #[test_id(tugnq7p)]
    #[test]
    fn two_members_touching_what_the_failing_crate_reads_are_probed_and_only_the_red_one_leaves() {
        let mut f = Fake::new(|_, _| false);
        f.bisects = true;
        f.filter = Some(release_red_when("m2"));
        let mut ops = two_suspects();
        attribute_round(&mut f, &mut ops, &corpus(3), four(), budget6()).unwrap();
        assert_eq!(
            ops.ejected,
            vec![("m2".to_string(), vec!["unit-tests".to_string()])]
        );
        assert!(!f.probes.is_empty(), "the suspects are probed");
        assert_eq!(
            f.probes[0].len(),
            4,
            "the control probe runs the full membership first"
        );
        assert!(
            f.probes[1..]
                .iter()
                .all(|p| p.iter().all(|id| id == "m2" || id == "m3")),
            "only the suspects are probed after it: {:?}",
            f.probes
        );
    }

    #[test_id(t6k4k0s)]
    #[test]
    fn two_suspects_the_probes_cannot_tell_apart_are_not_ejected_on_the_mapping() {
        let mut f = Fake::new(|_, _| false);
        f.bisects = false;
        f.filter = Some(release_red_when("m2"));
        let mut ops = two_suspects();
        let end = attribute_round(&mut f, &mut ops, &corpus(3), four(), budget6()).unwrap();
        assert!(ops.ejected.is_empty(), "{:?}", ops.ejected);
        assert!(
            matches!(end, RoundEnd::Faulted(_)),
            "no verdict from the control probe: {end:?}"
        );
    }

    const SANDBOX_FAILING: [&str; 2] = [
        "FAIL testenv::test_sandbox around_finds_the_cargo_the_gate_path_names_and_binds_its_toolchain_under_a_hidden_home",
        "FAIL testenv::test_sandbox around_without_the_command_on_path_is_no_verdict_and_names_the_path",
    ];

    fn moved_between_runners(
        red_on: Option<&str>,
        green_on: Option<&str>,
        host: Option<bool>,
    ) -> (Fake, Ops, RoundEnd) {
        let mut f = Fake::new(|_, _| false);
        f.bisects = false;
        f.filter = Some(release_red_when("m2"));
        f.prior = Some(FilterRed {
            name: "unit-tests".into(),
            failed: SANDBOX_FAILING.iter().map(|t| t.to_string()).collect(),
            ..Default::default()
        });
        f.prior_runner = red_on.map(String::from);
        f.green_runner = green_on.map(String::from);
        f.host_verdict = host;
        let mut ops = two_suspects();
        let members = vec![member("m1"), member("m2")];
        let end = attribute_round(&mut f, &mut ops, &corpus(3), members, budget6()).unwrap();
        (f, ops, end)
    }

    #[test_id(tbylehh)]
    #[test]
    fn a_unit_red_on_another_runner_than_its_last_green_that_is_green_on_the_host_charges_nobody_and_files_the_difference(
    ) {
        let (f, ops, end) = moved_between_runners(Some("ec2"), Some("host"), Some(true));
        match end {
            RoundEnd::RunnerDifference {
                tests,
                red_on,
                green_on,
            } => {
                assert!(
                    SANDBOX_FAILING.iter().all(|t| tests.iter().any(|x| x == t)),
                    "{tests:?}"
                );
                assert_eq!((red_on.as_str(), green_on.as_str()), ("ec2", "host"));
            }
            other => panic!("{other:?}"),
        }
        assert!(ops.ejected.is_empty(), "{:?}", ops.ejected);
        let [(kind, said)] = &ops.incidents[..] else {
            panic!("{:?}", ops.incidents)
        };
        assert_eq!(kind, "runner-difference");
        let said = said.join(" ");
        assert!(
            said.contains("around_finds_the_cargo")
                && said.contains("around_without_the_command")
                && said.contains("ec2")
                && said.contains("host"),
            "{said}"
        );
        assert_eq!(
            f.host_asked,
            vec![vec!["m1".to_string(), "m2".to_string()]],
            "the control ran once on the host, on the full membership"
        );
    }

    #[test_id(taj3dlo)]
    #[test]
    fn a_unit_red_on_another_runner_whose_host_control_has_no_verdict_faults_naming_both_runners() {
        let (_, ops, end) = moved_between_runners(Some("ec2"), Some("host"), None);
        assert!(ops.ejected.is_empty());
        match end {
            RoundEnd::Faulted(why) => assert!(
                why.contains("gave no verdict twice")
                    && why.contains("ec2")
                    && why.contains("host"),
                "{why}"
            ),
            other => panic!("{other:?}"),
        }
    }

    #[test_id(tj2zzob)]
    #[test]
    fn a_unit_red_on_another_runner_that_is_red_on_the_host_goes_on_attributing_there() {
        let (f, ops, end) = moved_between_runners(Some("ec2"), Some("host"), Some(false));
        assert!(
            !matches!(
                end,
                RoundEnd::RunnerDifference { .. } | RoundEnd::Faulted(_)
            ),
            "{end:?}"
        );
        assert!(
            ops.incidents.iter().all(|(k, _)| k != "runner-difference"),
            "{:?}",
            ops.incidents
        );
        assert!(
            f.host_asked.len() > 1,
            "the probes after the control are asked on the host too: {:?}",
            f.host_asked
        );
    }

    #[test_id(tkkft9t)]
    #[test]
    fn a_unit_red_on_the_runner_of_its_last_green_or_with_either_runner_unrecorded_asks_no_host_probe(
    ) {
        for (red_on, green_on) in [
            (Some("host"), Some("host")),
            (None, Some("host")),
            (Some("ec2"), None),
            (None, None),
        ] {
            let (f, _, end) = moved_between_runners(red_on, green_on, Some(true));
            assert!(
                matches!(end, RoundEnd::Faulted(ref why) if why.contains("gave no verdict twice")),
                "{red_on:?} {green_on:?}: {end:?}"
            );
            assert!(f.host_asked.is_empty(), "{red_on:?} {green_on:?}");
        }
    }

    const SKIP_LINE: &str = "status-level = \"skip\"";

    fn faulted_unit_red_adding(m2: &str, m3: &str) -> (RoundEnd, Ops) {
        let mut f = Fake::new(|_, _| false);
        f.bisects = false;
        f.filter = Some(Box::new(|tree| {
            tree.contains("m2").then(|| FilterRed {
                name: "unit-tests".into(),
                failed: vec![RELEASE_FAILING.to_string()],
                assertion_lines: vec![SKIP_LINE.to_string()],
                ..Default::default()
            })
        }));
        let mut ops = two_suspects();
        for d in ops.diffs.iter_mut() {
            match d.id.as_str() {
                "m2" => d.added = m2.into(),
                "m3" => d.added = m3.into(),
                _ => {}
            }
        }
        let end = attribute_round(&mut f, &mut ops, &corpus(3), four(), budget6()).unwrap();
        (end, ops)
    }

        #[test_id(tyzzbvk)]
        #[test]
    fn a_faulted_control_charges_no_member_though_one_diff_adds_the_assertions_line() {
        let (end, ops) = faulted_unit_red_adding("+other = 1\n", &format!("+{SKIP_LINE}\n"));
        assert!(ops.ejected.is_empty(), "{:?}", ops.ejected);
        assert!(matches!(end, RoundEnd::Faulted(_)), "{end:?}");
    }

    #[test_id(tjmca9t)]
    #[test]
    fn a_faulted_control_charges_no_member_on_a_substring_of_the_assertions_line() {
        let (end, ops) = faulted_unit_red_adding("+status-level = \"skip-all\"\n", "+other = 1\n");
        assert!(ops.ejected.is_empty(), "{:?}", ops.ejected);
        assert!(matches!(end, RoundEnd::Faulted(_)), "{end:?}");
    }

    #[test_id(t334y9p)]
    #[test]
    fn a_faulted_control_with_two_adders_pages_with_each_members_files_and_the_eject_command() {
        let line = format!("+{SKIP_LINE}\n");
        let (end, ops) = faulted_unit_red_adding(&line, &line);
        assert!(ops.ejected.is_empty(), "{:?}", ops.ejected);
        match end {
            RoundEnd::Faulted(why) => {
                assert!(
                    why.contains("spira/conf.d/SPIRA_TASK_MODES")
                        && why.contains("spira/config-delta.d/m3.toml"),
                    "{why}"
                );
                assert!(
                    why.contains("queue round eject b-now <id> repo-x --by concierge --reason"),
                    "{why}"
                );
            }
            other => panic!("{other:?}"),
        }
    }

    #[test_id(tg6ytb2)]
    #[test]
    fn a_control_probe_with_no_verdict_names_each_probes_own_reason_in_the_fault() {
        let mut f = Fake::new(|_, _| false);
        f.bisects = false;
        f.filter = Some(release_red_when("m2"));
        f.faults = vec!["b1 unit [m1,m2]: no round-vm is running".into()];
        let mut ops = two_suspects();
        let end = attribute_round(&mut f, &mut ops, &corpus(3), four(), budget6()).unwrap();
        match end {
            RoundEnd::Faulted(why) => assert!(
                why.contains("gave no verdict twice")
                    && why.contains("b1 unit [m1,m2]: no round-vm is running"),
                "{why}"
            ),
            other => panic!("{other:?}"),
        }
    }

    #[test_id(t68vqvy)]
    #[test]
    fn a_unit_red_no_member_maps_to_runs_the_failing_packages_on_subsets_and_ejects_only_the_red_one(
    ) {
        let mut f = Fake::new(|_, _| false);
        f.bisects = true;
        f.filter = Some(unit_red_when("m3"));
        let mut ops = Ops {
            graph: Some(loom_graph()),
            diffs: vec![
                diff_of("m1", "gate/src/engine.rs"),
                diff_of("m2", "docs/x.md"),
                diff_of("m3", "scripts/odd.sh"),
                diff_of("m4", "gate/src/tests.rs"),
            ],
            ..Ops::default()
        };
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(3),
            four(),
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        assert_eq!(
            ops.ejected,
            vec![("m3".to_string(), vec!["unit-tests".to_string()])]
        );
        assert!(
            !f.probes.is_empty()
                && f.scoped[1..].iter().all(|p| p
                    == &[
                        "loom=factory::tests::a_refused_dwell_blinds",
                        "loom=factory::tests::a_round_open_elsewhere"
                    ]),
            "{:?} {:?}",
            f.probes,
            f.scoped
        );
        let note = &ops.eject_evidence[0].1;
        assert!(
            note.contains("bisected by running member subsets")
                && FAILING.iter().all(|l| note.contains(l)),
            "{note}"
        );
        assert!(
            matches!(end, RoundEnd::Land { ref members, .. } if members.len() == 3),
            "{end:?}"
        );
    }

    #[test_id(tjde81c)]
    #[test]
    fn a_unit_red_the_base_has_too_ejects_nobody_by_list_position() {
        let mut f = Fake::new(|_, _| false);
        f.bisects = true;
        f.filter = Some(Box::new(|_| {
            Some(FilterRed {
                harness: vec![],
                name: "unit-tests".into(),
                named: vec![],
                failed: vec![FAILING[0].to_string()],
                ..Default::default()
            })
        }));
        let mut ops = Ops {
            graph: Some(loom_graph()),
            ..Ops::default()
        };
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(3),
            four(),
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        assert!(ops.ejected.is_empty(), "{:?}", ops.ejected);
        let RoundEnd::BaseRed { base, why } = end else {
            panic!("{end:?}")
        };
        assert_eq!(base, "b4se");
        assert!(why.contains(FAILING[0]), "{why}");
        assert!(why.contains("last change touching it: c0de fixes"), "{why}");
    }

    fn unreached_unit_red(base_red: bool) -> Fake {
        let mut f = Fake::new(|_, _| false);
        f.bisects = true;
        f.filter = Some(Box::new(move |tree| {
            (base_red || !tree.is_empty()).then(|| FilterRed {
                name: "unit-tests".into(),
                failed: vec!["FAIL gate gate::tests::a_test".to_string()],
                ..Default::default()
            })
        }));
        f
    }

    fn unreached_round(f: &mut Fake, members: Vec<Member>) -> (RoundEnd, Ops) {
        let mut ops = Ops {
            graph: Some(loom_graph()),
            ..Ops::default()
        };
        let end = attribute_round(
            f,
            &mut ops,
            &corpus(3),
            members,
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        (end, ops)
    }

    #[test_id(tuy3ejw)]
    #[test]
    fn a_red_no_member_reaches_that_the_base_reproduces_ejects_nobody_for_one_or_two_members() {
        for members in [vec![member("m1")], vec![member("m1"), member("m2")]] {
            let mut f = unreached_unit_red(true);
            let (end, ops) = unreached_round(&mut f, members);
            assert!(ops.ejected.is_empty(), "{:?}", ops.ejected);
            assert!(matches!(end, RoundEnd::BaseRed { .. }), "{end:?}");
            assert!(
                f.scoped.iter().any(|s| s == &["gate=gate::tests::a_test"]),
                "{:?}",
                f.scoped
            );
        }
    }

    #[test_id(tk00lep)]
    #[test]
    fn a_red_no_member_reaches_that_the_base_runs_green_ejects_the_only_member_naming_the_base_run()
    {
        let mut f = unreached_unit_red(false);
        let (end, ops) = unreached_round(&mut f, vec![member("m1")]);
        assert!(matches!(end, RoundEnd::Emptied(_)), "{end:?}");
        assert_eq!(
            ops.ejected,
            vec![("m1".to_string(), vec!["unit-tests".to_string()])]
        );
        assert!(
            ops.eject_evidence
                .iter()
                .any(|(id, l)| id == "m1" && l.contains("ran green on the base")),
            "{:?}",
            ops.eject_evidence
        );
    }

    #[test_id(tgzkg3a)]
    #[test]
    fn an_integration_red_the_base_reproduces_ends_base_red() {
        let mut f = Fake::new(|_, _| false);
        f.bisects = true;
        f.filter = Some(Box::new(|_| {
            Some(FilterRed {
                harness: vec![],
                name: "integration-tests".into(),
                named: vec![],
                failed: vec![FAILING[0].to_string()],
                ..Default::default()
            })
        }));
        let mut ops = Ops {
            graph: Some(loom_graph()),
            ..Ops::default()
        };
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(3),
            four(),
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        assert!(matches!(end, RoundEnd::BaseRed { .. }), "{end:?}");
        assert!(ops.ejected.is_empty());
    }

    #[test_id(tj2l0cq)]
    #[test]
    fn a_filter_red_whose_control_probe_cannot_answer_faults_and_charges_no_one() {
        let mut f = Fake::new(|_, _| false);
        f.filter = Some(Box::new(|_| {
            Some(FilterRed {
                harness: vec![],
                name: "unit-tests".into(),
                named: vec![],
                failed: vec![FAILING[0].to_string()],
                ..Default::default()
            })
        }));
        let mut ops = Ops {
            graph: Some(loom_graph()),
            ..Ops::default()
        };
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(3),
            four(),
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        assert!(matches!(end, RoundEnd::Faulted(_)), "{end:?}");
    }

    #[test_id(tzyz347)]
    #[test]
    fn a_lint_red_naming_one_member_ejects_it_with_that_line_and_certifies_the_rest() {
        let mut f = Fake::new(|_, _| false);
        f.filter = Some(lint_naming("m2"));
        let mut ops = Ops {
            mender_says: BTreeMap::from([("spira-lint".to_string(), returns(&["m2"], "ffx-vocabulary: the banned term is m2's"))]),
            ..Ops::default()
        };
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(3),
            three(),
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        let RoundEnd::Land { members, .. } = end else {
            panic!("{end:?}")
        };
        assert_eq!(
            members.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            vec!["m1", "m3"]
        );
        assert_eq!(
            ops.ejected,
            vec![("m2".to_string(), vec!["spira-lint".to_string()])]
        );
        assert!(
            ops.returned[0].1.contains("ffx-vocabulary"),
            "{:?}",
            ops.returned
        );
        assert!(ops.incidents.is_empty());
        assert_eq!(
            f.main_kind.len(),
            2,
            "the corpus ran again on the survivors"
        );
        assert_eq!(f.main_kind[1], (MainKind::Corpus, corpus(3)));
    }

    #[test_id(taslnvs)]
    #[test]
    fn a_member_stacked_on_the_one_a_lint_red_names_leaves_with_it() {
        let mut f = Fake::new(|_, _| false);
        f.filter = Some(lint_naming("m1"));
        let mut ops = Ops {
            mender_says: BTreeMap::from([("spira-lint".to_string(), returns(&["m1"], "m1's line"))]),
            ..Ops::default()
        };
        let mut ms = three();
        ms[1].stack.insert("m1".into(), "m1-tip".into());
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(3),
            ms,
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        let RoundEnd::Land { members, .. } = end else {
            panic!("{end:?}")
        };
        assert_eq!(
            members.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            vec!["m3"]
        );
        assert_eq!(
            ops.owner_flags,
            vec![("m1".to_string(), true), ("m2".to_string(), false)]
        );
    }

    const E0063: &str = "error[E0063]: missing field `directed` in initializer of `Kind`\n --> lc/src/callers.rs:726:13\n";

    fn md(id: &str, path: &str, added: &str) -> MemberDiff {
        MemberDiff {
            id: id.into(),
            paths: vec![path.into()],
            added: added.into(),
        }
    }

    /// A tree that fails to build while every named member is in it.
    fn broken_by(all: &'static [&'static str]) -> BuildFn {
        Box::new(move |tree| {
            all.iter()
                .all(|m| tree.contains(*m))
                .then(|| E0063.to_string())
        })
    }

    const E0004: &str = "error[E0004]: non-exhaustive patterns: `Alone::Flipped` not covered\n --> batcher/src/x.rs:10:5\n";

    fn run_prior_build(
        prior: &str,
        diffs: Vec<MemberDiff>,
        members: Vec<Member>,
    ) -> (Fake, Ops, RoundEnd) {
        run_prior_build_over(&corpus(3), prior, diffs, members)
    }

    fn run_prior_build_over(
        suites: &[String],
        prior: &str,
        diffs: Vec<MemberDiff>,
        members: Vec<Member>,
    ) -> (Fake, Ops, RoundEnd) {
        run_prior_build_says(suites, prior, diffs, members, BTreeMap::new())
    }

    fn run_prior_build_says(
        suites: &[String],
        prior: &str,
        diffs: Vec<MemberDiff>,
        members: Vec<Member>,
        mender_says: BTreeMap<String, MenderSays>,
    ) -> (Fake, Ops, RoundEnd) {
        let mut f = Fake::new(|_, _| false);
        f.prior_build = Some(prior.to_string());
        f.bisects = true;
        let mut ops = Ops {
            diffs,
            mender_says,
            ..Ops::default()
        };
        let end = attribute_round(
            &mut f,
            &mut ops,
            suites,
            members,
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        (f, ops, end)
    }

    fn workspace_returns(ids: &[&str], diagnosis: &str) -> BTreeMap<String, MenderSays> {
        BTreeMap::from([(WORKSPACE_BUILD.to_string(), returns(ids, diagnosis))])
    }

    #[test_id(tqck1oj)]
    #[test]
    fn a_prior_build_red_at_a_file_one_member_changes_ejects_it_without_a_main_run() {
        let (f, ops, end) = run_prior_build_says(
            &corpus(3),
            E0004,
            vec![
                md("m1", "batcher/src/x.rs", "+x\n"),
                md("m2", "doc/y.md", "+q\n"),
            ],
            vec![member("m1"), member("m2")],
            workspace_returns(&["m1"], "E0004 at x.rs:10 is m1's"),
        );
        let RoundEnd::Land { members, .. } = end else {
            panic!("{end:?}")
        };
        assert_eq!(
            members.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            vec!["m2"]
        );
        assert_eq!(
            ops.ejected,
            vec![("m1".to_string(), vec![WORKSPACE_BUILD.to_string()])]
        );
        assert!(
            ops.returned[0].1.contains("E0004 at x.rs:10 is m1's"),
            "{:?}",
            ops.returned
        );
        assert!(f.main_kind.is_empty(), "{:?}", f.main_kind);
    }

    #[test_id(tp3zy4t)]
    #[test]
    fn a_prior_manifest_error_at_a_file_two_members_change_ejects_the_later_and_lands_the_rest() {
        let prior = "error: duplicate key\n  --> spira-lc/Cargo.toml:44:1\n   |\n44 | libc = \"0.2\"\n   | ^^^^\n";
        let (f, ops, end) = run_prior_build_says(
            &corpus(3),
            prior,
            vec![
                md("m1", "spira-lc/Cargo.toml", "+libc = \"0.2\"\n"),
                md("m2", "spira-lc/Cargo.toml", "+libc = \"0.2\"\n"),
                md("m3", "doc/y.md", "+q\n"),
            ],
            vec![member("m1"), member("m2"), member("m3")],
            workspace_returns(&["m2"], "m2 duplicates m1's libc key"),
        );
        let RoundEnd::Land { members, .. } = end else {
            panic!("{end:?}")
        };
        assert_eq!(
            members.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            vec!["m1", "m3"]
        );
        assert_eq!(
            ops.ejected,
            vec![("m2".to_string(), vec![WORKSPACE_BUILD.to_string()])]
        );
        assert!(f.main_kind.is_empty(), "{:?}", f.main_kind);
    }

        #[test_id(tnc6ppc)]
        #[test]
    fn a_prior_build_red_naming_a_file_no_member_changes_holds_the_round_blocked() {
        let (f, ops, end) = run_prior_build(
            E0004,
            vec![md("m1", "doc/x.md", "+x\n"), md("m2", "doc/y.md", "+q\n")],
            vec![member("m1"), member("m2")],
        );
        assert!(ops.ejected.is_empty(), "{:?}", ops.ejected);
        assert!(matches!(end, RoundEnd::Blocked(_)), "{end:?}");
        assert!(f.main_kind.is_empty(), "{:?}", f.main_kind);
    }

    #[test_id(tftfalw)]
    #[test]
    fn a_prior_build_red_that_is_an_image_build_ejects_the_one_member_changing_the_recipe() {
        let out = "round image build failed\n";
        let (f, ops, end) = run_prior_build_says(
            &corpus(3),
            out,
            vec![
                md("m1", buildattr::RECIPE_PATHS[0], "+x\n"),
                md("m2", "doc/y.md", "+q\n"),
            ],
            vec![member("m1"), member("m2")],
            workspace_returns(&["m1"], "m1 changes the image recipe"),
        );
        assert!(
            matches!(end, RoundEnd::Land { ref members, .. } if members.len() == 1),
            "{end:?}"
        );
        assert_eq!(ops.ejected[0].0, "m1");
        assert!(f.main_kind.is_empty());
    }

    #[test_id(te2hv4y)]
    #[test]
    fn a_one_member_round_with_a_prior_build_red_ejects_it_on_the_first_error() {
        let (f, ops, end) = run_prior_build(E0004, vec![], vec![member("m1")]);
        assert!(matches!(end, RoundEnd::Emptied(_)), "{end:?}");
        assert!(
            ops.eject_evidence[0].1.contains("E0004"),
            "{:?}",
            ops.eject_evidence
        );
        assert!(f.main_kind.is_empty());
    }

    #[test_id(tejpbxu)]
    #[test]
    fn a_prior_build_red_that_names_nobody_with_no_suite_to_rerun_files_the_incident_and_lands_nothing(
    ) {
        let (_, ops, end) = run_prior_build_over(
            &[],
            E0004,
            vec![md("m1", "doc/x.md", "+x\n"), md("m2", "doc/y.md", "+q\n")],
            vec![member("m1"), member("m2")],
        );
        assert!(matches!(end, RoundEnd::Blocked(_)), "{end:?}");
        assert!(ops.ejected.is_empty(), "{:?}", ops.ejected);
        assert_eq!(ops.incidents.len(), 1, "{:?}", ops.incidents);
    }

    #[test_id(t2g0k1s)]
    #[test]
    fn a_prior_build_red_that_ejects_every_member_ends_the_round_emptied() {
        let both = format!("{E0004}{}", E0004.replace("src/x.rs", "src/z.rs"));
        let diffs = vec![
            md("m1", "batcher/src/x.rs", "+x\n"),
            md("m2", "batcher/src/z.rs", "+q\n"),
        ];
        let (_, ops, end) =
            run_prior_build_says(
                &[],
                &both,
                diffs,
                vec![member("m1"), member("m2")],
                workspace_returns(&["m1", "m2"], "each breaks its own file"),
            );
        assert!(matches!(end, RoundEnd::Emptied(_)), "{end:?}");
        assert_eq!(ops.ejected.len(), 2, "{:?}", ops.ejected);
    }

    #[test_id(tjkwood)]
    #[test]
    fn an_image_build_red_that_ejects_the_last_member_ends_the_round_emptied_without_an_incident() {
        let diffs = vec![md("m1", "flake.nix", "+x\n"), md("m2", "doc/y.md", "+q\n")];
        let mut stacked = member("m2");
        stacked.stack.insert("m1".into(), "tip".into());
        let (_, ops, end) = run_prior_build_says(
            &[],
            "round image build 7 failed",
            diffs,
            vec![member("m1"), stacked],
            workspace_returns(&["m1"], "m1 changes the recipe"),
        );
        assert!(matches!(end, RoundEnd::Emptied(_)), "{end:?}");
        assert!(ops.incidents.is_empty(), "{:?}", ops.incidents);
    }

    #[test_id(tx1poyt)]
    #[test]
    fn a_workspace_build_red_at_a_file_one_member_touches_ejects_it_and_recuts_without_a_pause() {
        let mut f = Fake::new(|_, _| false);
        f.compiler = Some(broken_by(&["m2"]));
        let mut ops = Ops {
            mender_says: BTreeMap::from([(WORKSPACE_BUILD.to_string(), returns(&["m2"], "callers.rs:726 lacks the field"))]),
            diffs: vec![
                md("m1", "doc/x.md", "+p\n"),
                md("m2", "lc/src/callers.rs", "+x\n"),
                md("m3", "doc/y.md", "+q\n"),
            ],
            ..Ops::default()
        };
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(3),
            three(),
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        let RoundEnd::Land { members, .. } = end else {
            panic!("{end:?}")
        };
        assert_eq!(
            members.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            vec!["m1", "m3"]
        );
        assert_eq!(
            ops.ejected,
            vec![("m2".to_string(), vec![WORKSPACE_BUILD.to_string()])]
        );
        assert!(
            ops.returned[0].1.contains("callers.rs:726"),
            "{:?}",
            ops.returned
        );
        assert!(
            ops.incidents.is_empty(),
            "a mapped build red writes no pause: {:?}",
            ops.incidents
        );
    }

    #[test_id(tlcmcs8)]
    #[test]
    fn a_merged_config_delta_that_does_not_apply_ejects_the_member_whose_merge_breaks_it() {
        let mut f = Fake::new(|_, _| false);
        f.bisects = true;
        f.compiler = Some(Box::new(|tree| {
            tree.contains("m2").then(|| {
                format!(
                    "round-vm: {} — the head's config delta does not apply on the merged tree\n",
                    buildattr::CONFIG_DELTA_RED
                )
            })
        }));
        let mut ops = Ops::default();
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(3),
            three(),
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        assert_eq!(land_ids(end), vec!["m1", "m3"]);
        assert_eq!(
            ops.ejected,
            vec![("m2".to_string(), vec![CONFIG_DELTA.to_string()])]
        );
        assert!(ops.incidents.is_empty(), "{:?}", ops.incidents);
    }

    const IMAGE_RED: &str = "build-error: round image build 42553374751 failed at build / Build, image and tag\nround image setup failed rc=1\n";

    fn image_broken_while(culprit: &'static str) -> BuildFn {
        Box::new(move |tree| tree.contains(culprit).then(|| IMAGE_RED.to_string()))
    }

    const ABORT: &str = "round-vm: PHASE-FAILED phase=suites rc=134\nround-vm run: the remote runner exited 134, outside testenv's contract (0-4) — no verdict";

    #[test_id(thp58j4)]
    #[test]
    fn testenv_killed_by_a_signal_ejects_the_one_member_that_changes_the_round_vm() {
        let mut f = Fake::new(|_, _| false);
        f.aborts_with = Some(("m2".into(), ABORT.into()));
        let mut ops = Ops {
            mender_says: BTreeMap::from([(RUNNER_ABORT.to_string(), returns(&["m2"], "m2 changes the round vm and testenv dies rc=134"))]),
            diffs: vec![
                md("m1", "doc/x.md", "+p\n"),
                md("m2", "round-vm/src/run.rs", "+x\n"),
                md("m3", "doc/y.md", "+q\n"),
            ],
            ..Ops::default()
        };
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(3),
            three(),
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        assert_eq!(land_ids(end), vec!["m1", "m3"]);
        assert_eq!(
            ops.ejected,
            vec![("m2".to_string(), vec![RUNNER_ABORT.to_string()])]
        );
        assert!(
            ops.returned[0].1.contains("rc=134"),
            "{:?}",
            ops.returned
        );
    }

    #[test_id(t8t6kz7)]
    #[test]
    fn a_pass_that_found_the_base_moved_rebuilds_once_on_the_new_base_and_lands() {
        let mut f = Fake::new(|_, _| false);
        f.fails_once = Some(format!("{BASE_MOVED}aaa to bbb by 1234abc land sp-z — the pass built a tree the round was not cut for, not a harness fault"));
        let mut ops = Ops {
            moves: vec!["bbb".into()],
            ..Ops::default()
        };
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(3),
            three(),
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        assert_eq!(land_ids(end), vec!["m1", "m2", "m3"]);
        assert_eq!(
            f.bases,
            vec!["bbb".to_string()],
            "the runner builds on the new base"
        );
        assert!(ops.ejected.is_empty() && ops.incidents.is_empty());
    }

    #[test_id(tf7skey)]
    #[test]
    fn a_base_that_moved_again_after_the_one_rebuild_is_an_error_not_a_loop() {
        let mut f = Fake::new(|_, _| false);
        let moved = format!("{BASE_MOVED}aaa to bbb by 1234abc land sp-z");
        f.fails_once = Some(moved.clone());
        let mut ops = Ops {
            moves: vec!["bbb".into()],
            ..Ops::default()
        };
        struct Twice(Fake, String);
        impl RoundRunner for Twice {
            fn set_members(&mut self, m: &[Member]) {
                self.0.set_members(m)
            }
            fn set_base(&mut self, sha: &str) {
                self.0.set_base(sha);
                self.0.fails_once = Some(self.1.clone());
            }
            fn start_main(&mut self, k: MainKind, s: &[String]) -> Result<(), String> {
                self.0.start_main(k, s)
            }
            fn poll_main(&mut self) -> Result<MainPoll, String> {
                self.0.poll_main()
            }
            fn stop_main(&mut self) -> Result<(), String> {
                self.0.stop_main()
            }
            fn launch(&mut self, j: &Job) -> Result<(), String> {
                self.0.launch(j)
            }
            fn poll_jobs(&mut self) -> Vec<(u64, JobResult)> {
                self.0.poll_jobs()
            }
            fn now(&self) -> u64 {
                self.0.now()
            }
            fn wait(&mut self) {
                self.0.wait()
            }
        }
        let mut twice = Twice(f, moved);
        let err = attribute_round(
            &mut twice,
            &mut ops,
            &corpus(3),
            three(),
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap_err();
        assert!(err.starts_with(BASE_MOVED), "{err}");
    }

    const UNDECLARED: &str = "round-vm: harness fault — install failed\ntestenv container: SPIRA_X_SECS is not declared: the config has no x_secs — every key is required; refusing";

    #[test_id(tzvpxnn)]
    #[test]
    fn an_undeclared_key_fault_ejects_the_member_whose_diff_retires_a_config_key_with_the_fault_lines(
    ) {
        let mut f = Fake::new(|_, _| false);
        f.aborts_with = Some(("m2".into(), UNDECLARED.into()));
        let mut ops = Ops {
            mender_says: BTreeMap::from([(CONFIG_FAULT.to_string(), returns(&["m2"], "m2 retires x_secs; SPIRA_X_SECS is not declared"))]),
            config_changes: vec![("m2".into(), "retires x_secs".into())],
            ..Ops::default()
        };
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(3),
            three(),
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        assert_eq!(land_ids(end), vec!["m1", "m3"]);
        assert_eq!(
            ops.ejected,
            vec![("m2".to_string(), vec![CONFIG_FAULT.to_string()])]
        );
        assert!(
            ops.returned[0].1.contains("retires x_secs")
                && ops.returned[0]
                    .1
                    .contains("SPIRA_X_SECS is not declared"),
            "{:?}",
            ops.returned
        );
    }

    #[test_id(tt1hyts)]
    #[test]
    fn an_undeclared_key_fault_with_no_member_changing_a_key_stays_a_harness_fault() {
        let mut f = Fake::new(|_, _| false);
        f.aborts_with = Some(("m2".into(), UNDECLARED.into()));
        let mut ops = Ops::default();
        let err = attribute_round(
            &mut f,
            &mut ops,
            &corpus(3),
            three(),
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap_err();
        assert!(
            err.contains("harness fault") && ops.ejected.is_empty(),
            "{err}"
        );
    }

    #[test_id(tdg7d4f)]
    #[test]
    fn a_member_that_leaves_for_a_runner_abort_takes_the_suite_it_adds_out_of_the_next_corpus() {
        let mut f = Fake::new(|_, _| false);
        f.added_by = adds("test-01.sh", &["m2"]);
        f.aborts_with = Some(("m2".into(), ABORT.into()));
        let mut ops = Ops {
            mender_says: BTreeMap::from([(RUNNER_ABORT.to_string(), returns(&["m2"], "m2 changes round-vm"))]),
            adds: adds("test-01.sh", &["m2"]),
            diffs: vec![
                md("m1", "doc/x.md", "+p\n"),
                md("m2", "round-vm/src/run.rs", "+x\n"),
                md("m3", "doc/y.md", "+q\n"),
            ],
            ..Ops::default()
        };
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(3),
            three(),
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        assert_eq!(land_ids(end), vec!["m1", "m3"]);
    }

        #[test_id(ts86rgo)]
        #[test]
    fn testenv_killed_by_a_signal_with_no_or_several_runner_touching_members_and_an_unsure_mender_blocks_the_round()
    {
        for diffs in [
            vec![md("m1", "doc/x.md", "+p\n")],
            vec![
                md("m1", "round-vm/a.rs", "+p\n"),
                md("m2", "testenv/b.rs", "+p\n"),
            ],
        ] {
            let mut f = Fake::new(|_, _| false);
            f.aborts_with = Some(("m1".into(), ABORT.into()));
            let mut ops = Ops {
                diffs,
                ..Ops::default()
            };
            let end = attribute_round(
                &mut f,
                &mut ops,
                &corpus(3),
                three(),
                Budget {
                    slots: 6,
                    maxpar: 2,
                },
            )
            .unwrap();
            assert!(matches!(&end, RoundEnd::Blocked(why) if why.contains("rc=134")), "{end:?}");
            assert!(ops.ejected.is_empty());
        }
    }

    #[test_id(t79vpvx)]
    #[test]
    fn a_testenv_abort_no_member_touches_the_runner_for_ejects_the_member_whose_tree_alone_aborts_it(
    ) {
        let mut f = Fake::new(|_, _| false);
        f.aborts_with = Some(("m2".into(), ABORT.into()));
        f.bisects = true;
        let mut ops = Ops {
            diffs: vec![
                md("m1", "doc/x.md", "+p\n"),
                md("m2", "doc/z.md", "+x\n"),
                md("m3", "doc/y.md", "+q\n"),
            ],
            ..Ops::default()
        };
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(3),
            three(),
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        assert_eq!(land_ids(end), vec!["m1", "m3"]);
        assert_eq!(
            ops.ejected,
            vec![("m2".to_string(), vec![RUNNER_ABORT.to_string()])]
        );
        assert_eq!(ops.owner_flags, vec![("m2".to_string(), true)]);
        assert!(
            ops.eject_evidence[0].1.contains("rc=134")
                && ops.eject_evidence[0].1.contains("bisected"),
            "{:?}",
            ops.eject_evidence
        );
        assert!(ops.judged.is_empty() && ops.incidents.is_empty());
    }

    #[test_id(tuyh0t1)]
    #[test]
    fn a_testenv_abort_several_members_touch_the_runner_for_is_bisected_to_the_member_that_aborts_it(
    ) {
        let mut f = Fake::new(|_, _| false);
        f.aborts_with = Some(("m3".into(), ABORT.into()));
        f.bisects = true;
        let mut ops = Ops {
            diffs: vec![
                md("m1", "round-vm/a.rs", "+p\n"),
                md("m2", "testenv/b.rs", "+p\n"),
                md("m3", "doc/y.md", "+q\n"),
            ],
            ..Ops::default()
        };
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(3),
            three(),
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        assert_eq!(land_ids(end), vec!["m1", "m2"]);
        assert_eq!(
            ops.ejected,
            vec![("m3".to_string(), vec![RUNNER_ABORT.to_string()])]
        );
    }

    #[test_id(tffwrc1)]
    #[test]
    fn a_testenv_abort_in_a_one_member_round_ejects_that_member_without_a_probe() {
        let mut f = Fake::new(|_, _| false);
        f.aborts_with = Some(("m1".into(), ABORT.into()));
        let mut ops = Ops::default();
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(3),
            vec![member("m1")],
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        assert!(matches!(end, RoundEnd::Emptied(_)), "{end:?}");
        assert_eq!(ops.owner_flags, vec![("m1".to_string(), true)]);
        assert!(f.probes.is_empty());
    }

    #[test_id(t48atj1)]
    #[test]
    fn an_abandoned_round_ends_within_one_poll_and_launches_no_further_leg() {
        let mut f = Fake::new(breaks("m2", "test-00.sh"));
        f.maxpar = 4;
        f.dur.insert("test-00.sh".into(), 2);
        f.abandoned_at = Some(1);
        let mut ops = Ops::default();
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(40),
            three(),
            Budget {
                slots: 6,
                maxpar: 4,
            },
        )
        .unwrap();
        assert_eq!(end, RoundEnd::Abandoned);
        assert!(f.t <= 2, "ended at t={}, abandoned at t=1", f.t);
        assert!(f.jobs.is_empty(), "no attribution job launched");
        assert_eq!(f.main_kind.len(), 1);
        assert_eq!(f.stopped, 1, "the running leg was stopped");
        assert!(ops.ejected.is_empty() && ops.recorded.is_empty());
    }

    #[test_id(tz45sty)]
    #[test]
    fn a_round_abandoned_while_its_image_build_is_retried_starts_no_second_run() {
        let mut f = Fake::new(|_, _| false);
        f.compiler = Some(Box::new(|_| Some(IMAGE_RED.to_string())));
        f.abandoned_after_starts = Some(1);
        let mut ops = Ops::default();
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(8),
            three(),
            Budget {
                slots: 4,
                maxpar: 2,
            },
        )
        .unwrap();
        assert_eq!(end, RoundEnd::Abandoned);
        assert_eq!(f.main_kind.len(), 1, "the retry leg never started");
        assert!(ops.incidents.is_empty(), "an abandoned round files nothing");
    }

    #[test_id(tpeqjp4)]
    #[test]
    fn a_runner_fault_on_an_abandoned_round_is_not_probed_for_a_culprit() {
        let mut f = Fake::new(|_, _| false);
        f.aborts_with = Some(("m1".into(), "testenv died on a signal".into()));
        f.bisects = true;
        f.abandoned_after_starts = Some(1);
        let mut ops = Ops::default();
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(8),
            three(),
            Budget {
                slots: 4,
                maxpar: 2,
            },
        )
        .unwrap();
        assert_eq!(end, RoundEnd::Abandoned);
        assert!(f.probes.is_empty(), "no probe leg launched");
    }

    #[test_id(twgwmuy)]
    #[test]
    fn an_image_build_red_ejects_the_one_member_whose_diff_touches_the_image_recipe_without_a_pause(
    ) {
        let mut f = Fake::new(|_, _| false);
        f.compiler = Some(image_broken_while("m2"));
        let mut ops = Ops {
            mender_says: BTreeMap::from([(WORKSPACE_BUILD.to_string(), returns(&["m2"], "setup-attempt.sh breaks the image build"))]),
            diffs: vec![
                md("m1", "doc/x.md", "+p\n"),
                md("m2", "round-vm/setup-attempt.sh", "+x\n"),
                md("m3", "doc/y.md", "+q\n"),
            ],
            ..Ops::default()
        };
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(3),
            three(),
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        assert_eq!(land_ids(end), vec!["m1", "m3"]);
        assert_eq!(
            ops.ejected,
            vec![("m2".to_string(), vec![WORKSPACE_BUILD.to_string()])]
        );
        assert!(
            ops.returned[0]
                .1
                .contains("setup-attempt.sh breaks the image build"),
            "{:?}",
            ops.returned
        );
        assert!(ops.incidents.is_empty(), "{:?}", ops.incidents);
    }

    #[test_id(taji26r)]
    #[test]
    fn an_image_build_red_no_member_touches_the_recipe_for_is_retried_once_then_filed() {
        let mut f = Fake::new(|_, _| false);
        f.compiler = Some(image_broken_while("m1"));
        let mut ops = Ops {
            diffs: vec![md("m1", "doc/x.md", "+p\n")],
            ..Ops::default()
        };
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(3),
            three(),
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        assert!(matches!(end, RoundEnd::Blocked(_)), "{end:?}");
        assert_eq!(f.main_kind.len(), 2, "one retry of the same members");
        assert!(ops.ejected.is_empty());
        assert_eq!(
            ops.incidents,
            vec![(
                "workspace-build".to_string(),
                vec![WORKSPACE_BUILD.to_string()]
            )]
        );
    }

    #[test_id(tjiwavt)]
    #[test]
    fn an_image_build_red_with_two_recipe_touching_members_ejects_neither_and_files() {
        let mut f = Fake::new(|_, _| false);
        f.compiler = Some(image_broken_while("m1"));
        let mut ops = Ops {
            diffs: vec![
                md("m1", "flake.nix", "+a\n"),
                md("m2", "rust-toolchain.toml", "+b\n"),
            ],
            ..Ops::default()
        };
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(3),
            three(),
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        assert!(matches!(end, RoundEnd::Blocked(_)), "{end:?}");
        assert!(ops.ejected.is_empty());
        assert_eq!(ops.incidents.len(), 1);
    }

    #[test_id(tjweeii)]
    #[test]
    fn an_image_build_red_whose_recipe_toucher_is_the_only_member_ejects_it_and_files() {
        let mut f = Fake::new(|_, _| false);
        f.compiler = Some(image_broken_while("m1"));
        let mut ops = Ops {
            diffs: vec![md("m1", "flake.nix", "+a\n")],
            ..Ops::default()
        };
        let only = vec![three()[0].clone()];
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(3),
            only,
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        assert!(matches!(end, RoundEnd::Blocked(_)), "{end:?}");
        assert_eq!(ops.ejected.len(), 1);
    }

    #[test_id(tfdo6bq)]
    #[test]
    fn an_image_build_red_that_clears_on_the_retry_lands_every_member() {
        let mut f = Fake::new(|_, _| false);
        let tried = std::cell::Cell::new(false);
        f.compiler = Some(Box::new(move |_| {
            (!tried.replace(true)).then(|| IMAGE_RED.to_string())
        }));
        let mut ops = Ops {
            diffs: vec![md("m1", "doc/x.md", "+p\n")],
            ..Ops::default()
        };
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(3),
            three(),
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        assert_eq!(land_ids(end), vec!["m1", "m2", "m3"]);
        assert!(ops.ejected.is_empty() && ops.incidents.is_empty());
    }

        #[test_id(tknkrfo)]
        #[test]
    fn a_workspace_build_red_two_members_cause_with_unrunnable_probes_ejects_and_sequences_nobody_when_the_mender_is_unsure() {
        let mut f = Fake::new(|_, _| false);
        f.compiler = Some(broken_by(&["m1", "m2"]));
        let mut ops = Ops {
            diffs: vec![
                md("m1", "lc/src/events.rs", "+    directed: bool,\n"),
                md("m2", "lc/src/callers.rs", "+    Kind::Claim { x: 1 }\n"),
                md("m3", "doc/y.md", "+q\n"),
            ],
            ..Ops::default()
        };
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(3),
            three(),
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        assert!(matches!(end, RoundEnd::Faulted(_)), "{end:?}");
        assert!(ops.ejected.is_empty() && ops.sequenced.is_empty(), "{:?}", ops.ejected);
        assert_eq!(ops.asked_menders, vec![WORKSPACE_BUILD.to_string()]);
    }

    fn unmapped_build_red(broken: &'static [&'static str], n: usize) -> (Fake, Ops) {
        let mut f = Fake::new(|_, _| false);
        f.compiler = Some(broken_by(broken));
        f.bisects = true;
        let ops = Ops {
            diffs: (1..=n)
                .map(|i| md(&format!("m{i}"), "doc/x.md", "+p\n"))
                .collect(),
            ..Ops::default()
        };
        (f, ops)
    }

    fn land_ids(end: RoundEnd) -> Vec<String> {
        let RoundEnd::Land { members, .. } = end else {
            panic!("{end:?}")
        };
        members.iter().map(|m| m.id.clone()).collect()
    }

    #[test_id(txnht4t)]
    #[test]
    fn an_unmapped_workspace_build_red_that_one_member_breaks_alone_ejects_that_member_by_bisection(
    ) {
        let (mut f, mut ops) = unmapped_build_red(&["m2"], 3);
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(3),
            three(),
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        assert_eq!(land_ids(end), vec!["m1", "m3"]);
        assert_eq!(
            ops.ejected,
            vec![("m2".to_string(), vec![WORKSPACE_BUILD.to_string()])]
        );
        assert!(
            ops.eject_evidence[0].1.contains("bisected"),
            "{:?}",
            ops.eject_evidence
        );
        assert!(ops.incidents.is_empty(), "{:?}", ops.incidents);
    }

    #[test_id(tyuigu4)]
    #[test]
    fn an_unmapped_workspace_build_red_that_only_a_pair_breaks_holds_the_later_member_behind_the_earlier(
    ) {
        let (mut f, mut ops) = unmapped_build_red(&["m1", "m3"], 3);
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(3),
            three(),
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        assert_eq!(land_ids(end), vec!["m1", "m2"]);
        assert_eq!(
            ops.sequenced,
            vec![("m3".to_string(), vec!["m1".to_string()])]
        );
        assert!(
            ops.eject_evidence[0]
                .1
                .contains("fails to build only with m1 merged"),
            "{:?}",
            ops.eject_evidence
        );
        assert!(ops.incidents.is_empty(), "{:?}", ops.incidents);
    }

    #[test_id(t1woxxo)]
    #[test]
    fn an_unmapped_workspace_build_red_that_needs_three_members_is_still_filed() {
        let (mut f, mut ops) = unmapped_build_red(&["m1", "m2", "m3"], 3);
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(3),
            three(),
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        assert!(matches!(end, RoundEnd::Blocked(_)), "{end:?}");
        assert_eq!(
            ops.incidents,
            vec![(
                "workspace-build".to_string(),
                vec![WORKSPACE_BUILD.to_string()]
            )]
        );
        assert!(ops.ejected.is_empty() && ops.sequenced.is_empty());
    }

    #[test_id(t34zbsd)]
    #[test]
    fn a_workspace_build_red_whose_probes_could_not_run_faults_the_round_and_files_no_incident() {
        let (mut f, mut ops) = unmapped_build_red(&["m1"], 3);
        f.bisects = false;
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(3),
            three(),
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        assert!(
            matches!(&end, RoundEnd::Faulted(why) if why.contains("b1 workspace: rc 2") && why.contains("no member charged")),
            "{end:?}"
        );
        assert!(ops.incidents.is_empty(), "{:?}", ops.incidents);
        assert!(ops.ejected.is_empty() && ops.sequenced.is_empty());
    }

    #[test_id(tqa7das)]
    #[test]
    fn bisecting_an_unmapped_workspace_build_red_builds_few_subsets() {
        let (mut f, mut ops) = unmapped_build_red(&["m7"], 8);
        let ms: Vec<Member> = (1..=8)
            .map(|i| Member {
                id: format!("m{i}"),
                ..three()[0].clone()
            })
            .collect();
        attribute_round(
            &mut f,
            &mut ops,
            &corpus(3),
            ms,
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        assert_eq!(
            ops.ejected.iter().map(|e| e.0.as_str()).collect::<Vec<_>>(),
            vec!["m7"]
        );
        assert!(f.probes.len() <= 4, "{:?}", f.probes);
    }

    #[test_id(tmw62yi)]
    #[test]
    fn bisecting_an_unmapped_pair_in_eight_members_builds_at_most_two_searches_and_a_check() {
        let (mut f, mut ops) = unmapped_build_red(&["m2", "m7"], 8);
        let ms: Vec<Member> = (1..=8)
            .map(|i| Member {
                id: format!("m{i}"),
                ..three()[0].clone()
            })
            .collect();
        attribute_round(
            &mut f,
            &mut ops,
            &corpus(3),
            ms,
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        assert_eq!(
            ops.sequenced,
            vec![("m7".to_string(), vec!["m2".to_string()])]
        );
        assert!(f.probes.len() <= 9, "{:?}", f.probes);
    }

    fn unit_red_together(culprits: &'static [&'static str]) -> FilterFn {
        Box::new(move |tree| {
            culprits
                .iter()
                .all(|c| tree.contains(*c))
                .then(|| FilterRed {
                    harness: vec![],
                    name: "unit-tests".into(),
                    named: vec![],
                    failed: vec![],
                    ..Default::default()
                })
        })
    }

    #[test_id(tlcp4uc)]
    #[test]
    fn a_unit_test_red_only_a_pair_causes_holds_the_later_member_behind_the_earlier_and_lands_the_rest(
    ) {
        let mut f = Fake::new(|_, _| false);
        f.filter = Some(unit_red_together(&["m1", "m2"]));
        f.bisects = true;
        let mut ops = Ops::default();
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(3),
            vec![member("m1"), member("m2")],
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        assert_eq!(land_ids(end), vec!["m1"]);
        assert_eq!(
            ops.sequenced,
            vec![("m2".to_string(), vec!["m1".to_string()])]
        );
        assert!(
            ops.eject_evidence[0].1.contains("red only with m1"),
            "{:?}",
            ops.eject_evidence
        );
        assert!(ops.incidents.is_empty(), "{:?}", ops.incidents);
    }

    #[test_id(ta0d88b)]
    #[test]
    fn a_filter_red_whose_culprit_is_a_round_commit_is_a_harness_fault_that_charges_no_member() {
        let sha = "488e83c393bf";
        let line = format!("member=commit {sha} round: fold 1 config delta fragment(s) into spira/config-delta.toml config-delta-folded: edited by this branch");
        let mut f = Fake::new(|_, _| false);
        f.runs_alone = true;
        f.filter = Some(Box::new(move |_| {
            Some(FilterRed {
                name: "spira-lint".into(),
                named: vec![],
                failed: vec![],
                harness: vec![line.clone()],
                ..Default::default()
            })
        }));
        let mut ops = Ops::default();
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(3),
            three(),
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        match end {
            RoundEnd::Faulted(why) => assert!(
                why.contains("harness fault")
                    && why.contains("config-delta-folded")
                    && why.contains(sha),
                "{why}"
            ),
            other => panic!("{other:?}"),
        }
        assert!(ops.ejected.is_empty(), "{:?}", ops.ejected);
        assert_eq!(
            ops.incidents.first().map(|(k, _)| k.as_str()),
            Some("harness"),
            "{:?}",
            ops.incidents
        );
        assert!(f.probes.is_empty(), "{:?}", f.probes);
    }

    #[test_id(t2io1la)]
    #[test]
    fn a_prior_red_whose_culprit_is_a_round_commit_is_a_harness_fault_that_charges_no_member() {
        let sha = "488e83c393bf";
        let line = format!("member=commit {sha} round: fold 1 config delta fragment(s) into spira/config-delta.toml config-delta-folded: edited by this branch");
        let mut f = Fake::new(|_, _| false);
        f.runs_alone = true;
        f.prior = Some(FilterRed {
            name: "spira-lint".into(),
            named: vec![],
            failed: vec![],
            harness: vec![line],
            ..Default::default()
        });
        let mut ops = Ops::default();
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(3),
            three(),
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        match end {
            RoundEnd::Faulted(why) => assert!(
                why.contains("harness fault")
                    && why.contains("config-delta-folded")
                    && why.contains(sha),
                "{why}"
            ),
            other => panic!("{other:?}"),
        }
        assert!(ops.ejected.is_empty(), "{:?}", ops.ejected);
        assert_eq!(
            ops.incidents.first().map(|(k, _)| k.as_str()),
            Some("harness"),
            "{:?}",
            ops.incidents
        );
        assert!(f.probes.is_empty(), "{:?}", f.probes);
    }

    #[test_id(tv8ocdy)]
    #[test]
    fn a_filter_red_ejection_carries_what_the_red_probe_printed() {
        let mut f = Fake::new(|_, _| false);
        f.filter = Some(unit_red_together(&["m2"]));
        f.bisects = true;
        f.probe_said = "fence-run: callers.rs:726: retires x_secs".into();
        let mut ops = Ops::default();
        attribute_round(
            &mut f,
            &mut ops,
            &corpus(3),
            three(),
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        let note = &ops.eject_evidence[0].1;
        assert!(
            note.contains("with only m2 merged") && note.contains("callers.rs:726: retires x_secs"),
            "{note}"
        );
    }

    #[test_id(tnynlka)]
    #[test]
    fn a_base_red_filter_end_names_where_the_base_probe_kept_its_output() {
        let mut f = Fake::new(|_, _| false);
        f.filter = Some(Box::new(|_| {
            Some(FilterRed {
                harness: vec![],
                name: "unit-tests".into(),
                named: vec![],
                failed: vec!["FAIL spira-lc::bin/spira-lc a::b".into()],
                ..Default::default()
            })
        }));
        f.bisects = true;
        f.probe_kept = "r-1/probes/b1".into();
        let mut ops = Ops::default();
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(3),
            three(),
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        let text = format!("{end:?} {:?} {:?}", ops.incidents, ops.eject_evidence);
        assert!(text.contains("base red; output: r-1/probes/b1"), "{text}");
    }

    #[test_id(tqmd046)]
    #[test]
    fn an_ejection_carries_the_probe_of_that_member_alone_and_only_the_tail_of_a_long_one() {
        let said = vec![
            (
                vec!["m1".to_string(), "m2".to_string()],
                "pair output".to_string(),
            ),
            (
                vec!["m2".to_string()],
                format!("{}tail-é", "x".repeat(MAX_PROBE_OUTPUT * 2)),
            ),
            (vec!["m3".to_string()], "last output".to_string()),
        ];
        let eject = |id: &str| Action::Eject {
            id: id.into(),
            line: "red".into(),
        };
        let got = with_probe_output(vec![eject("m2"), eject("m9")], &said);
        let Action::Eject { line, .. } = &got[0] else {
            panic!()
        };
        assert!(
            line.starts_with("red\n")
                && line.ends_with("tail-é")
                && line.len() <= 4 + MAX_PROBE_OUTPUT + 1,
            "{}",
            line.len()
        );
        let Action::Eject { line, .. } = &got[1] else {
            panic!()
        };
        assert_eq!(
            line, "red\nlast output",
            "a member never probed alone gets the last red probe"
        );
    }

    #[test_id(t5sj4sf)]
    #[test]
    fn a_unit_test_red_one_member_causes_alone_ejects_that_member() {
        let mut f = Fake::new(|_, _| false);
        f.filter = Some(unit_red_together(&["m2"]));
        f.bisects = true;
        let mut ops = Ops::default();
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(3),
            three(),
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        assert_eq!(land_ids(end), vec!["m1", "m3"]);
        assert_eq!(
            ops.ejected,
            vec![("m2".to_string(), vec!["unit-tests".to_string()])]
        );
        assert!(ops.incidents.is_empty(), "{:?}", ops.incidents);
    }

    #[test_id(tdtcnoq)]
    #[test]
    fn a_unit_test_red_that_does_not_reproduce_on_the_lone_first_member_is_filed_not_a_panic() {
        let seen = std::cell::Cell::new(0);
        let mut f = Fake::new(|_, _| false);
        f.filter = Some(Box::new(move |_| {
            seen.set(seen.get() + 1);
            (seen.get() == 1).then(|| FilterRed {
                harness: vec![],
                name: "unit-tests".into(),
                named: vec![],
                failed: vec![],
                ..Default::default()
            })
        }));
        f.bisects = true;
        let mut ops = Ops::default();
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(3),
            three(),
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        assert!(matches!(end, RoundEnd::Blocked(_)), "{end:?}");
    }

    const FLIP_UNIT: &str = "FAIL loom factory::tests::a::t0facta";

    fn flip_red(failed: &[&str]) -> FilterRed {
        FilterRed {
            harness: vec![],
            name: "unit-tests".into(),
            named: vec![],
            failed: failed.iter().map(|l| l.to_string()).collect(),
            ..Default::default()
        }
    }

    fn red_once_on_the_whole_tree(red: FilterRed) -> FilterFn {
        let fired = std::cell::Cell::new(false);
        Box::new(move |tree| (tree.len() == 3 && !fired.replace(true)).then(|| red.clone()))
    }

    const RECUR: &str = "FAIL spira-config runes::tests::a";

    fn pair_red() -> FilterFn {
        Box::new(|tree| (tree.contains("m3") && tree.len() >= 3).then(|| flip_red(&[RECUR])))
    }

    fn prior_red_of(failed: &[&str], tips: &[(&str, &str)]) -> UnnamedRed {
        UnnamedRed {
            filter: "unit-tests".into(),
            failed: failed.iter().map(|l| l.to_string()).collect(),
            batch: "b-prior".into(),
            members: tips
                .iter()
                .map(|(i, t)| (i.to_string(), t.to_string()))
                .collect(),
        }
    }

    fn recur_round(prior: UnnamedRed, red: FilterFn) -> (RoundEnd, Ops) {
        let mut f = Fake::new(|_, _| false);
        f.filter = Some(red);
        f.bisects = true;
        let mut ops = Ops {
            unnamed: Some(prior),
            ..Ops::default()
        };
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(4),
            four(),
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        (end, ops)
    }

    fn tip(id: &str) -> String {
        member(id).tip
    }

    #[test_id(th9dqk1)]
    #[test]
    fn a_red_recurring_on_the_same_tests_ejects_the_member_whose_removal_turns_the_round_green() {
        let prior = prior_red_of(&[RECUR], &[("m2", &tip("m2")), ("m3", &tip("m3"))]);
        let (end, ops) = recur_round(prior, pair_red());
        assert_eq!(land_ids(end), vec!["m1", "m2", "m4"]);
        assert_eq!(ops.ejected.len(), 1, "{:?}", ops.ejected);
        let (id, note) = &ops.eject_evidence[0];
        assert_eq!(id, "m3");
        assert!(
            note.contains("b-prior") && note.contains("b-now") && note.contains("green without it"),
            "{note}"
        );
    }

    #[test_id(to4e2st)]
    #[test]
    fn a_red_whose_failing_tests_differ_from_the_kept_red_blocks_and_replaces_the_record() {
        let prior = prior_red_of(&["FAIL other x"], &[("m2", &tip("m2")), ("m3", &tip("m3"))]);
        let (end, ops) = recur_round(prior, pair_red());
        assert!(matches!(end, RoundEnd::Unconverged { .. }), "{end:?}");
        let kept = ops.unnamed.unwrap();
        assert_eq!(kept.failed, vec![RECUR.to_string()]);
        assert_eq!(kept.batch, "b-now");
    }

    #[test_id(tfgmf0f)]
    #[test]
    fn a_member_whose_tip_changed_since_the_kept_red_is_not_a_recurring_member() {
        let prior = prior_red_of(&[RECUR], &[("m2", &tip("m2")), ("m3", "other-tip")]);
        let (end, _) = recur_round(prior, pair_red());
        assert!(matches!(end, RoundEnd::Unconverged { .. }), "{end:?}");
    }

    #[test_id(tofpfyb)]
    #[test]
    fn a_round_still_red_without_the_recurring_members_ejects_none_of_them() {
        let prior = prior_red_of(&[RECUR], &[("m2", &tip("m2")), ("m3", &tip("m3"))]);
        let red: FilterFn = Box::new(|tree| {
            (tree.len() >= 3 || (tree.contains("m1") && tree.contains("m4")))
                .then(|| flip_red(&[RECUR]))
        });
        let (end, ops) = recur_round(prior, red);
        assert!(matches!(end, RoundEnd::Unconverged { .. }), "{end:?}");
        assert!(ops.ejected.is_empty(), "{:?}", ops.ejected);
    }

    #[test_id(tzgumj1)]
    #[test]
    fn when_only_one_of_several_recurring_members_turns_the_round_green_alone_only_it_is_ejected() {
        let prior = prior_red_of(
            &[RECUR],
            &[("m1", &tip("m1")), ("m2", &tip("m2")), ("m3", &tip("m3"))],
        );
        let (end, ops) = recur_round(prior, pair_red());
        assert_eq!(land_ids(end), vec!["m1", "m2", "m4"]);
        assert_eq!(ops.ejected.len(), 1, "{:?}", ops.ejected);
        assert_eq!(ops.eject_evidence[0].0, "m3");
    }

    #[test_id(t6ea4jh)]
    #[test]
    fn when_no_single_recurring_member_turns_the_round_green_alone_they_are_ejected_together() {
        let prior = prior_red_of(&[RECUR], &[("m2", &tip("m2")), ("m3", &tip("m3"))]);
        let red: FilterFn = Box::new(|tree| {
            (tree.contains("m2") || tree.contains("m3"))
                .then(|| flip_red(&[RECUR]))
                .filter(|_| tree.len() >= 3)
        });
        let (end, ops) = recur_round(prior, red);
        assert_eq!(land_ids(end), vec!["m1", "m4"]);
        let gone: Vec<&str> = ops.eject_evidence.iter().map(|(i, _)| i.as_str()).collect();
        assert_eq!(gone, vec!["m2", "m3"]);
    }

    #[test_id(tu3duvs)]
    #[test]
    fn a_round_that_lands_clears_the_kept_unnamed_red() {
        let prior = prior_red_of(&[RECUR], &[("m2", &tip("m2"))]);
        let (end, ops) = recur_round(prior, Box::new(|_| None));
        assert!(matches!(end, RoundEnd::Land { .. }), "{end:?}");
        assert!(ops.unnamed.is_none());
    }

    const LIFTED_SUITE: &str = "test-01.sh";

    fn lifted_ops(test: &str) -> Ops {
        let mut ops = touching_ops(&[(LIFTED_SUITE, &["m2"])]);
        ops.lifted = vec![(test.to_string(), "m2".to_string())];
        ops
    }

    fn lifted_suite_round(f: &mut Fake, ops: &mut Ops) -> RoundEnd {
        f.runs_alone = true;
        attribute_round(f, ops, &corpus(3), three(), budget6()).unwrap()
    }

    #[test_id(td64me5)]
    #[test]
    fn a_lifted_suite_green_on_the_round_tree_lands_every_member_and_keeps_nothing() {
        let mut f = Fake::new(|_, _| false);
        let mut ops = lifted_ops("suite:test-01.sh");
        let end = lifted_suite_round(&mut f, &mut ops);
        assert!(ops.kept.is_empty());
        assert_eq!(land_ids(end), vec!["m1", "m2", "m3"]);
    }

    #[test_id(tqyeaiw)]
    #[test]
    fn a_lifted_suite_red_on_the_round_tree_and_the_base_keeps_its_row_and_lands_the_owner_whose_diff_touches_it(
    ) {
        let mut f = Fake::new(|s, _| s == LIFTED_SUITE);
        let mut ops = lifted_ops("suite:test-01.sh");
        let end = lifted_suite_round(&mut f, &mut ops);
        assert_eq!(ops.kept.len(), 1, "{:?}", ops.kept);
        assert_eq!(
            (ops.kept[0].0.as_str(), ops.kept[0].1.as_str()),
            ("suite:test-01.sh", "m2")
        );
        assert!(ops.ejected.is_empty(), "{:?}", ops.ejected);
        assert!(ops.disabled.is_empty());
        assert_eq!(land_ids(end), vec!["m1", "m2", "m3"]);
    }

    #[test_id(tb8nboh)]
    #[test]
    fn a_lifted_suite_red_on_the_round_tree_green_on_the_base_and_alone_ejects_the_owner_for_not_fixing_its_flip(
    ) {
        let mut f = Fake::new(|s, tree| s == LIFTED_SUITE && tree.len() == 3);
        let mut ops = lifted_ops("suite:test-01.sh");
        let end = lifted_suite_round(&mut f, &mut ops);
        let gone: Vec<&str> = ops.eject_evidence.iter().map(|(i, _)| i.as_str()).collect();
        assert_eq!(gone, ["m2"]);
        assert!(
            ops.eject_evidence[0]
                .1
                .contains("still red on the merged tree with m2's fix, green on the base"),
            "{:?}",
            ops.eject_evidence
        );
        assert!(ops.disabled.is_empty());
        assert!(ops.kept.is_empty());
        assert_eq!(land_ids(end), vec!["m1", "m3"]);
    }

    #[test_id(t8jp17e)]
    #[test]
    fn a_lifted_suite_red_with_another_member_alone_ejects_that_member_not_the_owner() {
        let mut f = Fake::new(|s, tree| s == LIFTED_SUITE && tree.contains("m3"));
        let mut ops = lifted_ops("suite:test-01.sh");
        let end = lifted_suite_round(&mut f, &mut ops);
        let gone: Vec<&str> = ops.eject_evidence.iter().map(|(i, _)| i.as_str()).collect();
        assert_eq!(gone, ["m3"]);
        assert_eq!(land_ids(end), vec!["m1", "m2"]);
    }

    #[test_id(t8qza38)]
    #[test]
    fn a_lifted_suite_in_the_corpus_pass_red_is_judged_on_the_base_before_any_member_is_named() {
        let mut f = Fake::new(|s, _| s == LIFTED_SUITE);
        f.prior_suites = vec![LIFTED_SUITE.into()];
        let mut ops = lifted_ops("suite:test-01.sh");
        let end = lifted_suite_round(&mut f, &mut ops);
        assert_eq!(ops.kept.len(), 1);
        assert!(ops.ejected.is_empty());
        assert_eq!(land_ids(end), vec!["m1", "m2", "m3"]);
    }

    #[test_id(tjff67k)]
    #[test]
    fn a_refused_keep_blocks_the_round_with_the_refusal() {
        let mut f = Fake::new(|s, _| s == LIFTED_SUITE);
        let mut ops = lifted_ops("suite:test-01.sh");
        ops.keep_refused = Some("registry busy".into());
        let end = lifted_suite_round(&mut f, &mut ops);
        assert!(
            matches!(&end, RoundEnd::Blocked(w) if w.contains("registry busy")),
            "{end:?}"
        );
    }

    #[test_id(t9prrkp)]
    #[test]
    fn a_lifted_suite_red_in_the_corpus_pass_and_green_on_the_base_ejects_the_owner() {
        let mut f = Fake::new(|s, tree| s == LIFTED_SUITE && tree.len() == 3);
        f.prior_suites = vec![LIFTED_SUITE.into()];
        let mut ops = lifted_ops("suite:test-01.sh");
        let end = lifted_suite_round(&mut f, &mut ops);
        let gone: Vec<&str> = ops.eject_evidence.iter().map(|(i, _)| i.as_str()).collect();
        assert_eq!(gone, ["m2"]);
        assert!(ops.kept.is_empty() && ops.disabled.is_empty());
        assert_eq!(land_ids(end), vec!["m1", "m3"]);
    }

    #[test_id(t0qaahm)]
    #[test]
    fn a_lifted_unit_red_in_the_round_pass_and_green_on_the_base_ejects_the_owner() {
        let mut f = Fake::new(|_, _| false);
        let fired = std::cell::Cell::new(false);
        f.filter = Some(Box::new(move |tree| {
            (tree.len() == 3 && !fired.replace(true)).then(|| flip_red(&[FLIP_UNIT]))
        }));
        f.bisects = true;
        f.runs_alone = true;
        let mut ops = lifted_ops(LIFTED_UNIT);
        let end = flip_round(&mut f, &mut ops);
        let gone: Vec<&str> = ops.eject_evidence.iter().map(|(i, _)| i.as_str()).collect();
        assert_eq!(gone, ["m2"]);
        assert!(ops.kept.is_empty() && ops.disabled.is_empty());
        assert_eq!(land_ids(end), vec!["m1", "m3"]);
    }

    const LIFTED_UNIT: &str = "test:t0facta";

    fn lifted_unit_round(red: Option<FilterFn>, prior: bool) -> (RoundEnd, Ops) {
        let mut f = Fake::new(|_, _| false);
        f.filter = red;
        f.bisects = true;
        f.runs_alone = true;
        if prior {
            f.prior = Some(flip_red(&[FLIP_UNIT]));
        }
        let mut ops = lifted_ops(LIFTED_UNIT);
        let end = flip_round(&mut f, &mut ops);
        (end, ops)
    }

    #[test_id(tgwtxz8)]
    #[test]
    fn a_lifted_unit_green_on_the_round_tree_lands_every_member_and_keeps_nothing() {
        let (end, ops) = lifted_unit_round(None, false);
        assert!(ops.kept.is_empty());
        assert_eq!(land_ids(end), vec!["m1", "m2", "m3"]);
    }

    #[test_id(tjdmpnd)]
    #[test]
    fn a_lifted_unit_red_on_the_round_tree_and_the_base_keeps_its_row_and_lands_the_owner() {
        let red: FilterFn = Box::new(|_| Some(flip_red(&[FLIP_UNIT])));
        let (end, ops) = lifted_unit_round(Some(red), true);
        assert_eq!(ops.kept.len(), 1, "{:?}", ops.kept);
        assert_eq!(ops.kept[0].0, LIFTED_UNIT);
        assert_eq!(ops.kept[0].2, vec![FLIP_UNIT.to_string()]);
        assert!(ops.ejected.is_empty(), "{:?}", ops.ejected);
        assert!(ops.disabled.is_empty());
        assert_eq!(land_ids(end), vec!["m1", "m2", "m3"]);
    }

    #[test_id(tnj8anm)]
    #[test]
    fn a_lifted_unit_red_in_the_round_pass_and_on_the_base_keeps_its_row_and_the_corpus_runs_again()
    {
        let mut f = Fake::new(|_, _| false);
        let fired = std::cell::Cell::new(false);
        f.filter = Some(Box::new(move |tree| {
            (tree.is_empty() || (tree.len() == 3 && !fired.replace(true)))
                .then(|| flip_red(&[FLIP_UNIT]))
        }));
        f.bisects = true;
        let mut ops = lifted_ops(LIFTED_UNIT);
        let end = flip_round(&mut f, &mut ops);
        assert_eq!(ops.kept.len(), 1, "{:?}", ops.kept);
        assert!(ops.ejected.is_empty(), "{:?}", ops.ejected);
        assert_eq!(land_ids(end), vec!["m1", "m2", "m3"]);
    }

    #[test_id(tob0vah)]
    #[test]
    fn a_lifted_unit_red_on_the_round_tree_green_on_the_base_and_alone_ejects_the_owner() {
        let red: FilterFn = Box::new(|tree| (tree.len() == 3).then(|| flip_red(&[FLIP_UNIT])));
        let (end, ops) = lifted_unit_round(Some(red), true);
        let gone: Vec<&str> = ops.eject_evidence.iter().map(|(i, _)| i.as_str()).collect();
        assert_eq!(gone, ["m2"]);
        assert!(ops.eject_evidence[0]
            .1
            .contains("still red on the merged tree with m2's fix, green on the base"));
        assert!(ops.disabled.is_empty());
        assert!(ops.kept.is_empty());
        assert_eq!(land_ids(end), vec!["m1", "m3"]);
    }

    #[test_id(tcndhej)]
    #[test]
    fn a_suite_that_is_not_lifted_and_red_on_the_base_still_ends_the_round_base_red() {
        let mut f = Fake::new(|s, _| s.starts_with("test-0"));
        f.confirmed = true;
        f.runs_alone = true;
        f.prior_suites = reds3();
        let mut ops = touching_ops(&[]);
        ops.lifted = vec![("suite:test-09.sh".into(), "m1".into())];
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(4),
            vec![member("m1"), member("m2")],
            budget6(),
        )
        .unwrap();
        assert!(matches!(end, RoundEnd::BaseRed { .. }), "{end:?}");
        assert!(ops.kept.is_empty() && ops.ejected.is_empty());
    }

    fn flip_round(f: &mut Fake, ops: &mut Ops) -> RoundEnd {
        attribute_round(
            f,
            ops,
            &corpus(3),
            three(),
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap()
    }

    #[test_id(t6ffo1k)]
    #[test]
    fn a_unit_red_green_on_the_base_on_every_member_alone_and_on_a_full_tree_rerun_is_disabled_and_the_round_lands_every_member(
    ) {
        let mut f = Fake::new(|_, _| false);
        f.filter = Some(red_once_on_the_whole_tree(flip_red(&[FLIP_UNIT])));
        f.bisects = true;
        f.rerun_green = true;
        let mut ops = Ops {
            mender_failures: vec![vec![said_flaky("unit-tests")]],
            ..Ops::default()
        };
        let end = flip_round(&mut f, &mut ops);
        assert_eq!(ops.disabled, vec![vec!["test:t0facta".to_string()]]);
        assert!(ops.ejected.is_empty(), "{:?}", ops.ejected);
        assert_eq!(
            f.main_kind.len(),
            2,
            "the round certifies again: {:?}",
            f.main_kind
        );
        assert!(
            f.scoped == [["loom"]],
            "the control probe on the whole package is the only probe: {:?}",
            f.scoped
        );
        assert_eq!(land_ids(end), vec!["m1", "m2", "m3"]);
    }

    #[test_id(tgbqnot)]
    #[test]
    fn a_flip_in_the_corpus_pass_red_is_disabled_and_the_round_lands_without_a_corpus_run() {
        let mut f = Fake::new(|_, _| false);
        f.prior = Some(flip_red(&[FLIP_UNIT]));
        f.bisects = true;
        f.rerun_green = true;
        let mut ops = Ops {
            mender_failures: vec![vec![said_flaky("unit-tests")]],
            ..Ops::default()
        };
        let end = flip_round(&mut f, &mut ops);
        assert_eq!(ops.disabled, vec![vec!["test:t0facta".to_string()]]);
        assert!(f.main_kind.is_empty(), "no corpus run: {:?}", f.main_kind);
        assert_eq!(land_ids(end), vec!["m1", "m2", "m3"]);
    }

    #[test_id(tf7fo3m)]
    #[test]
    fn a_unit_red_that_reproduces_on_the_full_tree_rerun_is_not_a_flip_and_blocks() {
        let mut f = Fake::new(|_, _| false);
        f.filter = Some(unit_red_together(&["m1", "m2", "m3"]));
        f.bisects = true;
        let mut ops = Ops::default();
        let end = flip_round(&mut f, &mut ops);
        assert!(ops.disabled.is_empty());
        assert!(matches!(end, RoundEnd::Unconverged { .. }), "{end:?}");
    }

    const FLIP_UNIT_B: &str = "FAIL loom factory::tests::a::t0factb";
    const FLIP_UNIT_C: &str = "FAIL loom factory::tests::a::t0factc";

    fn two() -> Vec<Member> {
        vec![member("m1"), member("m2")]
    }

    fn red_on_two_at_package_scope() -> Fake {
        let mut f = Fake::new(|_, _| false);
        f.bisects = true;
        f.green_at_named_scope = true;
        f.filter = Some(Box::new(|tree| (tree.len() >= 2).then(|| flip_red(&[FLIP_UNIT]))));
        f
    }

    fn pass_on(f: &mut Fake, ops: &mut Ops, red: &str) -> RoundEnd {
        f.prior = Some(flip_red(&[red]));
        attribute_round(f, ops, &corpus(3), two(), Budget { slots: 6, maxpar: 2 }).unwrap()
    }

    #[test_id(teuom5i)]
    #[test]
    fn a_red_whose_full_membership_reruns_green_at_the_failing_tests_scope_is_disabled_when_the_mender_says_flaky(
    ) {
        let mut f = red_on_two_at_package_scope();
        let mut ops = Ops {
            mender_failures: vec![vec![said_flaky("unit-tests")]],
            ..Ops::default()
        };
        let end = pass_on(&mut f, &mut ops, FLIP_UNIT);
        assert_eq!(ops.disabled, vec![vec!["test:t0facta".to_string()]]);
        assert!(ops.ejected.is_empty(), "{:?}", ops.ejected);
        assert_eq!(land_ids(end), vec!["m1", "m2"]);
    }

    fn integration_red(failed: &str) -> FilterRed {
        FilterRed { name: "integration-tests".into(), ..flip_red(&[failed]) }
    }

    fn integration_prior_round(members: Vec<Member>, ops: &mut Ops, red: &str) -> RoundEnd {
        let mut f = Fake::new(|_, _| false);
        f.bisects = true;
        f.green_at_named_scope = true;
        f.filter = Some(Box::new(|tree| (tree.len() >= 2).then(|| integration_red(FLIP_UNIT))));
        f.prior = Some(integration_red(red));
        attribute_round(&mut f, ops, &corpus(3), members, Budget { slots: 6, maxpar: 2 }).unwrap()
    }

    #[test_id(tm8xqk2)]
    #[test]
    fn an_integration_tests_red_a_one_member_round_flips_is_disabled_on_the_unit_tests_mender_answer() {
        let mut ops = Ops { mender_failures: vec![vec![said_flaky("unit-tests")]], ..Ops::default() };
        let end = integration_prior_round(vec![member("m1")], &mut ops, FLIP_UNIT);
        assert_eq!(ops.disabled, vec![vec!["test:t0facta".to_string()]]);
        assert!(ops.ejected.is_empty(), "{:?}", ops.ejected);
        assert_eq!(land_ids(end), vec!["m1"]);
    }

    #[test_id(tq3vz7d)]
    #[test]
    fn an_integration_tests_red_two_members_flip_is_disabled_and_both_land() {
        let mut ops = Ops { mender_failures: vec![vec![said_flaky("unit-tests")]], ..Ops::default() };
        let end = integration_prior_round(two(), &mut ops, FLIP_UNIT);
        assert_eq!(ops.disabled, vec![vec!["test:t0facta".to_string()]]);
        assert!(ops.ejected.is_empty(), "{:?}", ops.ejected);
        assert_eq!(land_ids(end), vec!["m1", "m2"]);
    }

    #[test_id(tw5nb9r)]
    #[test]
    fn an_integration_tests_red_before_any_suite_ran_is_disabled_on_the_unit_tests_mender_answer() {
        let mut f = Fake::new(|_, _| false);
        f.bisects = true;
        f.green_at_named_scope = true;
        f.filter = Some(red_once_on_the_whole_tree(integration_red(FLIP_UNIT)));
        let mut ops = Ops { mender_failures: vec![vec![said_flaky("unit-tests")]], ..Ops::default() };
        let end = flip_round(&mut f, &mut ops);
        assert_eq!(ops.disabled, vec![vec!["test:t0facta".to_string()]]);
        assert!(ops.ejected.is_empty(), "{:?}", ops.ejected);
        assert_eq!(land_ids(end), vec!["m1", "m2", "m3"]);
    }

    #[test_id(tz2hc6j)]
    #[test]
    fn an_integration_tests_red_the_unit_tests_mender_returns_a_member_for_ejects_that_member() {
        let mut ops = Ops {
            mender_failures: vec![vec![unit_tests_said(crate::mender::Outcome::Returned, &["m2"])]],
            ..Ops::default()
        };
        let end = integration_prior_round(two(), &mut ops, FLIP_UNIT);
        assert!(ops.disabled.is_empty(), "{:?}", ops.disabled);
        assert_eq!(ops.ejected, vec![("m2".to_string(), vec!["integration-tests".to_string()])]);
        assert_eq!(land_ids(end), vec!["m1"]);
    }

    #[test_id(tr6kw1v)]
    #[test]
    fn an_integration_tests_red_a_returned_unit_tests_failure_names_a_member_for_ejects_it_before_probing() {
        let mut f = Fake::new(|_, _| false);
        f.filter = Some(Box::new(|tree| (tree.len() >= 2).then(|| integration_red(FLIP_UNIT))));
        f.prior = Some(integration_red(FLIP_UNIT));
        let mut ops = Ops {
            attributed_returns: vec![unit_tests_said(crate::mender::Outcome::Returned, &["m2"])],
            ..Ops::default()
        };
        let end = attribute_round(&mut f, &mut ops, &corpus(3), two(), Budget { slots: 6, maxpar: 2 }).unwrap();
        assert_eq!(ops.ejected, vec![("m2".to_string(), vec!["unit-tests".to_string()])]);
        assert_eq!(land_ids(end), vec!["m1"]);
    }

    #[test_id(tb4yd8p)]
    #[test]
    fn an_integration_tests_red_the_unit_tests_mender_is_unsure_of_stays_blocked() {
        let mut said = said_flaky("unit-tests");
        said.outcome = crate::mender::Outcome::Unsure;
        let mut ops = Ops { mender_failures: vec![vec![said]], ..Ops::default() };
        let end = integration_prior_round(two(), &mut ops, FLIP_UNIT);
        assert!(ops.disabled.is_empty(), "{:?}", ops.disabled);
        assert!(matches!(end, RoundEnd::Blocked(ref why) if why.contains("names no member that can be ejected")), "{end:?}");
    }

    #[test_id(tn7sg3m)]
    #[test]
    fn a_third_integration_tests_flip_ends_the_round_on_the_flip_limit_charging_no_member() {
        let mut f = Fake::new(|_, _| false);
        f.bisects = true;
        f.green_at_named_scope = true;
        f.filter = Some(Box::new(|tree| (tree.len() >= 2).then(|| integration_red(FLIP_UNIT))));
        let mut ops = Ops {
            mender_failures: vec![vec![said_flaky("unit-tests")], vec![said_flaky("unit-tests")], vec![said_flaky("unit-tests")]],
            ..Ops::default()
        };
        for red in [FLIP_UNIT, FLIP_UNIT_B] {
            f.prior = Some(integration_red(red));
            land_ids(attribute_round(&mut f, &mut ops, &corpus(3), two(), Budget { slots: 6, maxpar: 2 }).unwrap());
        }
        f.prior = Some(integration_red(FLIP_UNIT_C));
        let end = attribute_round(&mut f, &mut ops, &corpus(3), two(), Budget { slots: 6, maxpar: 2 }).unwrap();
        let RoundEnd::FlipLimit { tests } = end else { panic!("{end:?}") };
        assert_eq!(tests, vec!["test:t0facta", "test:t0factb", "test:t0factc"]);
        assert!(ops.ejected.is_empty(), "{:?}", ops.ejected);
    }

    #[test_id(t33lrnn)]
    #[test]
    fn a_red_whose_full_membership_reruns_green_at_the_failing_tests_scope_is_kept_unnamed_when_no_mender_answers(
    ) {
        let mut f = red_on_two_at_package_scope();
        let mut ops = Ops::default();
        let end = pass_on(&mut f, &mut ops, FLIP_UNIT);
        assert!(ops.disabled.is_empty(), "{:?}", ops.disabled);
        assert!(matches!(end, RoundEnd::Blocked(_)), "{end:?}");
        assert!(ops.incidents.iter().any(|(k, _)| k == "unattributed"), "{:?}", ops.incidents);
        assert!(ops.unnamed.is_some());
    }

    #[test_id(truvq9v)]
    #[test]
    fn a_later_pass_of_the_round_that_flips_on_a_different_test_is_disabled_too() {
        let mut f = red_on_two_at_package_scope();
        let mut ops = Ops {
            mender_failures: vec![vec![said_flaky("unit-tests")], vec![said_flaky("unit-tests")]],
            ..Ops::default()
        };
        land_ids(pass_on(&mut f, &mut ops, FLIP_UNIT));
        let end = pass_on(&mut f, &mut ops, FLIP_UNIT_B);
        assert_eq!(ops.disabled, vec![vec!["test:t0facta".to_string()], vec!["test:t0factb".to_string()]]);
        assert_eq!(land_ids(end), vec!["m1", "m2"]);
    }

    #[test_id(t80c9cd)]
    #[test]
    fn a_third_pass_that_would_flip_again_ends_the_round_on_the_tests_it_flipped_charging_no_member() {
        let mut f = red_on_two_at_package_scope();
        let mut ops = Ops {
            mender_failures: vec![vec![said_flaky("unit-tests")], vec![said_flaky("unit-tests")], vec![said_flaky("unit-tests")]],
            ..Ops::default()
        };
        land_ids(pass_on(&mut f, &mut ops, FLIP_UNIT));
        land_ids(pass_on(&mut f, &mut ops, FLIP_UNIT_B));
        let end = pass_on(&mut f, &mut ops, FLIP_UNIT_C);
        let RoundEnd::FlipLimit { tests } = end else { panic!("{end:?}") };
        assert_eq!(tests, vec!["test:t0facta", "test:t0factb", "test:t0factc"]);
        assert_eq!(ops.disabled.len(), 2, "the third red disables nothing: {:?}", ops.disabled);
        assert!(ops.ejected.is_empty(), "{:?}", ops.ejected);
    }

    const TIMEOUT_UNIT: &str = "TIMEOUT test:git_idle sim::git_idle::t0facta";

    #[test_id(thx11xq)]
    #[test]
    fn a_unit_test_killed_past_the_slow_threshold_that_is_green_on_the_rerun_is_disabled_and_the_round_lands(
    ) {
        let mut f = Fake::new(|_, _| false);
        f.filter = Some(red_once_on_the_whole_tree(flip_red(&[TIMEOUT_UNIT])));
        f.bisects = true;
        f.rerun_green = true;
        let mut ops = Ops {
            mender_failures: vec![vec![said_flaky("unit-tests")]],
            ..Ops::default()
        };
        let end = flip_round(&mut f, &mut ops);
        assert_eq!(ops.disabled, vec![vec!["test:t0facta".to_string()]]);
        assert!(ops.ejected.is_empty(), "{:?}", ops.ejected);
        assert_eq!(
            f.main_kind.len(),
            2,
            "the round certifies again: {:?}",
            f.main_kind
        );
        assert_eq!(land_ids(end), vec!["m1", "m2", "m3"]);
    }

    #[test_id(ti4myfd)]
    #[test]
    fn a_unit_test_killed_past_the_slow_threshold_that_is_red_on_the_rerun_is_not_disabled() {
        let mut f = Fake::new(|_, _| false);
        f.filter = Some(Box::new(|tree| {
            (tree.contains("m1") && tree.contains("m2") && tree.contains("m3"))
                .then(|| flip_red(&[TIMEOUT_UNIT]))
        }));
        f.bisects = true;
        let mut ops = Ops::default();
        let end = flip_round(&mut f, &mut ops);
        assert!(ops.disabled.is_empty());
        assert!(!matches!(end, RoundEnd::Land { .. }), "{end:?}");
    }

    fn one_member_round(f: &mut Fake, ops: &mut Ops) -> RoundEnd {
        attribute_round(
            f,
            ops,
            &corpus(4),
            vec![member("m1")],
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap()
    }

    #[test_id(to5rjno)]
    #[test]
    fn a_one_member_flip_red_in_the_prior_filter_is_disabled_and_the_member_lands() {
        let mut f = Fake::new(|_, _| false);
        f.prior = Some(flip_red(&[FLIP_UNIT]));
        f.bisects = true;
        f.rerun_green = true;
        let mut ops = Ops {
            mender_failures: vec![vec![said_flaky("unit-tests")]],
            ..Ops::default()
        };
        let end = one_member_round(&mut f, &mut ops);
        assert_eq!(ops.disabled, vec![vec!["test:t0facta".to_string()]]);
        assert!(ops.ejected.is_empty(), "{:?}", ops.ejected);
        assert_eq!(land_ids(end), vec!["m1"]);
    }

    #[test_id(tpw6rbg)]
    #[test]
    fn a_one_member_prior_filter_red_that_stays_red_on_rerun_is_ejected_after_one_control() {
        let mut f = Fake::new(|_, _| false);
        f.prior = Some(flip_red(&[FLIP_UNIT]));
        f.bisects = true;
        f.rerun_green = false;
        f.filter = Some(Box::new(|_| Some(flip_red(&[FLIP_UNIT]))));
        let mut ops = Ops::default();
        let end = one_member_round(&mut f, &mut ops);
        assert!(matches!(end, RoundEnd::Emptied(_)), "{end:?}");
        assert_eq!(f.scoped.len(), 1, "{:?}", f.scoped);
        assert!(ops.disabled.is_empty());
        assert_eq!(
            ops.ejected,
            vec![("m1".to_string(), vec!["unit-tests".to_string()])]
        );
        assert!(
            ops.eject_evidence
                .iter()
                .any(|(id, l)| id == "m1" && l.contains("red again on a rerun")),
            "{:?}",
            ops.eject_evidence
        );
    }

    #[test_id(tomqknj)]
    #[test]
    fn a_one_member_round_red_in_a_prior_suite_its_diff_does_not_touch_is_rerun_not_ejected() {
        let mut f = Fake::new(|_, _| false);
        f.prior_suites = vec!["test-03.sh".into()];
        let mut ops = Ops {
            mender_failures: vec![vec![said_flaky("test-03.sh")]],
            ..Ops::default()
        };
        let end = one_member_round(&mut f, &mut ops);
        assert!(ops.ejected.is_empty(), "{:?}", ops.ejected);
        assert_eq!(land_ids(end), vec!["m1"]);
    }

    #[test_id(t1ajsep)]
    #[test]
    fn a_filter_red_whose_full_membership_probe_is_green_ends_after_one_probe_as_flipped() {
        let mut f = Fake::new(|_, _| false);
        f.filter = Some(red_once_on_the_whole_tree(flip_red(&[FLIP_UNIT])));
        f.bisects = true;
        f.rerun_green = true;
        f.unknown_alone = Some("m2".into());
        let mut ops = Ops {
            mender_failures: vec![vec![said_flaky("unit-tests")]],
            ..Ops::default()
        };
        let end = flip_round(&mut f, &mut ops);
        assert_eq!(ops.disabled, vec![vec!["test:t0facta".to_string()]]);
        assert_eq!(f.probes.len(), 1, "one probe, no search: {:?}", f.probes);
        assert_eq!(land_ids(end), vec!["m1", "m2", "m3"]);
    }

    #[test_id(ttjo5jb)]
    #[test]
    fn a_filter_red_whose_full_membership_probe_is_green_is_not_disabled_when_no_mender_answers() {
        let mut f = Fake::new(|_, _| false);
        f.filter = Some(red_once_on_the_whole_tree(flip_red(&[FLIP_UNIT])));
        f.bisects = true;
        f.rerun_green = true;
        let mut ops = Ops::default();
        let end = flip_round(&mut f, &mut ops);
        assert!(ops.disabled.is_empty(), "{:?}", ops.disabled);
        assert!(matches!(end, RoundEnd::Blocked(_)), "{end:?}");
        assert!(ops.incidents.iter().any(|(k, _)| k == "unattributed"), "{:?}", ops.incidents);
    }

    #[test_id(tfp4t6j)]
    #[test]
    fn a_filter_red_the_mender_answers_flaky_is_disabled_with_its_diagnosis_and_its_probe_is_left_as_a_proof_run() {
        let mut f = Fake::new(|_, _| false);
        f.prior = Some(flip_red(&[FLIP_UNIT]));
        f.bisects = true;
        f.rerun_green = true;
        let mut ops = Ops {
            mender_failures: vec![vec![said_flaky("unit-tests")]],
            ..Ops::default()
        };
        let end = flip_round(&mut f, &mut ops);
        assert_eq!(ops.disabled_why, vec![("test:t0facta".to_string(), "unit-tests races its own fixture".to_string())]);
        assert_eq!(land_ids(end), vec!["m1", "m2", "m3"]);
        let [(suite, runs)] = &ops.proofs[..] else { panic!("{:?}", ops.proofs) };
        assert_eq!(suite, "unit-tests");
        assert_eq!(runs.iter().map(ProofRun::label).collect::<Vec<_>>(), ["without []: green"]);
    }

    fn flip_round_said(said: crate::mender::Failure) -> (Ops, RoundEnd) {
        let mut f = Fake::new(|_, _| false);
        f.filter = Some(red_once_on_the_whole_tree(flip_red(&[FLIP_UNIT])));
        f.bisects = true;
        f.rerun_green = true;
        let mut ops = Ops {
            mender_failures: vec![vec![said]],
            ..Ops::default()
        };
        let end = flip_round(&mut f, &mut ops);
        (ops, end)
    }

    fn unit_tests_said(outcome: crate::mender::Outcome, members: &[&str]) -> crate::mender::Failure {
        crate::mender::Failure {
            suite: "unit-tests".into(),
            outcome,
            diagnosis: "m2 adds the race".into(),
            members: members.iter().map(|m| m.to_string()).collect(),
        }
    }

    #[test_id(to6tvgi)]
    #[test]
    fn a_filter_red_the_mender_returns_a_member_for_ejects_it_and_disables_nothing() {
        let (ops, end) = flip_round_said(unit_tests_said(crate::mender::Outcome::Returned, &["m2"]));
        assert!(ops.disabled.is_empty(), "{:?}", ops.disabled);
        assert_eq!(ops.ejected, vec![("m2".to_string(), vec!["unit-tests".to_string()])]);
        assert!(land_ids(end).iter().eq(["m1", "m3"].iter()));
    }

    #[test_id(tp5uunc)]
    #[test]
    fn a_filter_red_the_mender_is_unsure_of_or_returns_for_a_stranger_is_unattributed_and_disables_nothing() {
        for said in [
            unit_tests_said(crate::mender::Outcome::Unsure, &[]),
            unit_tests_said(crate::mender::Outcome::Returned, &["elsewhere"]),
        ] {
            let (ops, end) = flip_round_said(said);
            assert!(ops.disabled.is_empty() && ops.ejected.is_empty());
            assert!(matches!(end, RoundEnd::Blocked(_)), "{end:?}");
            assert!(ops.incidents.iter().any(|(k, _)| k == "unattributed"), "{:?}", ops.incidents);
        }
    }

    #[test_id(tgbmdkz)]
    #[test]
    fn a_red_naming_more_than_the_flip_limit_of_tests_is_not_a_flip() {
        let lines: Vec<String> = (0..=MAX_FLIP_TESTS)
            .map(|i| format!("FAIL loom t::t{i}"))
            .collect();
        let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
        let mut f = Fake::new(|_, _| false);
        f.filter = Some(red_once_on_the_whole_tree(flip_red(&lines)));
        f.bisects = true;
        f.rerun_green = true;
        let mut ops = Ops::default();
        let end = flip_round(&mut f, &mut ops);
        assert!(ops.disabled.is_empty());
        assert!(matches!(end, RoundEnd::Blocked(_)), "{end:?}");
    }

    #[test_id(tns2qtc)]
    #[test]
    fn an_integration_flip_in_a_directory_is_named_by_its_test_id() {
        let mut f = Fake::new(|_, _| false);
        f.filter = Some(red_once_on_the_whole_tree(FilterRed {
            harness: vec![],
            name: "integration-tests".into(),
            named: vec![],
            failed: vec!["FAIL dir:testenv lint_x::t0lintx".into()],
            ..Default::default()
        }));
        f.bisects = true;
        f.rerun_green = true;
        let graph = PackageGraph {
            dirs: [("testenv".to_string(), "testenv".to_string())].into(),
            deps: Default::default(),
            ..Default::default()
        };
        let mut ops = Ops {
            graph: Some(graph),
            ..Ops::default()
        };
        ops.mender_failures = vec![vec![said_flaky("integration-tests")]];
        let end = flip_round(&mut f, &mut ops);
        assert_eq!(ops.disabled, vec![vec!["test:t0lintx".to_string()]]);
        assert_eq!(land_ids(end), vec!["m1", "m2", "m3"]);
    }

    #[test_id(t3buhez)]
    #[test]
    fn an_integration_flip_in_a_test_target_is_named_by_its_test_id() {
        let mut f = Fake::new(|_, _| false);
        f.filter = Some(red_once_on_the_whole_tree(FilterRed {
            harness: vec![],
            name: "integration-tests".into(),
            named: vec![],
            failed: vec!["FAIL test:conformance_sqlite the_wal_x::t0walx0".into()],
            ..Default::default()
        }));
        f.bisects = true;
        f.rerun_green = true;
        let graph = PackageGraph {
            dirs: [(
                "state-store-sqlite".to_string(),
                "state-store-sqlite".to_string(),
            )]
            .into(),
            tests: [(
                "conformance_sqlite".to_string(),
                vec!["state-store-sqlite".to_string()],
            )]
            .into(),
            ..Default::default()
        };
        let mut ops = Ops {
            graph: Some(graph),
            ..Ops::default()
        };
        ops.mender_failures = vec![vec![said_flaky("integration-tests")]];
        let end = flip_round(&mut f, &mut ops);
        assert_eq!(ops.disabled, vec![vec!["test:t0walx0".to_string()]]);
        assert_eq!(land_ids(end), vec!["m1", "m2", "m3"]);
    }

    #[test_id(turnuxw)]
    #[test]
    fn a_red_named_only_by_a_test_target_several_packages_share_is_probed_on_that_test_in_each_owner(
    ) {
        let red = FilterRed {
            harness: vec![],
            name: "integration-tests".into(),
            named: vec![],
            failed: vec!["FAIL test:it x::y".into()],
            ..Default::default()
        };
        let mut f = Fake::new(|_, _| false);
        f.bisects = true;
        f.m3_alone_fails_named_tests = true;
        f.filter = Some(Box::new(move |tree| {
            tree.contains("m3").then(|| red.clone())
        }));
        let mut ops = Ops {
            graph: Some(PackageGraph {
                dirs: [
                    ("a".to_string(), "a".to_string()),
                    ("b".to_string(), "b".to_string()),
                ]
                .into(),
                tests: [("it".to_string(), vec!["a".to_string(), "b".to_string()])].into(),
                ..Default::default()
            }),
            diffs: vec![
                diff_of("m1", "docs/x.md"),
                diff_of("m2", "docs/y.md"),
                diff_of("m3", "a/src/lib.rs"),
                diff_of("m4", "docs/z.md"),
            ],
            ..Ops::default()
        };
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(3),
            four(),
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        assert_eq!(
            ops.ejected,
            vec![("m3".to_string(), vec!["integration-tests".to_string()])]
        );
        assert!(
            ops.eject_evidence[0].1.contains("FAIL test:it x::y"),
            "{:?}",
            ops.eject_evidence
        );
        assert!(
            ops.incidents.iter().all(|(k, _)| k != "base"),
            "{:?}",
            ops.incidents
        );
        assert!(!f.scoped.is_empty());
        assert_eq!(
            f.scoped[0],
            ["a", "b"],
            "the control keeps both owners whole"
        );
        assert!(
            f.scoped[1..].iter().all(|s| s == &["a=x::y", "b=x::y"]),
            "{:?}",
            f.scoped
        );
        assert_eq!(land_ids(end), vec!["m1", "m2", "m4"]);
    }

    #[test_id(t69wdg9)]
    #[test]
    fn a_path_attribution_line_is_no_failing_test_id_and_a_failing_line_is() {
        assert_eq!(
            flip_ids(&["unit-tests: names spira-lc/src/serve/tests/sweep.rs".into()]),
            None
        );
        assert_eq!(
            flip_ids(&["FAIL spira-lc::bin/spira-lc serve::tests::sweep::t::t0aaaaa".into()]),
            Some(vec!["test:t0aaaaa".to_string()])
        );
    }

    #[test_id(tl1d2e3)]
    #[test]
    fn line_id_is_the_last_segment_of_the_test_name_when_it_is_an_id() {
        assert_eq!(
            line_id("FAIL tiny t::drop::t0aaaaa"),
            Some("test:t0aaaaa".to_string())
        );
        assert_eq!(
            line_id("FAIL dir:x t::drop::t0aaaaa"),
            Some("test:t0aaaaa".to_string())
        );
        assert_eq!(line_id("FAIL tiny t::drop"), None);
        assert_eq!(line_id("FAIL tiny t::drop::T0aaaaa"), None);
    }

    #[test_id(tn2o3t4)]
    #[test]
    fn an_eject_note_names_the_id_beside_each_failing_line_that_has_one() {
        let failed = [
            "FAIL tiny t::drop::t0aaaaa".to_string(),
            "FAIL tiny t::bare".to_string(),
        ];
        assert_eq!(
            noted_tests(&failed),
            ": FAIL tiny t::drop::t0aaaaa [test:t0aaaaa]; FAIL tiny t::bare"
        );
    }

    #[test_id(tk88cxb)]
    #[test]
    fn a_failing_line_whose_test_has_no_id_is_not_a_flip() {
        assert_eq!(flip_ids(&["FAIL test:it t".into()]), None);
        assert_eq!(flip_ids(&["FAIL test:none t".into()]), None);
    }

    #[test_id(tqmiqs5)]
    #[test]
    fn a_flip_in_a_directory_no_package_owns_is_not_a_flip() {
        let mut f = Fake::new(|_, _| false);
        f.filter = Some(red_once_on_the_whole_tree(flip_red(&[
            "FAIL dir:nowhere t",
        ])));
        f.bisects = true;
        f.rerun_green = true;
        let mut ops = Ops::default();
        let end = flip_round(&mut f, &mut ops);
        assert!(ops.disabled.is_empty());
        assert!(matches!(end, RoundEnd::Blocked(_)), "{end:?}");
    }

    #[test_id(tnk53ke)]
    #[test]
    fn a_failure_to_disable_a_flip_blocks_the_round_naming_it() {
        let mut f = Fake::new(|_, _| false);
        f.filter = Some(red_once_on_the_whole_tree(flip_red(&[FLIP_UNIT])));
        f.bisects = true;
        f.rerun_green = true;
        let mut ops = Ops {
            refuse_disable: Some("registry locked".into()),
            ..Ops::default()
        };
        ops.mender_failures = vec![vec![said_flaky("unit-tests")]];
        match flip_round(&mut f, &mut ops) {
            RoundEnd::Blocked(why) => assert!(
                why.contains("registry locked") && why.contains("test:t0facta"),
                "{why}"
            ),
            other => panic!("{other:?}"),
        }
    }

    #[test_id(trg14wc)]
    #[test]
    fn a_unit_test_red_that_needs_three_members_is_still_filed() {
        let mut f = Fake::new(|_, _| false);
        f.filter = Some(unit_red_together(&["m1", "m2", "m3"]));
        f.bisects = true;
        let mut ops = Ops::default();
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(3),
            three(),
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        assert!(matches!(end, RoundEnd::Unconverged { .. }), "{end:?}");
        assert_eq!(
            ops.incidents,
            vec![("unattributed".to_string(), vec!["unit-tests".to_string()])]
        );
    }

    const INTEG_FAILING: [&str; 2] = [
        "FAIL dir:spira-runtime leg_lost::pauses",
        "FAIL dir:spira-runtime leg_lost::abandons",
    ];

    fn integration_red_when(culprits: &'static [&'static str]) -> FilterFn {
        Box::new(move |tree| {
            culprits
                .iter()
                .all(|c| tree.contains(*c))
                .then(|| FilterRed {
                    harness: vec![],
                    name: "integration-tests".into(),
                    named: vec![],
                    failed: INTEG_FAILING.iter().map(|l| l.to_string()).collect(),
                    ..Default::default()
                })
        })
    }

    #[test_id(tqd9mf2)]
    #[test]
    fn an_integration_red_in_a_crate_dir_only_one_members_diff_touches_ejects_that_member_and_certifies_the_rest(
    ) {
        let mut f = Fake::new(|_, _| false);
        f.bisects = true;
        f.filter = Some(integration_red_when(&["m3"]));
        let mut ops = Ops {
            graph: Some(loom_graph()),
            diffs: vec![
                diff_of("m1", "gate/src/engine.rs"),
                diff_of("m2", "docs/x.md"),
                diff_of("m3", "spira-runtime/src/tasks/a/batcher_local.rs"),
            ],
            ..Ops::default()
        };
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(3),
            three(),
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        assert_eq!(
            ops.ejected,
            vec![("m3".to_string(), vec!["integration-tests".to_string()])]
        );
        assert_eq!(land_ids(end), vec!["m1", "m2"]);
    }

    #[test_id(tqlg6dl)]
    #[test]
    fn a_two_member_round_red_on_one_integration_test_runs_only_that_test_per_member_ejects_its_owner_and_lands_the_other_without_the_corpus_again(
    ) {
        let red = FilterRed {
            harness: vec![],
            name: "integration-tests".into(),
            named: vec![],
            failed: vec!["FAIL dir:testenv lint_does_not_refuse_a_key".into()],
            ..Default::default()
        };
        let mut f = Fake::new(|_, _| false);
        f.bisects = true;
        f.runs_alone = true;
        f.filter = Some(Box::new({
            let red = red.clone();
            move |tree| tree.contains("m2").then(|| red.clone())
        }));
        f.prior = Some(red);
        let mut ops = Ops {
            graph: Some(PackageGraph {
                dirs: [("testenv".to_string(), "testenv".to_string())].into(),
                deps: Default::default(),
                ..Default::default()
            }),
            ..Ops::default()
        };
        let two = vec![member("m1"), member("m2")];
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(40),
            two,
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        assert_eq!(
            ops.ejected,
            vec![("m2".to_string(), vec!["integration-tests".to_string()])]
        );
        assert!(!f.scoped.is_empty());
        assert!(
            f.scoped[1..]
                .iter()
                .all(|s| s == &["testenv=lint_does_not_refuse_a_key"]),
            "{:?}",
            f.scoped
        );
        assert!(
            f.main_kind.is_empty(),
            "no corpus or verify run: {:?}",
            f.main_kind
        );
        assert_eq!(land_ids(end), vec!["m1"]);
    }

    fn other_test_round(other: &str, wide_only: bool) -> (Fake, Ops) {
        let red = FilterRed {
            name: "integration-tests".into(),
            failed: vec!["FAIL dir:testenv lint_x".into()],
            ..Default::default()
        };
        let mut f = Fake::new(|_, _| false);
        f.bisects = true;
        f.runs_alone = true;
        f.fails_other = Some(other.into());
        f.fails_other_wide_only = wide_only;
        f.filter = Some(Box::new(move |tree| {
            tree.contains("m2").then(|| red.clone())
        }));
        let ops = Ops {
            graph: Some(PackageGraph {
                dirs: [("testenv".to_string(), "testenv".to_string())].into(),
                deps: Default::default(),
                ..Default::default()
            }),
            ..Ops::default()
        };
        (f, ops)
    }

    fn run_other_test_round(f: &mut Fake, ops: &mut Ops) -> RoundEnd {
        attribute_round(
            f,
            ops,
            &corpus(4),
            vec![member("m1"), member("m2")],
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap()
    }

    #[test_id(tnjpaq2)]
    #[test]
    fn probes_always_red_on_another_test_leave_the_round_unjudged_and_name_that_test() {
        let (mut f, mut ops) = other_test_round("other_broker_test", false);
        f.filtered = None;
        f.prior = None;
        let end = run_other_test_round(&mut f, &mut ops);
        match end {
            RoundEnd::Faulted(why) => assert!(why.contains("other_broker_test"), "{why}"),
            other => panic!("{other:?}"),
        }
        assert_eq!(f.scoped.len(), 2, "{:?}", f.scoped);
        assert!(ops.ejected.is_empty(), "{:?}", ops.ejected);
        assert!(
            ops.incidents.iter().all(|(k, _)| k != "base"),
            "{:?}",
            ops.incidents
        );
    }

    #[test_id(ttirfyx)]
    #[test]
    fn a_wide_probe_red_on_another_test_is_retried_on_the_exact_scope_and_ejects_the_owner() {
        let (mut f, mut ops) = other_test_round("other_broker_test", true);
        run_other_test_round(&mut f, &mut ops);
        assert_eq!(
            ops.ejected,
            vec![("m2".to_string(), vec!["integration-tests".to_string()])]
        );
        assert!(!f.untold.is_empty());
    }

    #[test_id(t4jv1ok)]
    #[test]
    fn a_probe_red_on_the_round_failed_test_keeps_its_verdict() {
        let (mut f, mut ops) = other_test_round("lint_x", false);
        run_other_test_round(&mut f, &mut ops);
        assert_eq!(
            ops.ejected,
            vec![("m2".to_string(), vec!["integration-tests".to_string()])]
        );
        assert!(f.untold.is_empty(), "{:?}", f.untold);
    }

    #[test_id(ttyzm9x)]
    #[test]
    fn a_red_its_named_tests_pass_on_the_full_membership_is_a_flip_not_attributed_on_the_whole_package() {
        let red = FilterRed {
            harness: vec![],
            name: "integration-tests".into(),
            named: vec![],
            failed: vec!["FAIL dir:testenv lint_x".into()],
            ..Default::default()
        };
        let mut f = Fake::new(|_, _| false);
        f.bisects = true;
        f.runs_alone = true;
        f.narrow_clears = true;
        f.filter = Some(Box::new({
            let red = red.clone();
            move |tree| tree.contains("m2").then(|| red.clone())
        }));
        f.prior = Some(red);
        let mut ops = Ops {
            graph: Some(PackageGraph {
                dirs: [("testenv".to_string(), "testenv".to_string())].into(),
                deps: Default::default(),
                ..Default::default()
            }),
            ..Ops::default()
        };
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(4),
            vec![member("m1"), member("m2")],
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        assert!(ops.ejected.is_empty(), "{:?}", ops.ejected);
        assert!(matches!(end, RoundEnd::Blocked(_)), "{end:?}");
        assert!(ops.incidents.iter().any(|(k, _)| k == "unattributed"), "{:?}", ops.incidents);
    }

    #[test_id(tcwcwii)]
    #[test]
    fn a_named_test_red_no_probe_can_reproduce_faults_the_round_without_running_the_corpus() {
        let red = FilterRed {
            harness: vec![],
            name: "integration-tests".into(),
            named: vec![],
            failed: vec!["FAIL dir:testenv lint_x".into()],
            ..Default::default()
        };
        let mut f = Fake::new(|_, _| false);
        f.prior = Some(red);
        let mut ops = Ops::default();
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(4),
            vec![member("m1"), member("m2")],
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        assert!(matches!(end, RoundEnd::Faulted(_)), "{end:?}");
        assert!(f.main_kind.is_empty());
    }

    #[test_id(th8pzv4)]
    #[test]
    fn a_round_that_loses_its_only_member_to_a_named_test_red_says_who_left() {
        let red = FilterRed {
            harness: vec![],
            name: "integration-tests".into(),
            named: vec![],
            failed: vec!["FAIL dir:testenv t".into()],
            ..Default::default()
        };
        let mut f = Fake::new(|_, _| false);
        f.bisects = true;
        f.filter = Some(Box::new({
            let red = red.clone();
            move |_| Some(red.clone())
        }));
        f.prior = Some(red);
        let mut ops = Ops::default();
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(4),
            vec![member("m1")],
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        assert_eq!(
            end,
            RoundEnd::Emptied("integration-tests red ejected every member (m1)".into())
        );
    }

    #[test_id(t5ou5fz)]
    #[test]
    fn a_red_that_ejects_one_of_two_members_names_who_left_and_who_stayed_when_the_rest_cannot_be_re_cut(
    ) {
        let mut f = Fake::new(|_, _| false);
        f.filter = Some(lint_naming("m1"));
        let mut ops = Ops {
            mender_says: BTreeMap::from([("spira-lint".to_string(), returns(&["m1"], "m1's line"))]),
            rebuilt_empty: true,
            ..Ops::default()
        };
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(4),
            vec![member("m1"), member("m2")],
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        match end {
            RoundEnd::Emptied(why) => assert!(why.contains("ejected m1, kept m2"), "{why}"),
            other => panic!("{other:?}"),
        }
    }

    #[test_id(tecw40h)]
    #[test]
    fn an_integration_red_no_member_maps_to_is_bisected_on_the_failing_crate_alone() {
        let mut f = Fake::new(|_, _| false);
        f.bisects = true;
        f.filter = Some(integration_red_when(&["m2"]));
        let mut ops = Ops {
            graph: Some(loom_graph()),
            ..Ops::default()
        };
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(3),
            three(),
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        assert_eq!(
            ops.ejected,
            vec![("m2".to_string(), vec!["integration-tests".to_string()])]
        );
        assert!(
            f.scoped[1..]
                .iter()
                .all(|p| p == &["runtime=leg_lost::pauses", "runtime=leg_lost::abandons"]),
            "{:?}",
            f.scoped
        );
        assert_eq!(land_ids(end), vec!["m1", "m3"]);
    }

    #[test_id(tsata0l)]
    #[test]
    fn an_integration_red_no_single_removal_fixes_is_left_open_and_pages_with_the_failing_test_names(
    ) {
        let mut f = Fake::new(|_, _| false);
        f.bisects = true;
        f.filter = Some(integration_red_when(&["m1", "m2", "m3"]));
        let mut ops = Ops {
            graph: Some(loom_graph()),
            ..Ops::default()
        };
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(3),
            three(),
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        assert!(matches!(end, RoundEnd::Unconverged { .. }), "{end:?}");
        assert!(ops.ejected.is_empty());
        let (kind, named) = &ops.incidents[0];
        assert_eq!(kind, "unattributed");
        assert!(
            named.iter().any(|n| n.contains("leg_lost::pauses")),
            "{named:?}"
        );
    }

    #[test_id(tlbbdnb)]
    #[test]
    fn sp_56d3l3_a_lint_red_that_ejects_the_only_member_ends_emptied_not_blocked() {
        let mut f = Fake::new(|_, _| false);
        f.filter = Some(lint_naming("m1"));
        let mut ops = Ops::default();
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(3),
            vec![member("m1")],
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        assert!(matches!(end, RoundEnd::Emptied(_)), "{end:?}");
        assert_eq!(
            ops.ejected,
            vec![("m1".to_string(), vec!["spira-lint".to_string()])]
        );
    }

    #[test_id(tfjefkt)]
    #[test]
    fn sp_evwve7_a_filter_red_naming_no_member_ejects_the_only_member_of_the_round() {
        let mut f = Fake::new(|_, _| false);
        f.bisects = true;
        f.filter = Some(Box::new(|_| {
            Some(FilterRed {
                harness: vec![],
                name: "integration-tests".into(),
                named: vec![],
                failed: vec![],
                ..Default::default()
            })
        }));
        let mut ops = Ops::default();
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(3),
            vec![member("m1")],
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        assert!(matches!(end, RoundEnd::Emptied(_)), "{end:?}");
        assert_eq!(
            ops.ejected,
            vec![("m1".to_string(), vec!["integration-tests".to_string()])]
        );
        assert_eq!(ops.owner_flags, vec![("m1".to_string(), true)]);
        assert!(ops.incidents.is_empty(), "{:?}", ops.incidents);
    }

    #[test_id(t3pf4mb)]
    #[test]
    fn a_lint_line_no_member_owns_blocks_the_round_and_never_charges_the_sole_member() {
        let mut f = Fake::new(|_, _| false);
        f.filter = Some(Box::new(|_| {
            Some(FilterRed {
                name: "spira-lint".into(),
                unnamed: vec!["member=the base itself (z) r: h.rs:3: z".into()],
                ..Default::default()
            })
        }));
        let mut ops = Ops::default();
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(3),
            vec![member("m1")],
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        match end {
            RoundEnd::Blocked(why) => assert!(why.contains("h.rs:3"), "{why}"),
            other => panic!("{other:?}"),
        }
        assert!(ops.ejected.is_empty(), "{:?}", ops.ejected);
    }

    #[test_id(t0sgopf)]
    #[test]
    fn a_lint_line_no_member_owns_blocks_the_round_after_the_named_member_is_ejected() {
        let mut f = Fake::new(|_, _| false);
        f.filter = Some(Box::new(|_| {
            Some(FilterRed {
                name: "spira-lint".into(),
                named: vec![("m1".into(), "member=m1 r: a.rs:1: x".into())],
                unnamed: vec![
                    "member=the base itself (z) r: h.rs:3: z".into(),
                    "member=the base itself (z) r: h.rs:4: z".into(),
                ],
                ..Default::default()
            })
        }));
        let mut ops = Ops {
            mender_says: BTreeMap::from([("spira-lint".to_string(), returns(&["m1"], "m1's line"))]),
            ..Ops::default()
        };
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(3),
            vec![member("m1"), member("m2")],
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        match end {
            RoundEnd::Blocked(why) => {
                assert!(why.contains("h.rs:3") && why.contains("1 more"), "{why}")
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(
            ops.ejected
                .iter()
                .map(|(id, _)| id.as_str())
                .collect::<Vec<_>>(),
            ["m1"]
        );
    }

    #[test_id(tgedtm8)]
    #[test]
    fn a_lint_red_naming_no_member_is_run_alone_and_ejects_the_member_whose_tree_is_red() {
        let mut f = Fake::new(|_, _| false);
        f.runs_alone = true;
        f.filter = Some(Box::new(|tree| {
            (tree.contains("m2") || tree.contains("m3")).then(|| FilterRed {
                harness: vec![],
                name: "spira-lint".into(),
                named: vec![],
                failed: vec![],
                ..Default::default()
            })
        }));
        let mut ops = Ops::default();
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(3),
            three(),
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        let ejected: Vec<&str> = ops.ejected.iter().map(|(m, _)| m.as_str()).collect();
        assert_eq!(ejected, ["m2", "m3"], "{:?}", ops.eject_evidence);
        assert!(
            matches!(end, RoundEnd::Land { ref members, .. } if members.len() == 1),
            "{end:?}"
        );
    }

    #[test_id(tcwq3j1)]
    #[test]
    fn a_fence_red_naming_no_member_ejects_the_member_whose_tree_fails_the_fence_and_lands_the_rest(
    ) {
        let mut f = Fake::new(|_, _| false);
        f.runs_alone = true;
        f.filter = Some(Box::new(|tree| {
            tree.contains("m2").then(|| FilterRed {
                harness: vec![],
                name: "fence-fixture-config".into(),
                named: vec![],
                failed: vec![],
                ..Default::default()
            })
        }));
        let mut ops = Ops::default();
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(3),
            three(),
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        let ejected: Vec<&str> = ops.ejected.iter().map(|(m, _)| m.as_str()).collect();
        assert_eq!(ejected, ["m2"], "{:?}", ops.eject_evidence);
        assert!(ops.incidents.is_empty(), "{:?}", ops.incidents);
        assert!(
            matches!(end, RoundEnd::Land { ref members, .. } if members.len() == 2),
            "{end:?}"
        );
    }

    fn six() -> Vec<Member> {
        ["m1", "m2", "m3", "m4", "m5", "m6"].map(member).to_vec()
    }

    #[test_id(tvww93u)]
    #[test]
    fn a_reproducible_red_whose_probes_never_isolate_an_owner_ends_unconverged_at_the_probe_ceiling(
    ) {
        let mut f = Fake::new(|_, _| false);
        f.bisects = true;
        f.filter = Some(Box::new(|tree| {
            (tree.len() >= 3).then(|| flip_red(&[RECUR]))
        }));
        let mut ops = Ops::default();
        let end = attribute_round(&mut f, &mut ops, &corpus(3), six(), budget6()).unwrap();
        assert!(
            matches!(&end, RoundEnd::Unconverged { red, probes: 8, .. } if red == "unit-tests"),
            "{end:?}"
        );
        assert_eq!(f.probes.len(), 8, "{:?}", f.probes);
        assert!(ops.ejected.is_empty());
        let kept = ops
            .unnamed
            .expect("the red is kept for the next round to convict");
        assert_eq!(kept.failed, vec![RECUR.to_string()]);
        assert_eq!(ops.incidents.len(), 1);
        assert_eq!(ops.incidents[0].0, "unattributed");
    }

    fn wide_only_red() -> FilterRed {
        FilterRed {
            name: "integration-tests".into(),
            failed: vec!["FAIL dir:testenv lint_x".into()],
            ..Default::default()
        }
    }

    fn testenv_graph() -> Ops {
        Ops {
            graph: Some(PackageGraph {
                dirs: [("testenv".to_string(), "testenv".to_string())].into(),
                deps: Default::default(),
                ..Default::default()
            }),
            diffs: vec![diff_of("m1", "testenv/a.rs"), diff_of("m2", "testenv/b.rs")],
            ..Ops::default()
        }
    }

    #[test_id(t3pwp9p)]
    #[test]
    fn a_red_the_named_tests_clear_on_the_full_membership_goes_to_the_flip_judgement_not_the_probe_ceiling() {
        let red = wide_only_red();
        let mut f = Fake::new(|_, _| false);
        f.bisects = true;
        f.narrow_clears = true;
        f.filter = Some(Box::new(move |tree| (tree.len() >= 3).then(|| red.clone())));
        let mut ops = testenv_graph();
        ops.diffs = vec![];
        let end = attribute_round(&mut f, &mut ops, &corpus(3), six(), budget6()).unwrap();
        assert!(matches!(end, RoundEnd::Blocked(_)), "{end:?}");
        assert!(f.scoped.len() <= 2, "{:?}", f.scoped);
        assert!(ops.ejected.is_empty());
        assert!(ops.unnamed.is_some(), "the red is kept for the next round");
    }

    #[test_id(tbankfp)]
    #[test]
    fn two_mapped_members_cleared_on_the_exact_tests_are_probed_on_the_package_within_four_runs() {
        let red = wide_only_red();
        let mut f = Fake::new(|_, _| false);
        f.bisects = true;
        f.narrow_clears = true;
        f.filter = Some(Box::new(move |tree| {
            tree.contains("m2").then(|| red.clone())
        }));
        let mut ops = testenv_graph();
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(4),
            vec![member("m1"), member("m2")],
            budget6(),
        )
        .unwrap();
        assert!(
            f.scoped.len() <= 4,
            "{} probes: {:?}",
            f.scoped.len(),
            f.scoped
        );
        assert_eq!(
            ops.ejected,
            vec![("m2".to_string(), vec!["integration-tests".to_string()])]
        );
        assert_eq!(land_ids(end), vec!["m1"]);
    }

    fn probed_as(verdict: bool, output: &str) -> Probed {
        Probed {
            verdict: Some(verdict),
            output: output.into(),
            kept: String::new(),
        }
    }

    #[test_id(t5rf2r6)]
    #[test]
    fn a_repeated_scope_and_member_set_is_answered_from_the_record_and_not_charged() {
        let mut probes = Probes::new(3);
        let scope = vec!["a".to_string()];
        let mut ran = 0;
        for order in [["m2", "m1"], ["m1", "m2"]] {
            let members: Vec<Member> = order.map(member).to_vec();
            let got = probes.run(&scope, &members, || {
                ran += 1;
                probed_as(false, "said")
            });
            assert_eq!(got.output, "said");
        }
        assert_eq!((ran, probes.used), (1, 1));
        probes.run(&["b".to_string()], &[member("m1"), member("m2")], || {
            ran += 1;
            probed_as(true, "")
        });
        assert_eq!((ran, probes.used), (2, 2), "another scope is another probe");
    }

    #[test_id(tu6bp2y)]
    #[test]
    fn a_probe_with_no_verdict_is_asked_again_and_charged_again() {
        let mut probes = Probes::new(3);
        let mut ran = 0;
        for _ in 0..2 {
            probes.run(&[], &[member("m1")], || {
                ran += 1;
                Probed::none()
            });
        }
        assert_eq!((ran, probes.used), (2, 2));
    }

    #[test_id(tu9saku)]
    #[test]
    fn the_control_keeps_the_output_a_later_ask_for_the_same_set_returns() {
        let mut probes = Probes::new(3);
        let members = [member("m1"), member("m2")];
        assert!(matches!(
            probes.control(&[vec![]], &members, &mut |_, _| probed_as(
                false,
                "the red's output"
            )),
            Control::Red
        ));
        let again = probes.run(&[], &members, || unreachable!("answered from the record"));
        assert_eq!(again.output, "the red's output");
    }

    #[test_id(t8xnxyq)]
    #[test]
    fn the_known_green_prefix_is_the_longest_head_already_run_green() {
        let mut probes = Probes::new(6);
        let members = ["m1", "m2", "m3", "m4"].map(member).to_vec();
        probes.run(&[], &members[..1], || probed_as(true, ""));
        probes.run(&[], &members[..2], || probed_as(true, ""));
        probes.run(&[], &members[..3], || probed_as(false, ""));
        probes.run(&["w".to_string()], &members[..3], || probed_as(true, ""));
        assert_eq!(probes.green_prefix(&[], &members), 2);
        assert_eq!(probes.green_prefix(&["w".to_string()], &members), 3);
    }

    #[test_id(tvpofbe)]
    #[test]
    fn a_lint_red_naming_no_member_is_filed_once_and_does_not_run_the_corpus_again() {
        let mut f = Fake::new(|_, _| false);
        f.bisects = true;
        f.filter = Some(Box::new(|tree| {
            (tree.len() >= 3).then(|| FilterRed {
                harness: vec![],
                name: "spira-lint".into(),
                named: vec![],
                failed: vec![],
                ..Default::default()
            })
        }));
        let mut ops = Ops::default();
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(3),
            three(),
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        assert!(matches!(end, RoundEnd::Unconverged { .. }), "{end:?}");
        assert_eq!(
            ops.incidents,
            vec![("unattributed".to_string(), vec!["spira-lint".to_string()])]
        );
        assert!(ops.ejected.is_empty());
        assert_eq!(f.main_kind.len(), 1);
    }

    #[test_id(tngvmwr)]
    #[test]
    fn a_sole_member_red_on_suites_no_one_owns_is_ejected_on_each_suite_and_the_round_ends_emptied()
    {
        let mut ops = Ops::default();
        let suites = vec!["test-01.sh".to_string(), "test-02.sh".to_string()];
        let end = eject_sole_member_on_suites(
            &mut ops,
            &[member("m1")],
            "unattributed red test-01.sh,test-02.sh",
            &suites,
        )
        .unwrap();
        assert!(
            matches!(&end, RoundEnd::Emptied(why) if why.contains("test-01.sh,test-02.sh") && why.contains("m1")),
            "{end:?}"
        );
        assert_eq!(ops.ejected, vec![("m1".to_string(), suites)]);
    }

    #[test_id(tvf7eni)]
    #[test]
    fn an_unattributed_red_with_the_base_unmoved_goes_straight_to_the_judge() {
        let mut f =
            Fake::new(|s, tree| s == "test-01.sh" && (tree.contains("m1") || tree.contains("m2")));
        let mut ops = Ops::default();
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(4),
            three(),
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        assert!(matches!(end, RoundEnd::Blocked(_)));
        assert_eq!(
            ops.judged,
            vec![(
                vec!["test-01.sh".to_string()],
                vec!["m1".to_string(), "m2".to_string(), "m3".to_string()]
            )]
        );
        assert!(ops.incidents.is_empty());
        assert!(ops.ejected.is_empty());
        assert_eq!(f.main_kind.len(), 1, "no retry: the base did not move");
    }

    #[test_id(ticm5n1)]
    #[test]
    fn an_unattributed_red_is_retried_once_on_the_moved_base_then_judged() {
        let mut f =
            Fake::new(|s, tree| s == "test-01.sh" && (tree.contains("m1") || tree.contains("m2")));
        let mut ops = Ops {
            moves: vec!["base2".into(), "base3".into()],
            ..Ops::default()
        };
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(4),
            three(),
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        assert!(matches!(end, RoundEnd::Blocked(_)));
        assert_eq!(
            f.bases,
            vec!["base2".to_string()],
            "retried once, never twice"
        );
        assert_eq!(f.main_kind.len(), 2);
        assert_eq!(
            f.main_kind[1],
            (MainKind::Verify, vec!["test-01.sh".to_string()])
        );
        assert_eq!(ops.judged.len(), 1);
    }

    #[test_id(trwt5qk)]
    #[test]
    fn an_unattributed_red_that_clears_on_the_moved_base_lands() {
        let moved = std::rc::Rc::new(std::cell::Cell::new(false));
        let m2 = moved.clone();
        let mut f = Fake::new(move |s, tree| {
            !m2.get() && s == "test-01.sh" && (tree.contains("m1") || tree.contains("m2"))
        });
        f.on_base = Some(moved);
        let mut ops = Ops {
            moves: vec!["base2".into()],
            ..Ops::default()
        };
        let end = attribute_round(
            &mut f,
            &mut ops,
            &corpus(4),
            three(),
            Budget {
                slots: 6,
                maxpar: 2,
            },
        )
        .unwrap();
        assert!(
            matches!(end, RoundEnd::Land { ref members, .. } if members.len() == 3),
            "{end:?}"
        );
        assert!(ops.judged.is_empty());
        assert!(ops.ejected.is_empty());
    }

    #[test_id(t1vu8fh)]
    #[test]
    fn a_suite_with_no_result_at_the_end_is_red_not_green() {
        struct Silent(Fake);
        impl RoundRunner for Silent {
            fn set_members(&mut self, m: &[Member]) {
                self.0.set_members(m)
            }
            fn set_base(&mut self, sha: &str) {
                self.0.set_base(sha)
            }
            fn start_main(&mut self, k: MainKind, s: &[String]) -> Result<(), String> {
                self.0.start_main(k, s)
            }
            fn poll_main(&mut self) -> Result<MainPoll, String> {
                let mut p = self.0.poll_main()?;
                p.results.retain(|(s, _)| s != "test-01.sh");
                Ok(p)
            }
            fn stop_main(&mut self) -> Result<(), String> {
                self.0.stop_main()
            }
            fn launch(&mut self, j: &Job) -> Result<(), String> {
                self.0.launch(j)
            }
            fn poll_jobs(&mut self) -> Vec<(u64, JobResult)> {
                self.0.poll_jobs()
            }
            fn now(&self) -> u64 {
                self.0.now()
            }
            fn wait(&mut self) {
                self.0.wait()
            }
        }
        let mut f = Silent(Fake::new(|_, _| false));
        let s = drive(
            &mut f,
            &Ops::default(),
            MainKind::Corpus,
            &corpus(3),
            &three(),
            Budget {
                slots: 4,
                maxpar: 2,
            },
        )
        .unwrap();
        assert_eq!(s.decision.records.len(), 1);
        assert_eq!(s.decision.records[0].suite, "test-01.sh");
        assert_eq!(
            s.decision.flaky,
            vec!["test-01.sh".to_string()],
            "its reruns were green"
        );
    }

    /// Runs a round of `members` whose mender is unsure (or silent); nobody may leave.
    fn unsure_round(mut f: Fake, mut ops: Ops, members: Vec<Member>, red: &str) -> RoundEnd {
        let end = attribute_round(&mut f, &mut ops, &corpus(3), members, budget6()).unwrap();
        assert!(ops.ejected.is_empty(), "{:?} {:?}", ops.ejected, ops.eject_evidence);
        assert!(ops.asked_menders.iter().any(|r| r == red), "{:?}", ops.asked_menders);
        end
    }

    fn blocked_without_a_mender(f: Fake, ops: Ops, members: Vec<Member>, red: &str) {
        let end = unsure_round(f, ops, members, red);
        assert!(matches!(&end, RoundEnd::Blocked(_)), "{end:?}");
    }

    #[test_id(tkcoiv4)]
    #[test]
    fn an_image_build_red_one_member_changes_the_recipe_for_blocks_when_the_mender_is_unsure() {
        let mut f = Fake::new(|_, _| false);
        f.compiler = Some(image_broken_while("m2"));
        let ops = Ops {
            diffs: vec![md("m2", "flake.nix", "+x\n"), md("m1", "doc/x.md", "+p\n")],
            ..Ops::default()
        };
        blocked_without_a_mender(f, ops, three(), WORKSPACE_BUILD);
    }

    #[test_id(tjqj35d)]
    #[test]
    fn a_compiler_error_at_a_file_one_member_touches_faults_when_the_mender_is_unsure_and_no_probe_can_run() {
        let mut f = Fake::new(|_, _| false);
        f.compiler = Some(broken_by(&["m2"]));
        let ops = Ops {
            diffs: vec![md("m2", "lc/src/callers.rs", "+x\n"), md("m1", "doc/x.md", "+p\n")],
            ..Ops::default()
        };
        let end = unsure_round(f, ops, three(), WORKSPACE_BUILD);
        assert!(matches!(&end, RoundEnd::Faulted(_)), "{end:?}");
    }

    #[test_id(tcab7yb)]
    #[test]
    fn a_manifest_error_two_members_touch_blocks_when_the_mender_is_unsure() {
        let mut f = Fake::new(|_, _| false);
        f.bisects = true;
        f.compiler = Some(Box::new(|_| {
            Some("error: duplicate key\n  --> spira-lc/Cargo.toml:44:1\n".to_string())
        }));
        let ops = Ops {
            diffs: vec![
                md("m1", "spira-lc/Cargo.toml", "+libc = \"0.2\"\n"),
                md("m2", "spira-lc/Cargo.toml", "+libc = \"0.2\"\n"),
            ],
            ..Ops::default()
        };
        blocked_without_a_mender(f, ops, three(), WORKSPACE_BUILD);
    }

    #[test_id(t08439c)]
    #[test]
    fn a_signal_death_one_member_touches_the_runner_for_blocks_when_the_mender_is_unsure() {
        let mut f = Fake::new(|_, _| false);
        f.aborts_with = Some(("m2".into(), ABORT.into()));
        let ops = Ops {
            diffs: vec![md("m2", "round-vm/src/run.rs", "+x\n"), md("m1", "doc/x.md", "+p\n")],
            ..Ops::default()
        };
        blocked_without_a_mender(f, ops, three(), RUNNER_ABORT);
    }

    #[test_id(t48c20y)]
    #[test]
    fn an_undeclared_key_fault_one_member_changes_a_key_for_blocks_when_the_mender_is_unsure() {
        let mut f = Fake::new(|_, _| false);
        f.aborts_with = Some(("m2".into(), UNDECLARED.into()));
        let ops = Ops {
            config_changes: vec![("m2".into(), "retires x_secs".into())],
            ..Ops::default()
        };
        blocked_without_a_mender(f, ops, three(), CONFIG_FAULT);
    }

    #[test_id(t0axx9o)]
    #[test]
    fn a_lint_red_naming_one_member_ejects_nobody_when_the_mender_is_unsure_and_no_run_proves_it() {
        let mut f = Fake::new(|_, _| false);
        let named = lint_naming("m2");
        f.filter = Some(Box::new(move |tree| {
            if tree.len() >= 3 { named(tree) } else { None }
        }));
        f.bisects = true;
        let end = unsure_round(f, Ops::default(), three(), "spira-lint");
        assert!(matches!(end, RoundEnd::Unconverged { .. }), "{end:?}");
    }

    #[test_id(t7zndcl)]
    #[test]
    fn a_fence_red_naming_one_member_ejects_nobody_when_the_mender_is_unsure() {
        let mut f = Fake::new(|_, _| false);
        f.filter = Some(Box::new(|tree| {
            (tree.len() >= 3).then(|| FilterRed {
                name: "fence-x".into(),
                named: vec![("m2".into(), "member=m2 fence-x: a.rs:1: x".into())],
                ..Default::default()
            })
        }));
        f.bisects = true;
        let end = unsure_round(f, Ops::default(), three(), "fence-x");
        assert!(matches!(end, RoundEnd::Unconverged { .. } | RoundEnd::Blocked(_)), "{end:?}");
    }
}
