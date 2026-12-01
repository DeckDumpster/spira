//! `--pr-stall-check` — PR-mode stall detector. For each stalled bead, in the order a red
//! check is tested first (the likeliest cause, sp-45rmp): red check -> escalate; allow_auto_
//! merge=false -> escalate once per repo; CONFLICTING -> requeue the delivery so landing
//! rebases next pass; otherwise -> arm auto-merge.

use spira_config::bounded::Counted as _;
use crate::incident::{self, Finding};
use crate::lc;
use crate::log::log;
use crate::seams;
use spira_store::lc_call::LcClient;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

pub struct Cfg {
    pub stall_secs: i64,
    pub gh_bin: String,
    pub gh_timeout: Duration,
}

impl Cfg {
    /// The check's config from the configured stall threshold in minutes.
    pub fn from_mins(stall_mins: i64, gh_bin: String, gh_timeout: Duration) -> Cfg {
        Cfg { stall_secs: stall_mins * 60, gh_bin, gh_timeout }
    }
}

impl Default for Cfg {
    fn default() -> Self {
        Cfg {
            stall_secs: 60 * 60,
            gh_bin: "gh".to_string(),
            gh_timeout: Duration::from_secs(5),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    EscalateRed,
    EscalateAutoMergeOff,
    RequeueConflicting,
    ArmAutoMerge,
}

const RED_CONCLUSIONS: [&str; 5] = ["FAILURE", "CANCELLED", "TIMED_OUT", "STALE", "ACTION_REQUIRED"];

/// `concls` is the comma-joined `statusCheckRollup[].conclusion` list the bash's `--jq`
/// produced. Red iff any token exactly matches one of the five failing conclusions —
/// mirroring the bash's `,${concls},` / `*,X,*` wrap-and-match, not a substring search.
pub fn is_red(concls: &str) -> bool {
    concls
        .split(',')
        .any(|c| RED_CONCLUSIONS.contains(&c))
}

/// The pure decision — red outranks auto-merge-off outranks CONFLICTING outranks arming,
/// exactly the bash's if/elif chain.
pub fn decide(red: bool, allow_auto_merge_false: bool, mergeable_conflicting: bool) -> Action {
    if red {
        Action::EscalateRed
    } else if allow_auto_merge_false {
        Action::EscalateAutoMergeOff
    } else if mergeable_conflicting {
        Action::RequeueConflicting
    } else {
        Action::ArmAutoMerge
    }
}

/// Anything but a literal `true`/`false` is unknown — a failed read or a null field must
/// never be taken for `false`.
fn parse_bool(text: &str) -> Option<bool> {
    match text.trim() {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

struct PrFacts {
    mergeable: String,
    concls: String,
    allow_auto_merge: Option<bool>,
}

fn gh_counted(cfg: &Cfg, verb: &str, repo_path: &str, args: &[&str]) -> std::io::Result<std::process::Output> {
    forge::spend::counted_output(&forge::telemetry::sink(), &format!("watchtower:{verb}"), args, || {
        Command::new("timeout").arg(format!("{}", cfg.gh_timeout.as_secs())).arg(&cfg.gh_bin).args(args).current_dir(repo_path).counted().output()
    })
}

fn gh_pr_facts(cfg: &Cfg, repo_path: &str, bead_id: &str) -> PrFacts {
    let branch = format!("spira/{bead_id}");
    let out = gh_counted(cfg, "pr-stall", repo_path, &["pr", "view", &branch, "--json", "mergeable,statusCheckRollup", "--jq",
        "[(.mergeable // \"\"), ((.statusCheckRollup // []) | map(.conclusion // \"\") | join(\",\"))] | join(\"\\t\")"]);
    let (mergeable, concls) = match out {
        Ok(o) if o.status.success() => {
            // Only the trailing newline, never `trim_end()`: an empty conclusions list
            // leaves the tab as the last character before it, and `trim_end()` treats a
            // tab as whitespace too — stripping it collapses `"CONFLICTING\t"` to
            // `"CONFLICTING"`, and `split_once('\t')` then finds no tab to split on at
            // all, silently discarding a real (empty) value instead of parsing it.
            let text = String::from_utf8_lossy(&o.stdout).trim_end_matches('\n').to_string();
            match text.split_once('\t') {
                Some((a, b)) => (a.to_string(), b.to_string()),
                None => (String::new(), String::new()),
            }
        }
        _ => (String::new(), String::new()),
    };
    let aam_out = gh_counted(cfg, "pr-stall", repo_path, &["api", "repos/{owner}/{repo}", "--jq", ".allow_auto_merge"]);
    let allow_auto_merge = match aam_out {
        Ok(o) if o.status.success() => parse_bool(&String::from_utf8_lossy(&o.stdout)),
        _ => None,
    };
    PrFacts {
        mergeable,
        concls,
        allow_auto_merge,
    }
}

pub struct Stalled {
    pub id: String,
    pub repo: String,
    pub age_secs: i64,
    pub version: String,
}

/// Every pr-mode delivery in PR_OPEN for longer than `stall_secs`, with the registry repo
/// whose checkout carries its branch. A row no repo carries is skipped, as an unregistered
/// repo always was. `None` is `open` unread: spira-lc unreachable.
pub fn gather_stalled(reg: &spira_config::repos::Registry, open: Option<Vec<lc::DeliveryRow>>, now: i64, cfg: &Cfg) -> Option<Vec<Stalled>> {
    let repo_of = |id: &str| {
        let refname = format!("refs/heads/spira/{id}");
        reg.all().into_iter().find(|name| reg.root(name).map(|root| crate::git::ref_exists(Some(&root), &refname)).unwrap_or(false))
    };
    Some(stalled_in(open?, &repo_of, now, cfg.stall_secs))
}

/// The PR_OPEN rows that are pr-mode, older than `stall_secs`, and whose branch some repo carries.
pub fn stalled_in(rows: Vec<lc::DeliveryRow>, repo_of: &dyn Fn(&str) -> Option<String>, now: i64, stall_secs: i64) -> Vec<Stalled> {
    rows.into_iter()
        .filter(|row| row.mode == "pr")
        .filter_map(|row| {
            let age_secs = now - row.entered_at?;
            if age_secs < stall_secs {
                return None;
            }
            let repo = repo_of(&row.id)?;
            Some(Stalled { id: row.id, repo, age_secs, version: row.version })
        })
        .collect()
}

/// Beads CERTIFIED for longer than `stall_secs` in a pr-mode repo with no PR_OPEN delivery:
/// the landing pass never opened their pull request. Pure over its inputs.
pub fn unopened(
    certified: &[lc::BeadRow],
    open_ids: &[String],
    repo_of: &dyn Fn(&str) -> Option<String>,
    is_pr: &dyn Fn(&str) -> bool,
    now: i64,
    stall_secs: i64,
) -> Vec<(String, String, i64)> {
    certified
        .iter()
        .filter(|b| !open_ids.contains(&b.id))
        .filter_map(|b| {
            let age = now - b.since?;
            if age < stall_secs {
                return None;
            }
            let repo = repo_of(&b.id)?;
            is_pr(&repo).then(|| (b.id.clone(), repo, age))
        })
        .collect()
}

/// What one pass positively read, which is all that can end an alarm it raised.
#[derive(Debug, Default)]
pub struct Seen {
    /// The unopened references standing; `None` when the store did not answer.
    unopened: Option<Vec<String>>,
    /// Each stalled bead's repo and id; `None` when the store did not answer.
    stalled: Option<Vec<(String, String)>>,
    /// The stalled beads whose checks were read and are not red.
    not_red: Vec<String>,
    /// The repos read as allowing auto-merge.
    auto_merge_on: Vec<String>,
}

impl Seen {
    /// Whether the condition behind `reference`, one of this check's, has ended.
    pub fn ended(&self, reference: &str) -> bool {
        if reference.starts_with("incident:pr-stall-unopened:") {
            return self.unopened.as_ref().is_some_and(|u| !u.iter().any(|s| s == reference));
        }
        let Some(stalled) = &self.stalled else { return false };
        if let Some(key) = reference.strip_prefix("incident:pr-stall-checks-red:") {
            return !stalled.iter().any(|(repo, id)| format!("{repo}:{id}") == key) || self.not_red.iter().any(|k| k == key);
        }
        reference
            .strip_prefix("incident:pr-stall-auto-merge-off:")
            .is_some_and(|name| !stalled.iter().any(|(repo, _)| repo == name) || self.auto_merge_on.iter().any(|r| r == name))
    }
}

fn escalate_unopened(reg: &spira_config::repos::Registry, open: Option<&[lc::DeliveryRow]>, now: i64, act: &Acting, raise: &mut dyn FnMut(&Finding)) -> Option<Vec<String>> {
    let Acting { lc, cfg, db, home_repo } = *act;
    let open_ids: Vec<String> = open?.iter().map(|r| r.id.clone()).collect();
    let certified = lc::beads_in_on(lc, "CERTIFIED")?;
    let mut standing = Vec::new();
    let repo_of = |id: &str| {
        let refname = format!("refs/heads/spira/{id}");
        reg.all().into_iter().find(|n| reg.root(n).map(|r| crate::git::ref_exists(Some(&r), &refname)).unwrap_or(false))
    };
    let is_pr = |repo: &str| reg.land(repo) == "pr";
    for (id, repo, age) in unopened(&certified, &open_ids, &repo_of, &is_pr, now, (30 * 60).min(cfg.stall_secs)) {
        let body = format!(
            "PR stall: bead {id} in pr-mode repo {repo} has been CERTIFIED for {} minutes and no pull request is open.\n\nThe landing pass opens it; check that its walk is not held (SPIRA_BATCHER_FORGE_ENABLE) and that the branch exists in the repository checkout.\n",
            age / 60
        );
        let f = Finding::new(db, home_repo, &format!("PR STALL: {id} in {repo} is certified with no pull request"), &body)
            .priority(1)
            .reference(format!("incident:pr-stall-unopened:{repo}:{id}"))
            .cause("pr-stall-unopened");
        standing.extend(f.reference.clone());
        raise(&f);
        log(&format!("watchtower: pr-stall-check: {id} in {repo} certified {age}s with no pull request — escalated"));
    }
    Some(standing)
}

pub fn run(now: i64, run_dir: &Path, db: &str, home_repo: &str, cfg: &Cfg) {
    let Some(lc) = lc::client() else {
        log("watchtower: pr-stall-check skipped — spira-lc is unreachable");
        return;
    };
    let registry = match seams::registry() {
        Ok(r) => r,
        Err(e) => {
            log(&format!("watchtower: pr-stall-check skipped — {e}"));
            return;
        }
    };
    let seen = pass(&registry, now, &Acting { lc: &lc, cfg, db, home_repo }, &mut |f| {
        incident::alarm(f);
    });
    incident::clear_ended(run_dir, |r| seen.ended(r));
}

/// One check pass over `reg`: certified-but-unopened escalations, then each stalled PR handled
/// by its repo's facts. Nothing is filed, requeued or armed when the store cannot answer.
fn pass(reg: &spira_config::repos::Registry, now: i64, act: &Acting, raise: &mut dyn FnMut(&Finding)) -> Seen {
    let open = lc::pr_open_on(act.lc);
    let mut seen = Seen { unopened: escalate_unopened(reg, open.as_deref(), now, act, raise), ..Seen::default() };
    let Some(stalled) = gather_stalled(reg, open, now, act.cfg) else {
        log("watchtower: pr-stall-check skipped — spira-lc is unreachable");
        return seen;
    };
    seen.stalled = Some(stalled.iter().map(|s| (s.repo.clone(), s.id.clone())).collect());
    let found = !stalled.is_empty() || seen.unopened.as_ref().is_some_and(|u| !u.is_empty());
    for s in stalled {
        let repo_path = match reg.root(&s.repo) {
            Some(p) if Path::new(&p).join(".git").exists() => p,
            _ => continue,
        };
        let facts = gh_pr_facts(act.cfg, &repo_path, &s.id);
        if facts.allow_auto_merge.is_none() {
            log(&format!(
                "watchtower: pr-stall-check: allow_auto_merge unknown for {} — read failed or field absent",
                s.repo
            ));
        }
        // A failed read of the pull request leaves both facts empty.
        if !facts.mergeable.is_empty() && !is_red(&facts.concls) {
            seen.not_red.push(format!("{}:{}", s.repo, s.id));
        }
        if facts.allow_auto_merge == Some(true) {
            seen.auto_merge_on.push(s.repo.clone());
        }
        handle(&s, &repo_path, &facts, act, raise);
    }
    if found {
        log("watchtower: pr-stall-check complete");
    }
    seen
}

/// The red-checks escalation for `s`; one per bead, its ref scoped by repo and bead.
fn red_finding(s: &Stalled, db: &str, home_repo: &str) -> Finding {
    let body = format!(
        "PR stall: bead {} in repo {} has been waiting {} minutes with a failing check.\n\nAuto-merge cannot fire while checks are red, so arming it is a no-op. Fix or override the failing check on this pull request.\n",
        s.id, s.repo, s.age_secs / 60
    );
    Finding::new(db, home_repo, &format!("PR STALL: {} in {} has a failing check — auto-merge cannot fire", s.id, s.repo), &body)
        .priority(1)
        .reference(format!("incident:pr-stall-checks-red:{}:{}", s.repo, s.id))
        .cause("pr-stall-checks-red")
}

/// The auto-merge-off escalation for `s`; one per repo, whichever bead found it.
fn auto_merge_off_finding(s: &Stalled, db: &str, home_repo: &str) -> Finding {
    let body = format!(
        "PR stall: bead {} in repo {} has been waiting {} minutes.\n\nThe repository has allow_auto_merge=false. Auto-merge can never fire until it is enabled.\n\nEnable it: GitHub → repository Settings → General → Allow auto-merge.\n\nBead {} will remain stalled until this is enabled.\n",
        s.id, s.repo, s.age_secs / 60, s.id
    );
    Finding::new(db, home_repo, &format!("PR STALL: {} allow_auto_merge=false — enable it to unblock", s.repo), &body)
        .priority(1)
        .reference(format!("incident:pr-stall-auto-merge-off:{}", s.repo))
        .cause("pr-stall-auto-merge-off")
}

/// What the check does for one stalled bead given the repo's facts: escalate through `raise`,
/// requeue through `lc`, or arm auto-merge through the configured `gh`.
/// The store, config and filing identity one check pass acts with.
struct Acting<'a> {
    lc: &'a LcClient,
    cfg: &'a Cfg,
    db: &'a str,
    home_repo: &'a str,
}

fn handle(s: &Stalled, repo_path: &str, facts: &PrFacts, act: &Acting, raise: &mut dyn FnMut(&Finding)) {
    let Acting { lc, cfg, db, home_repo } = *act;
    let red = is_red(&facts.concls);
    let conflicting = facts.mergeable == "CONFLICTING";
    match decide(red, facts.allow_auto_merge == Some(false), conflicting) {
        Action::EscalateRed => {
            raise(&red_finding(s, db, home_repo));
            log(&format!("watchtower: pr-stall-check: {} in {} has a failing check (age {}s) — escalated", s.id, s.repo, s.age_secs));
        }
        Action::EscalateAutoMergeOff => {
            raise(&auto_merge_off_finding(s, db, home_repo));
            log(&format!("watchtower: pr-stall-check: {} allow_auto_merge=false (bead {}, age {}s) — escalated", s.repo, s.id, s.age_secs));
        }
        Action::RequeueConflicting => {
            let requeued = lc::requeue_pr_open_on(lc, &s.id, &s.version);
            log(&format!(
                "watchtower: pr-stall-check: {} in {} is CONFLICTING — {}",
                s.id,
                s.repo,
                if requeued { "requeued to trigger rebase" } else { "requeue refused or spira-lc unreachable" }
            ));
        }
        Action::ArmAutoMerge => {
            let arm = forge::cmds::pr_automerge(&ConfiguredGh(cfg), Path::new(repo_path), &format!("spira/{}", s.id), "squash");
            if arm.code == 0 {
                log(&format!("watchtower: pr-stall-check: armed auto-merge for {} in {}", s.id, s.repo));
            } else {
                let why: String = arm.lines.iter().map(|l| format!(": {l}")).collect();
                log(&format!("watchtower: pr-stall-check: could not arm auto-merge for {} in {} (age {}s){why}", s.id, s.repo, s.age_secs));
            }
        }
    }
}

/// The forge crate's port over this check's configured client and timeout.
struct ConfiguredGh<'a>(&'a Cfg);

impl forge::ports::Gh for ConfiguredGh<'_> {
    fn call(&self, repo: Option<&Path>, args: &[&str]) -> forge::ports::GhOut {
        let mut c = Command::new("timeout");
        c.arg(format!("{}", self.0.gh_timeout.as_secs())).arg(&self.0.gh_bin).args(args);
        if let Some(repo) = repo {
            c.current_dir(repo);
        }
        match c.counted().output() {
            Ok(o) => forge::ports::GhOut { code: o.status.code().unwrap_or(-1), stdout: o.stdout },
            Err(_) => forge::ports::GhOut { code: -1, stdout: Vec::new() },
        }
    }

    fn call_merged(&self, repo: Option<&Path>, args: &[&str], _input: Option<&[u8]>) -> forge::ports::GhOut {
        self.call(repo, args)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tuzt8ww)]
    #[test]
    fn a_certified_bead_with_no_pull_request_is_a_stall_only_in_a_pr_repo() {
        let row = |id: &str, since| lc::BeadRow { id: id.into(), tip: "t".into(), since: Some(since) };
        let certified = [row("sp-old", 0), row("sp-new", 3000), row("sp-open", 0), row("sp-q", 0)];
        let repo_of = |id: &str| Some(if id == "sp-q" { "qrepo" } else { "prrepo" }.to_string());
        let is_pr = |r: &str| r == "prrepo";
        let got = unopened(&certified, &["sp-open".to_string()], &repo_of, &is_pr, 3600, 1800);
        assert_eq!(got, vec![("sp-old".to_string(), "prrepo".to_string(), 3600)]);
    }

    // covers: UC-ops-detection-remediation-28
    #[test_id(tk6ncfn)]
    #[test]
    fn red_outranks_everything_else() {
        assert_eq!(decide(true, true, true), Action::EscalateRed);
    }

    // covers: UC-ops-detection-remediation-28
    #[test_id(taexdwx)]
    #[test]
    fn auto_merge_off_outranks_conflicting() {
        assert_eq!(decide(false, true, true), Action::EscalateAutoMergeOff);
    }

    // covers: UC-ops-detection-remediation-28
    #[test_id(ttqfaul)]
    #[test]
    fn conflicting_requeues_when_neither_red_nor_auto_merge_off() {
        assert_eq!(decide(false, false, true), Action::RequeueConflicting);
    }

    // covers: UC-ops-detection-remediation-28
    #[test_id(tae81w7)]
    #[test]
    fn otherwise_arms_auto_merge() {
        assert_eq!(decide(false, false, false), Action::ArmAutoMerge);
    }

    // covers: UC-ops-detection-remediation-28
    #[test_id(tczgebd)]
    #[test]
    fn is_red_matches_exact_tokens_not_substrings() {
        assert!(is_red("FAILURE"));
        assert!(is_red("SUCCESS,FAILURE"));
        assert!(is_red("CANCELLED,SUCCESS"));
        assert!(!is_red("SUCCESS,SUCCESS"));
        assert!(!is_red(""));
        // A conclusion string that merely CONTAINS "FAILURE" as a substring of a longer
        // token must not match — tokens are compared whole.
        assert!(!is_red("NOTAFAILURE"));
    }

    use crate::lc::scripted::scripted_by;

    fn stalled(id: &str) -> Stalled {
        Stalled { id: id.into(), repo: "testrepo".into(), age_secs: 5400, version: "3".into() }
    }

    fn facts(mergeable: &str, concls: &str, allow_auto_merge: Option<bool>) -> PrFacts {
        PrFacts { mergeable: mergeable.into(), concls: concls.into(), allow_auto_merge }
    }

    const REQUIRES_A_CHECK: &str = r#"{"checks":[{"context":"gate"}]}"#;

    /// A `gh` that logs its argv and answers the two reads `gh_pr_facts` makes, on a base that
    /// requires a check and shows the arm.
    fn stub_gh(d: &std::path::Path, aam: &str, view: &str) -> Cfg {
        stub_gh_on(d, aam, view, REQUIRES_A_CHECK)
    }

    fn stub_gh_on(d: &std::path::Path, aam: &str, view: &str, protection: &str) -> Cfg {
        let gh = d.join("gh");
        let log = d.join("gh.log");
        testkit::write_exe(
            &gh,
            &format!(
                "#!/bin/sh\necho \"$*\" >> {}\ncase \"$*\" in\n  *required_status_checks*) printf '%s\\n' '{protection}' ;;\n  *baseRefName*) echo '{{\"baseRefName\":\"main\"}}' ;;\n  *autoMergeRequest,state*) echo '{{\"autoMergeRequest\":{{}},\"state\":\"OPEN\"}}' ;;\n  *'api repos/'*) printf '%s\\n' '{aam}' ;;\n  *'pr view'*) printf '{view}\\n' ;;\nesac\n",
                log.display()
            ),
        );
        Cfg { stall_secs: 3600, gh_bin: gh.to_str().unwrap().into(), gh_timeout: Duration::from_secs(5) }
    }

    fn gh_calls(d: &std::path::Path) -> String {
        std::fs::read_to_string(d.join("gh.log")).unwrap_or_default()
    }

    fn acted(s: &Stalled, f: &PrFacts, lc: &LcClient, cfg: &Cfg, repo_path: &str) -> Vec<Finding> {
        let mut raised = Vec::new();
        handle(s, repo_path, f, &Acting { lc, cfg, db: "db", home_repo: "spira" }, &mut |x| raised.push(x.clone()));
        raised
    }

    fn no_store() -> LcClient {
        scripted_by(&[]).1
    }

    // covers: UC-ops-detection-remediation-27 UC-ops-detection-remediation-28
    #[test_id(tjhexvl)]
    #[test]
    fn a_stalled_pr_in_a_repo_with_auto_merge_off_files_one_stall_scoped_to_the_repo() {
        let d = testkit::TempDir::new("wt-prs-aam-off");
        let cfg = stub_gh(&d, "false", "");
        let off = facts("MERGEABLE", "", Some(false));
        let first = acted(&stalled("sp-testA"), &off, &no_store(), &cfg, d.to_str().unwrap());
        let second = acted(&stalled("sp-testB"), &off, &no_store(), &cfg, d.to_str().unwrap());
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].reference.as_deref(), Some("incident:pr-stall-auto-merge-off:testrepo"));
        assert_eq!(first[0].reference, second[0].reference, "two stalled beads of one repo are one incident");
        assert_eq!(first[0].cause.as_deref(), Some("pr-stall-auto-merge-off"));
        assert!(first[0].title.contains("PR STALL") && first[0].title.contains("testrepo"));
        assert!(!gh_calls(&d).contains("pr merge"), "a repo that cannot auto-merge is not asked to");
    }

    // covers: UC-ops-detection-remediation-27 UC-ops-detection-remediation-28
    #[test_id(tgl8y0c)]
    #[test]
    fn a_failing_check_is_filed_per_bead_and_arming_is_not_attempted() {
        let d = testkit::TempDir::new("wt-prs-red");
        let cfg = stub_gh(&d, "true", "");
        let red = facts("CONFLICTING", "SUCCESS,FAILURE", Some(false));
        let raised = acted(&stalled("sp-testR"), &red, &no_store(), &cfg, d.to_str().unwrap());
        assert_eq!(raised.len(), 1);
        assert_eq!(raised[0].reference.as_deref(), Some("incident:pr-stall-checks-red:testrepo:sp-testR"));
        assert_eq!(raised[0].cause.as_deref(), Some("pr-stall-checks-red"));
        assert!(gh_calls(&d).is_empty());
    }

    // covers: UC-ops-detection-remediation-28
    #[test_id(trczogt)]
    #[test]
    fn a_stalled_pr_in_a_repo_with_auto_merge_on_is_armed_and_nothing_is_filed() {
        let d = testkit::TempDir::new("wt-prs-arm");
        let cfg = stub_gh(&d, "true", "");
        let raised = acted(&stalled("sp-test2"), &facts("MERGEABLE", "SUCCESS", Some(true)), &no_store(), &cfg, d.to_str().unwrap());
        assert!(raised.is_empty());
        let merges: Vec<String> = gh_calls(&d).lines().filter(|l| l.starts_with("pr merge")).map(str::to_string).collect();
        assert_eq!(merges, ["pr merge --auto --squash spira/sp-test2"]);
    }

    #[test_id(tid54c8)]
    #[test]
    fn a_stalled_pr_on_a_base_that_requires_no_check_is_never_merged() {
        let d = testkit::TempDir::new("wt-prs-unprotected");
        let cfg = stub_gh_on(&d, "true", "", "{}");
        let raised = acted(&stalled("sp-test3"), &facts("MERGEABLE", "SUCCESS", Some(true)), &no_store(), &cfg, d.to_str().unwrap());
        assert!(raised.is_empty());
        assert!(gh_calls(&d).contains("required_status_checks"), "{}", gh_calls(&d));
        assert!(!gh_calls(&d).contains("pr merge"), "{}", gh_calls(&d));
    }

    // covers: UC-ops-detection-remediation-28
    #[test_id(tx64uv4)]
    #[test]
    fn a_conflicting_pr_is_requeued_as_the_harness_with_its_version_and_not_armed_or_filed() {
        let d = testkit::TempDir::new("wt-prs-conflict");
        let cfg = stub_gh(&d, "true", "");
        let (t, lc) = scripted_by(&[("show sp-testC", 0, r#"{"bead":{"tip":"abc1234"}}"#), ("event delivery", 0, "")]);
        let raised = acted(&stalled("sp-testC"), &facts("CONFLICTING", "", Some(true)), &lc, &cfg, d.to_str().unwrap());
        assert!(raised.is_empty());
        assert!(gh_calls(&d).is_empty(), "arming a conflicting PR cannot help");
        let seen = t.seen.lock().unwrap();
        let event = seen.iter().find(|a| a[0] == "event").expect("the delivery event");
        assert_eq!(event[..8], ["event", "delivery", "sp-testC", "--expect", "PR_OPEN", "--version", "3", "--actor"]);
        assert_eq!(event[8], "harness");
        assert!(event[10].contains("Requeued") && event[10].contains("abc1234"), "{}", event[10]);
    }

    // covers: UC-ops-detection-remediation-28
    #[test_id(to7jyaa)]
    #[test]
    fn a_read_gh_could_not_make_is_unknown_and_is_never_taken_for_auto_merge_off() {
        let d = testkit::TempDir::new("wt-prs-unknown");
        let mut cfg = stub_gh(&d, "not-a-bool", "MERGEABLE\\tSUCCESS");
        let read = gh_pr_facts(&cfg, d.to_str().unwrap(), "sp-x");
        assert_eq!((read.mergeable.as_str(), read.concls.as_str(), read.allow_auto_merge), ("MERGEABLE", "SUCCESS", None));
        assert_eq!(decide(is_red(&read.concls), read.allow_auto_merge == Some(false), false), Action::ArmAutoMerge);
        cfg.gh_bin = "does/not/exist/gh".into();
        let none = gh_pr_facts(&cfg, d.to_str().unwrap(), "sp-x");
        assert_eq!((none.mergeable.as_str(), none.allow_auto_merge), ("", None));
    }

    // covers: UC-ops-detection-remediation-27 UC-ops-detection-remediation-28
    #[test_id(tmiwk7x)]
    #[test]
    fn only_stale_pr_mode_deliveries_whose_branch_some_repo_carries_are_stalled() {
        let row = |id: &str, mode: &str, at: i64| lc::DeliveryRow { id: id.into(), mode: mode.into(), entered_at: Some(at), version: "3".into() };
        let rows = vec![row("sp-stale", "pr", 100), row("sp-fresh", "pr", 3500), row("sp-queue", "queue", 100), row("sp-nowhere", "pr", 100), lc::DeliveryRow { entered_at: None, ..row("sp-undated", "pr", 0) }];
        let repo_of = |id: &str| (id != "sp-nowhere").then(|| "testrepo".to_string());
        let got = stalled_in(rows, &repo_of, 3700, 3600);
        assert_eq!(got.iter().map(|s| (s.id.as_str(), s.repo.as_str(), s.age_secs)).collect::<Vec<_>>(), vec![("sp-stale", "testrepo", 3600)]);
    }

    // covers: UC-ops-detection-remediation-28
    #[test_id(tgv3o2a)]
    #[test]
    fn the_stall_scan_asks_the_store_for_pr_open_deliveries_only() {
        let (t, lc) = scripted_by(&[("list", 0, r#"[{"bead_id":"sp-a","mode":"pr","entered_at":5,"version":"3"}]"#)]);
        let rows = lc::pr_open_on(&lc).expect("rows");
        assert_eq!(rows.len(), 1);
        assert_eq!(t.seen.lock().unwrap()[0], ["list", "--delivery", "--state", "PR_OPEN"]);
        assert!(lc::pr_open_on(&scripted_by(&[("list", 2, "cannot tell")]).1).is_none(), "an unreachable store is not an empty one");
    }

    /// A pr-mode repo `testrepo` whose checkout carries the branches `spira/<id>` for `ids`, as a registry.
    fn world(d: &std::path::Path, ids: &[&str]) -> spira_config::repos::Registry {
        let repo = d.join("testrepo");
        std::fs::create_dir_all(&repo).unwrap();
        let git = |args: &[&str]| assert!(Command::new("git").args(args).current_dir(&repo).output().unwrap().status.success(), "{args:?}");
        git(&["init", "-q"]);
        git(&["-c", "user.email=t@t", "-c", "user.name=t", "commit", "-q", "--allow-empty", "-m", "base"]);
        for id in ids {
            git(&["branch", &format!("spira/{id}")]);
        }
        let map = format!("testrepo|{}|pr|origin/main||\n", repo.display());
        spira_config::repos::Registry::new(Some(&map), &Default::default(), d)
    }

    fn passed(reg: &spira_config::repos::Registry, lc: &LcClient, cfg: &Cfg) -> Vec<Finding> {
        let mut raised = Vec::new();
        pass(reg, 10_000, &Acting { lc, cfg, db: "db", home_repo: "spira" }, &mut |f| raised.push(f.clone()));
        raised
    }

    // covers: UC-ops-detection-remediation-28
    #[test_id(t5zn0r6)]
    #[test]
    fn a_pass_over_a_stale_pr_in_an_auto_merge_off_repo_files_the_repo_scoped_stall() {
        let d = testkit::TempDir::new("wt-prs-pass");
        let reg = world(d.path(), &["sp-stale", "sp-fresh"]);
        let cfg = stub_gh(&d, "false", "MERGEABLE\\tSUCCESS");
        let rows = r#"[{"bead_id":"sp-stale","mode":"pr","entered_at":4000,"version":"3"},{"bead_id":"sp-fresh","mode":"pr","entered_at":9000,"version":"3"},{"bead_id":"sp-unknown","mode":"pr","entered_at":1,"version":"3"}]"#;
        let (t, lc) = scripted_by(&[("list --delivery", 0, rows), ("list --state CERTIFIED", 0, "[]")]);
        let raised = passed(&reg, &lc, &cfg);
        assert_eq!(raised.len(), 1, "{raised:?}");
        assert_eq!(raised[0].reference.as_deref(), Some("incident:pr-stall-auto-merge-off:testrepo"));
        assert!(raised[0].body.contains("sp-stale") && !raised[0].body.contains("sp-fresh"));
        assert!(t.seen.lock().unwrap().iter().all(|a| a[0] == "list"), "nothing but reads went to the store");
    }

    // covers: UC-ops-detection-remediation-28
    #[test_id(txvmh8z)]
    #[test]
    fn a_pass_with_an_unreachable_store_files_nothing_arms_nothing_and_requeues_nothing() {
        let d = testkit::TempDir::new("wt-prs-pass-down");
        let reg = world(d.path(), &["sp-stale"]);
        let cfg = stub_gh(&d, "false", "CONFLICTING\\t");
        let (t, lc) = scripted_by(&[("list", 2, "cannot tell")]);
        assert!(passed(&reg, &lc, &cfg).is_empty());
        assert!(gh_calls(&d).is_empty());
        assert!(t.seen.lock().unwrap().iter().all(|a| a[0] == "list"), "no event was sent");
    }

    // covers: UC-ops-detection-remediation-28
    #[test_id(tv5na49)]
    #[test]
    fn the_configured_stall_minutes_are_what_decides_a_stall() {
        let d = testkit::TempDir::new("wt-prs-mins");
        let reg = world(d.path(), &["sp-stale"]);
        let rows = r#"[{"bead_id":"sp-stale","mode":"pr","entered_at":8200,"version":"3"}]"#;
        let (_, lc) = scripted_by(&[("list --delivery", 0, rows), ("list --state CERTIFIED", 0, "[]")]);
        let stub = stub_gh(&d, "false", "MERGEABLE\\tSUCCESS");
        let with = |mins| Cfg::from_mins(mins, stub.gh_bin.clone(), stub.gh_timeout);
        assert_eq!(with(30).stall_secs, 1800);
        assert_eq!(passed(&reg, &lc, &with(30)).len(), 1, "30 minutes old against a 30 minute threshold");
        assert!(passed(&reg, &lc, &with(31)).is_empty(), "and not against 31: the threshold is the configured one");
    }

    #[test_id(t0zjymw)]
    #[test]
    fn one_pass_reads_the_pr_open_deliveries_once() {
        let reg = spira_config::repos::Registry::new(Some(""), &Default::default(), Path::new("no/such/home"));
        let rows = r#"[{"bead_id":"sp-stale","mode":"pr","entered_at":4000,"version":"3"}]"#;
        let (t, lc) = scripted_by(&[("list --delivery", 0, rows), ("list --state CERTIFIED", 0, "[]")]);
        passed(&reg, &lc, &Cfg::default());
        let asked = t.seen.lock().unwrap().iter().filter(|a| a[..] == ["list", "--delivery", "--state", "PR_OPEN"]).count();
        assert_eq!(asked, 1);
    }

    // Spawns git through `world`: a certified bead is judged only if a checkout carries its branch.
    #[test_id(tebyhk9)]
    #[test]
    fn a_pass_that_cannot_read_the_certified_rows_still_scans_for_stalls() {
        let d = testkit::TempDir::new("wt-prs-nocert");
        let reg = world(d.path(), &["sp-stale"]);
        let cfg = stub_gh(&d, "false", "MERGEABLE\\tSUCCESS");
        let rows = r#"[{"bead_id":"sp-stale","mode":"pr","entered_at":4000,"version":"3"}]"#;
        let (_, lc) = scripted_by(&[("list --delivery", 0, rows), ("list --state CERTIFIED", 2, "cannot tell")]);
        let mut raised = Vec::new();
        let seen = pass(&reg, 10_000, &Acting { lc: &lc, cfg: &cfg, db: "db", home_repo: "spira" }, &mut |f| raised.push(f.clone()));
        assert!(!seen.ended("incident:pr-stall-unopened:testrepo:sp-stale"), "unopened is unknown, so no alarm ends");
        assert_eq!(raised.len(), 1, "{raised:?}");
    }

    // Spawns git through `world`, so the certified bead below would be reported if the pass judged it.
    #[test_id(tam84t1)]
    #[test]
    fn a_pass_that_cannot_read_the_deliveries_reports_no_certified_bead_unopened() {
        let d = testkit::TempDir::new("wt-prs-nodeliv");
        let reg = world(d.path(), &["sp-stale"]);
        let certified = r#"[{"bead_id":"sp-stale","tip":"t","since":1}]"#;
        let (_, lc) = scripted_by(&[("list --delivery", 2, "cannot tell"), ("list --state CERTIFIED", 0, certified)]);
        let mut raised = Vec::new();
        let seen = pass(&reg, 10_000, &Acting { lc: &lc, cfg: &Cfg::default(), db: "db", home_repo: "spira" }, &mut |f| raised.push(f.clone()));
        assert!(raised.is_empty(), "{raised:?}");
        assert!(!seen.ended("incident:pr-stall-unopened:testrepo:sp-stale"), "unopened is unknown, so no alarm ends");
    }

    #[test_id(t1e6nnc)]
    #[test]
    fn a_pass_with_no_stall_logs_nothing_and_one_with_a_stall_says_it_completed() {
        let d = testkit::TempDir::new("wt-prs-lines");
        let reg = world(d.path(), &["sp-stale"]);
        let cfg = stub_gh(&d, "false", "MERGEABLE\\tSUCCESS");
        let (_, quiet) = scripted_by(&[("list --delivery", 0, "[]"), ("list --state CERTIFIED", 0, "[]")]);
        crate::log::capture::start();
        assert!(passed(&reg, &quiet, &cfg).is_empty());
        assert_eq!(crate::log::capture::take(), Vec::<String>::new());
        let rows = r#"[{"bead_id":"sp-stale","mode":"pr","entered_at":4000,"version":"3"}]"#;
        let (_, stale) = scripted_by(&[("list --delivery", 0, rows), ("list --state CERTIFIED", 0, "[]")]);
        assert_eq!(passed(&reg, &stale, &cfg).len(), 1);
        let said = crate::log::capture::take();
        assert_eq!(said.last().map(String::as_str), Some("watchtower: pr-stall-check complete"), "{said:?}");
    }

    #[test_id(t7whl3c)]
    #[test]
    fn a_pr_alarm_ends_only_when_the_pass_read_that_it_did() {
        const RED: &str = "incident:pr-stall-checks-red:r:sp-a";
        const OFF: &str = "incident:pr-stall-auto-merge-off:r";
        const UNOPENED: &str = "incident:pr-stall-unopened:r:sp-a";
        let blind = Seen::default();
        assert!([RED, OFF, UNOPENED].iter().all(|r| !blind.ended(r)));
        let gone = Seen { unopened: Some(vec![]), stalled: Some(vec![]), ..Seen::default() };
        assert!([RED, OFF, UNOPENED].iter().all(|r| gone.ended(r)));
        let still = Seen { unopened: Some(vec![UNOPENED.into()]), stalled: Some(vec![("r".into(), "sp-a".into())]), ..Seen::default() };
        assert!([RED, OFF, UNOPENED].iter().all(|r| !still.ended(r)), "stalled with its pull request unread");
        let mended = Seen { not_red: vec!["r:sp-a".into()], auto_merge_on: vec!["r".into()], ..still };
        assert!(mended.ended(RED) && mended.ended(OFF));
    }
}
