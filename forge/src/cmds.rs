//! One function per verb (DESIGN.md §3.1), each returning the lines to print and the exit
//! code — ported from forge.sh's case branches. Fail-closed answers (`pending`, `UNKNOWN`,
//! `unknown`, `unprotected`, `?`, empty) are the same word forge.sh printed for "cannot tell".

use crate::finished::{Finished, Key, Witness};
use crate::ports::{strip_escapes, Gh, GhOut, Proc};
use crate::time::epoch;
use crate::zipread;
use serde_json::Value;
use std::path::Path;

pub use spira_config::redact::redact_line;

#[derive(Debug, Clone)]
pub struct Out {
    pub code: i32,
    pub lines: Vec<String>,
}

fn ok(lines: Vec<String>) -> Out {
    Out { code: 0, lines }
}
fn fail(lines: Vec<String>) -> Out {
    Out { code: 1, lines }
}

fn jstr(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::to_string)
}
fn first_elem(v: &Value) -> Option<&Value> {
    v.as_array().and_then(|a| a.first())
}
fn parse(bytes: &[u8]) -> Option<Value> {
    serde_json::from_slice(bytes).ok()
}

// ── pr-create ────────────────────────────────────────────────────────────────────────────

/// This installation's open PRs as (number, head branch); the gh exit code when the listing
/// cannot be read.
fn list_mine(gh: &dyn Gh, repo: &Path) -> Result<Vec<(i64, String)>, i32> {
    let listed = gh.call(
        Some(repo),
        &[
            "pr",
            "list",
            "--state",
            "open",
            "--author",
            "@me",
            "--json",
            "number,headRefName",
        ],
    );
    let Some(Value::Array(open)) = listed.ok().then(|| parse(&listed.stdout)).flatten() else {
        return Err(listed.code);
    };
    Ok(open
        .iter()
        .map(|p| {
            (
                p.get("number").and_then(Value::as_i64).unwrap_or_default(),
                jstr(p, "headRefName").unwrap_or_default(),
            )
        })
        .collect())
}

/// `<number> <headRefName>` per open PR from this installation's identity; exit 1 and nothing
/// when the listing cannot be read, so a caller never takes unreadable for none.
pub fn pr_list_mine(gh: &dyn Gh, repo: &Path) -> Out {
    match list_mine(gh, repo) {
        Ok(open) => ok(open.into_iter().map(|(n, h)| format!("{n} {h}")).collect()),
        Err(_) => fail(vec![]),
    }
}

/// One open PR per repo from this installation's identity, whoever opens it. Unreadable
/// listing refuses too: a control that cannot check must not wave the PR through.
pub fn pr_preflight(gh: &dyn Gh, repo: &Path, head: &str, second_pr_why: &str) -> Out {
    let open = match list_mine(gh, repo) {
        Ok(open) => open,
        Err(127) => {
            warn!("forge pr-create: gh is not on PATH (or SPIRA_GH does not resolve) — cannot check this installation's open PRs on {}, refusing to open {head}", repo.display());
            return fail(vec![String::new()]);
        }
        Err(code) => {
            warn!("forge pr-create: cannot list this installation's open PRs on {} (gh exited {code}) — refusing to open {head}", repo.display());
            return fail(vec![String::new()]);
        }
    };
    let open: Vec<String> = open
        .iter()
        .filter(|(_, h)| h != head)
        .map(|(n, h)| format!("#{n} ({h})"))
        .collect();
    if !open.is_empty() {
        let why = second_pr_why.trim();
        if why.is_empty() {
            warn!(
                "forge pr-create: refusing {head}: this installation already has open PR {} on {} — one open PR per repo; set QUEUE_SECOND_PR_CONSIDERED=\"<why>\" to open a second",
                open.join(", "),
                repo.display()
            );
            return fail(vec![String::new()]);
        }
        warn!(
            "forge pr-create: SECOND_PR_CONSIDERED opening {head} beside {}: {why}",
            open.join(", ")
        );
    }
    ok(vec![])
}

pub fn pr_create(
    gh: &dyn Gh,
    repo: &Path,
    head: &str,
    base: &str,
    title: &str,
    body: &[u8],
    second_pr_why: &str,
) -> Out {
    let pre = pr_preflight(gh, repo, head, second_pr_why);
    if pre.code != 0 {
        return pre;
    }
    let r = gh.change_merged(
        Some(repo),
        &[
            "pr",
            "create",
            "--head",
            head,
            "--base",
            base,
            "--title",
            title,
            "--body-file",
            "-",
        ],
        Some(body),
    );
    if !r.ok() {
        warn!("forge pr-create: create failed for {head}: {}", gh_said(&r));
        return fail(vec![String::new()]);
    }
    let n = gh.call(
        Some(repo),
        &["pr", "view", head, "--json", "number", "-q", ".number"],
    );
    let number = n.text().trim().to_string();
    if !n.ok() || number.is_empty() {
        warn!(
            "forge pr-create: created a PR for {head} but could not read its number back: {}",
            gh_said(&n)
        );
        return fail(vec![String::new()]);
    }
    ok(vec![number])
}

/// What a `gh` call printed, without credentials. One line: callers keep only the last.
fn gh_said(r: &GhOut) -> String {
    let printed = [&r.stdout, &r.stderr]
        .iter()
        .flat_map(|b| {
            strip_escapes(&String::from_utf8_lossy(b))
                .lines()
                .map(|l| redact_line(l.trim()))
                .filter(|l| !l.is_empty())
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>()
        .join(" | ");
    let cut: String = printed.chars().take(600).collect();
    format!("gh exited {}: {cut}", r.code)
}

// ── pr-number ────────────────────────────────────────────────────────────────────────────

pub fn pr_number(gh: &dyn Gh, repo: &Path, head: &str) -> Out {
    let n = gh.call(
        Some(repo),
        &["pr", "view", head, "--json", "number", "-q", ".number"],
    );
    ok(vec![n.text().trim().to_string()])
}

// ── pr-list-queue ────────────────────────────────────────────────────────────────────────

pub fn pr_list_queue(gh: &dyn Gh, repo: &Path) -> Out {
    let r = gh.call(
        Some(repo),
        &[
            "pr",
            "list",
            "--state",
            "open",
            "--json",
            "number,headRefName",
        ],
    );
    let mut lines = Vec::new();
    if let Some(Value::Array(items)) = parse(&r.stdout) {
        for pr in items {
            let h = jstr(&pr, "headRefName").unwrap_or_default();
            if h.starts_with("spira/queue/") {
                if let Some(n) = pr.get("number") {
                    lines.push(n.to_string());
                }
            }
        }
    }
    ok(lines)
}

// ── pr-list-open (new) ──────────────────────────────────────────────────────────────────

/// `<number> <headRefName>` per open PR — the superset `land_pr`'s dedup scan needs
/// (DESIGN.md §3.1, §6).
pub fn pr_list_open(gh: &dyn Gh, repo: &Path) -> Out {
    let r = gh.call(
        Some(repo),
        &[
            "pr",
            "list",
            "--state",
            "open",
            "--json",
            "number,headRefName",
        ],
    );
    let mut lines = Vec::new();
    if let Some(Value::Array(items)) = parse(&r.stdout) {
        for pr in items {
            let h = jstr(&pr, "headRefName").unwrap_or_default();
            if let Some(n) = pr.get("number").and_then(Value::as_i64) {
                lines.push(format!("{n} {h}"));
            }
        }
    }
    ok(lines)
}

// ── pr-mergeability ──────────────────────────────────────────────────────────────────────

pub fn pr_mergeability(gh: &dyn Gh, repo: &Path, pr_n: &str) -> Out {
    let r = gh.call(
        Some(repo),
        &["pr", "view", pr_n, "--json", "mergeable,mergeStateStatus"],
    );
    let word = (|| {
        let v = parse(&r.stdout)?;
        let m = jstr(&v, "mergeable").unwrap_or_default().to_uppercase();
        let ms = jstr(&v, "mergeStateStatus")
            .unwrap_or_default()
            .to_uppercase();
        if m == "CONFLICTING" || ms == "DIRTY" {
            Some("DIRTY")
        } else if m == "MERGEABLE" {
            Some("CLEAN")
        } else {
            Some("UNKNOWN")
        }
    })()
    .unwrap_or("UNKNOWN");
    ok(vec![word.to_string()])
}

// ── pr-state ─────────────────────────────────────────────────────────────────────────────

pub fn pr_state(gh: &dyn Gh, repo: &Path, selector: &str) -> Out {
    let r = gh.call(
        Some(repo),
        &["pr", "view", selector, "--json", "state", "-q", ".state"],
    );
    let st = r.text().trim().to_string();
    let word = match st.as_str() {
        "OPEN" => "open",
        "MERGED" => "merged",
        "CLOSED" => "closed",
        _ => "unknown",
    };
    ok(vec![word.to_string()])
}

// ── pr-checks ────────────────────────────────────────────────────────────────────────────

/// Every check on a PR as `<STATUS> <CONCLUSION> <name>`. A commit status has no run status:
/// it reads COMPLETED unless it is still pending. Silent when the PR cannot be read.
pub fn pr_checks(gh: &dyn Gh, repo: &Path, selector: &str) -> Out {
    let r = gh.call(
        Some(repo),
        &["pr", "view", selector, "--json", "statusCheckRollup"],
    );
    let Some(checks) = parse(&r.stdout)
        .and_then(|v| v.get("statusCheckRollup").cloned())
        .and_then(|c| c.as_array().cloned())
    else {
        return ok(vec![]);
    };
    let lines = checks
        .iter()
        .map(|c| {
            let state = jstr(c, "state").unwrap_or_default();
            let status = jstr(c, "status").unwrap_or_else(|| {
                if matches!(state.as_str(), "PENDING" | "EXPECTED") {
                    "IN_PROGRESS".into()
                } else {
                    "COMPLETED".into()
                }
            });
            let conclusion = jstr(c, "conclusion").unwrap_or(state);
            let name = jstr(c, "name")
                .or_else(|| jstr(c, "context"))
                .unwrap_or_default();
            format!(
                "{status} {} {name}",
                if conclusion.is_empty() {
                    "-"
                } else {
                    &conclusion
                }
            )
        })
        .collect();
    ok(lines)
}

// ── pr-merge-commit ──────────────────────────────────────────────────────────────────────

pub fn pr_merge_commit(gh: &dyn Gh, repo: &Path, selector: &str) -> Out {
    let r = gh.call(
        Some(repo),
        &[
            "pr",
            "view",
            selector,
            "--json",
            "mergeCommit",
            "-q",
            ".mergeCommit.oid",
        ],
    );
    let sha = r.text().trim().to_string();
    if r.code == 0 && !sha.is_empty() && sha != "null" {
        ok(vec![sha])
    } else {
        fail(vec![])
    }
}

// ── pr-red ───────────────────────────────────────────────────────────────────────────────

const PR_RED_BAD: [&str; 5] = [
    "FAILURE",
    "CANCELLED",
    "TIMED_OUT",
    "STALE",
    "ACTION_REQUIRED",
];
const PR_RED_MAX_LINES: usize = 20;

/// The failed step's name, from the job's own record.
fn failed_step(gh: &dyn Gh, repo: &Path, job_id: &str) -> Option<String> {
    let endpoint = format!("repos/{{owner}}/{{repo}}/actions/jobs/{job_id}");
    let r = gh.call(Some(repo), &["api", &endpoint]);
    let v = parse(&r.stdout)?;
    v.get("steps")?
        .as_array()?
        .iter()
        .find(|s| {
            jstr(s, "conclusion").is_some_and(|c| PR_RED_BAD.contains(&c.to_uppercase().as_str()))
        })
        .and_then(|s| jstr(s, "name"))
}

/// The output of the named step: from the last group marker before its first `##[error]` line
/// (the first one after the step's own group, when the log has it), through that line, markers
/// and timestamps dropped.
fn failed_step_lines(log: &str, step: Option<&str>) -> Vec<String> {
    let lines: Vec<&str> = log.lines().collect();
    let own = step.and_then(|s| {
        lines
            .iter()
            .position(|l| l.contains("##[group]") && l.contains(s))
    });
    let Some(err) = lines
        .iter()
        .enumerate()
        .position(|(i, l)| l.contains("##[error]") && own.is_none_or(|g| i > g))
    else {
        return vec![];
    };
    let from = lines[..err]
        .iter()
        .rposition(|l| l.contains("##[group]"))
        .unwrap_or(0);
    let shown: Vec<String> = lines[from..=err]
        .iter()
        .filter(|l| !l.contains("##[endgroup]"))
        .map(|l| {
            let l = match l.split_once(' ') {
                Some((t, rest)) if t.ends_with('Z') && t.contains('T') => rest,
                _ => l,
            };
            l.replace("##[group]", "")
                .replace("##[error]", "")
                .trim()
                .to_string()
        })
        .filter(|l| !l.is_empty())
        .collect();
    let skip = shown.len().saturating_sub(PR_RED_MAX_LINES);
    shown[skip..].to_vec()
}

/// A PR whose required check is red: `head <sha>`, then per failing job `job <name>`, its
/// `step <name>`, the `fail-line: <text>` lines of its log and the `step-line: <text>` lines of the
/// failed step. Silent when nothing is red or it cannot be read —
/// never a guess at red.
pub fn pr_red(gh: &dyn Gh, repo: &Path, selector: &str) -> Out {
    let r = gh.call(
        Some(repo),
        &[
            "pr",
            "view",
            selector,
            "--json",
            "headRefOid,statusCheckRollup",
        ],
    );
    let Some(v) = parse(&r.stdout) else {
        return ok(vec![]);
    };
    let Some(checks) = v.get("statusCheckRollup").and_then(Value::as_array) else {
        return ok(vec![]);
    };
    let mut lines = Vec::new();
    for c in checks {
        let concl = jstr(c, "conclusion").unwrap_or_default();
        if !PR_RED_BAD.contains(&concl.as_str()) {
            continue;
        }
        if lines.is_empty() {
            lines.push(format!(
                "head {}",
                jstr(&v, "headRefOid").unwrap_or_default()
            ));
        }
        lines.push(format!("job {}", jstr(c, "name").unwrap_or_default()));
        let job_id = jstr(c, "detailsUrl")
            .and_then(|u| {
                u.rsplit_once("/job/").map(|(_, id)| {
                    id.chars()
                        .take_while(char::is_ascii_digit)
                        .collect::<String>()
                })
            })
            .filter(|id| !id.is_empty());
        if let Some(id) = job_id {
            let step = failed_step(gh, repo, &id);
            if let Some(step) = &step {
                lines.push(format!("step {step}"));
            }
            let log = crate::ports::job_log(gh, repo, id);
            for l in log
                .text()
                .lines()
                .filter(|l| l.contains("FAIL") || l.contains("not ok"))
                .take(PR_RED_MAX_LINES)
            {
                lines.push(format!("fail-line: {}", l.trim()));
            }
            for l in failed_step_lines(&log.text(), step.as_deref()) {
                lines.push(format!("step-line: {l}"));
            }
        }
    }
    ok(lines)
}

// ── pr-automerge (new) ───────────────────────────────────────────────────────────────────

/// [`pr_automerge`]'s exit when it made no merge call because the base requires no check.
pub const PR_AUTOMERGE_UNPROTECTED: i32 = 3;

/// Arms auto-merge; `method` is `merge`, `squash` or `rebase`, empty meaning squash. Exit 0
/// armed, 1 not armed, [`PR_AUTOMERGE_UNPROTECTED`] with one `unprotected:` line. On a base
/// that requires no status check gh merges at once instead of arming, so no merge call is made
/// there, and only a read-back autoMergeRequest counts as armed: a merged PR does not.
pub fn pr_automerge(gh: &dyn Gh, repo: &Path, selector: &str, method: &str) -> Out {
    let flag = match method {
        "" | "squash" => "--squash",
        "merge" => "--merge",
        "rebase" => "--rebase",
        _ => return fail(vec![]),
    };
    let view = |fields: &str| {
        parse(
            &gh.call(Some(repo), &["pr", "view", selector, "--json", fields])
                .stdout,
        )
    };
    let Some(base) = view("baseRefName")
        .and_then(|v| jstr(&v, "baseRefName"))
        .filter(|b| !b.is_empty())
    else {
        return unprotected(repo, None);
    };
    if !requires_a_check(gh, repo, &base) {
        return unprotected(repo, Some(&base));
    }
    let armed = gh.change(Some(repo), &["pr", "merge", "--auto", flag, selector]);
    if !armed.ok() {
        timed_out("pr merge", &armed);
        return fail(vec![]);
    }
    match view("autoMergeRequest,state") {
        Some(v) if v.get("autoMergeRequest").is_some_and(|a| !a.is_null()) => ok(vec![]),
        _ => fail(vec![]),
    }
}

/// True only when the forge positively shows a required status check; any other answer is no.
fn requires_a_check(gh: &dyn Gh, repo: &Path, base: &str) -> bool {
    let path =
        format!("repos/{{owner}}/{{repo}}/branches/{base}/protection/required_status_checks");
    let r = gh.call(Some(repo), &["api", &path]);
    r.ok()
        && parse(&r.stdout).is_some_and(|v| {
            ["checks", "contexts"].iter().any(|k| {
                v.get(*k)
                    .and_then(Value::as_array)
                    .is_some_and(|a| !a.is_empty())
            })
        })
}

fn unprotected(repo: &Path, base: Option<&str>) -> Out {
    let (subject, base) = match base {
        Some(b) => (format!("{b} requires no status check"), b),
        None => (
            "the pull request's base could not be read".to_string(),
            "<base>",
        ),
    };
    let dir = repo.display();
    let line = format!("unprotected: {subject} — run forge branch-protect {dir} {base} <check>, naming a check its CI reports");
    Out {
        code: PR_AUTOMERGE_UNPROTECTED,
        lines: vec![line],
    }
}

/// The reconciler: arms every open batch PR (`spira/queue/*`) that has no auto-merge
/// request. One `armed <n>` / `unprotected <n>` / `failed <n>` line per PR touched; exit 1 if
/// any failed.
pub fn pr_arm_queue(gh: &dyn Gh, repo: &Path, method: &str) -> Out {
    let r = gh.call(
        Some(repo),
        &[
            "pr",
            "list",
            "--state",
            "open",
            "--json",
            "number,headRefName,autoMergeRequest",
        ],
    );
    let Some(Value::Array(items)) = parse(&r.stdout) else {
        return if r.ok() {
            ok(vec![])
        } else {
            fail(vec!["failed list".into()])
        };
    };
    let mut lines = Vec::new();
    let mut bad = false;
    for pr in items {
        let batch = jstr(&pr, "headRefName")
            .unwrap_or_default()
            .starts_with("spira/queue/");
        let unarmed = pr.get("autoMergeRequest").is_none_or(|a| a.is_null());
        let Some(n) = pr.get("number").map(|n| n.to_string()) else {
            continue;
        };
        if !batch || !unarmed {
            continue;
        }
        match pr_automerge(gh, repo, &n, method).code {
            0 => lines.push(format!("armed {n}")),
            PR_AUTOMERGE_UNPROTECTED => lines.push(format!("unprotected {n}")),
            _ => {
                bad = true;
                lines.push(format!("failed {n}"));
            }
        }
    }
    if bad {
        fail(lines)
    } else {
        ok(lines)
    }
}

/// The gate workflow for the repository named `name`: its `name=Workflow` pair in `table`,
/// else `default`.
pub fn workflow_for<'a>(default: &'a str, table: &'a str, name: Option<&str>) -> &'a str {
    let Some(name) = name.filter(|n| !n.is_empty()) else {
        return default;
    };
    table
        .split_whitespace()
        .filter_map(|p| p.split_once('='))
        .find(|(n, w)| *n == name && !w.is_empty())
        .map_or(default, |(_, w)| w)
}

// ── check-status ─────────────────────────────────────────────────────────────────────────

/// True when the branch has runs of some workflow and the repository has no workflow of the
/// named one: the name is mapped wrong, so waiting for it can never end. A workflow that
/// exists but has not run yet, or a listing that failed, is not a mapping fault.
fn other_workflow_ran(gh: &dyn Gh, repo: &Path, branch: &str, workflow: &str) -> bool {
    let rl = gh.call(
        Some(repo),
        &[
            "run",
            "list",
            "--branch",
            branch,
            "--json",
            "workflowName",
            "--limit",
            "1",
        ],
    );
    if rl.code != 0 || first_elem(&parse(&rl.stdout).unwrap_or(Value::Array(vec![]))).is_none() {
        return false;
    }
    let wl = gh.call(
        Some(repo),
        &[
            "workflow", "list", "--all", "--json", "name", "--limit", "200",
        ],
    );
    if wl.code != 0 {
        return false;
    }
    let Some(Value::Array(list)) = parse(&wl.stdout) else {
        return false;
    };
    !list
        .iter()
        .any(|w| jstr(w, "name").as_deref() == Some(workflow))
}

pub fn check_status(
    gh: &dyn Gh,
    proc: &dyn Proc,
    repo: &Path,
    workflow: &str,
    branch: &str,
    finished: &Finished,
) -> Out {
    if branch.is_empty() {
        // Without a branch there is no way to tell two PRs sharing a head commit apart
        // (law-a-control-that-cannot-check-must-refuse): report pending, never a guess.
        return ok(vec!["pending".into()]);
    }
    let run_list = gh.call(
        Some(repo),
        &[
            "run",
            "list",
            "--branch",
            branch,
            "--workflow",
            workflow,
            "--json",
            "databaseId,attempt,status,conclusion,headSha,url",
            "--limit",
            "1",
        ],
    );
    let listed = parse(&run_list.stdout);
    let listed_empty = run_list.code == 0
        && listed
            .as_ref()
            .and_then(Value::as_array)
            .is_some_and(Vec::is_empty);
    let rl = listed.unwrap_or(Value::Array(vec![]));
    let first = first_elem(&rl);
    let key = first.and_then(|r| Key::of("check-status", repo, workflow, branch, r));
    if let Some(held) = key.as_ref().and_then(|k| finished.get(k)) {
        return held;
    }
    let reads = Witness::new(gh, proc);
    let (gh, proc): (&dyn Gh, &dyn Proc) = (&reads, &reads);
    let run_id = first
        .and_then(|r| r.get("databaseId"))
        .map(|v| v.to_string());
    let run_status = first.and_then(|r| jstr(r, "status")).unwrap_or_default();
    let run_conclusion = first
        .and_then(|r| jstr(r, "conclusion"))
        .unwrap_or_default();
    let head_sha = first.and_then(|r| jstr(r, "headSha")).unwrap_or_default();
    let run_url = first.and_then(|r| jstr(r, "url")).unwrap_or_default();

    let missing_workflow =
        run_list.code == 0 && run_id.is_none() && other_workflow_ran(gh, repo, branch, workflow);
    let mut status = if missing_workflow {
        "harness_fault".to_string()
    } else if run_id.is_none() || run_status != "completed" {
        "pending".to_string()
    } else {
        match run_conclusion.as_str() {
            "success" => "green".to_string(),
            "skipped" | "neutral" | "stale" | "cancelled" => "harness_fault".to_string(),
            _ => "red".to_string(),
        }
    };

    let mut jobs_json = String::new();
    let mut build_err_lines: Vec<String> = Vec::new();
    let mut step_lines: Vec<String> = Vec::new();
    let mut run_attributable = false;
    let mut capacity_line: Option<String> = None;
    let mut provision_lines: Vec<String> = Vec::new();
    let mut runner_lines: Vec<String> = Vec::new();
    if status == "green" || status == "red" {
        run_attributable = true;
        if let Some(rid) = &run_id {
            let jr = gh.call(
                Some(repo),
                &[
                    "api",
                    &format!("repos/{{owner}}/{{repo}}/actions/runs/{rid}/jobs"),
                ],
            );
            jobs_json = jr.text().into_owned();
        }
        let jv = parse(jobs_json.as_bytes());
        if status == "red" {
            let prov_failed = jv
                .as_ref()
                .map(|v| job_bad(v, "provision"))
                .unwrap_or(false);
            if prov_failed {
                status = "provision_fault".to_string();
                // A job that never ran (an earlier one failed) is no failed provision.
                if jv.as_ref().is_some_and(|v| job_skipped(v, "provision")) {
                    provision_lines.push("provision-skipped: provision".to_string());
                }
                if let Some(id) = jv.as_ref().and_then(|v| bad_job_id(v, "provision")) {
                    let logs = crate::ports::job_log(gh, repo, id);
                    capacity_line = capacity_marker(&logs.text()).map(|m| format!("capacity: {m}"));
                    provision_lines.extend(provision_errors(&logs.text()));
                }
            }
        }
        if status == "red" {
            if let Some(build_job_id) = jv.as_ref().and_then(|v| bad_job_id(v, "build")) {
                let logs = crate::ports::job_log(gh, repo, build_job_id);
                build_err_lines = extract_build_errors(&logs.text());
            }
        }
        if status == "red" {
            if let Some(v) = &jv {
                for (job_id, job, step) in failed_steps(v) {
                    let logs = crate::ports::job_log(gh, repo, job_id);
                    step_lines.push(format!("failed-step: {job} / {step}"));
                    let tail = step_log_tail(&logs.text(), STEP_LOG_TAIL);
                    // A failed call's output is no log: judging it would judge an unread red.
                    if !logs.ok() || tail.is_empty() {
                        // An exit-0 empty log is unread too, and must not be held.
                        reads.missed();
                        let why = if logs.ok() {
                            "empty log".to_string()
                        } else {
                            match logs.err_line() {
                                Some(e) => format!(
                                    "gh exit {}: {}",
                                    logs.code,
                                    redact_line(&e).chars().take(200).collect::<String>()
                                ),
                                None => format!("gh exit {}", logs.code),
                            }
                        };
                        step_lines.push(format!("step-log-unread: {job} / {step} ({why})"));
                        continue;
                    }
                    step_lines.extend(tail.iter().map(|l| format!("step-log: {}", redact_line(l))));
                    let section = failed_step_section(&logs.text());
                    let mut excerpt = failure_excerpt(&section);
                    if excerpt.is_empty() {
                        excerpt.push("no FAIL/assert/panic lines found; log tail:".into());
                        excerpt.extend(
                            step_log_tail(&section, STEP_LOG_TAIL)
                                .iter()
                                .map(|l| redact_line(l)),
                        );
                    }
                    step_lines.extend(excerpt.into_iter().map(|l| format!("fail-evidence: {l}")));
                }
            }
        }
        if status == "red" {
            if jv.as_ref().is_some_and(|v| never_tested(gh, repo, v)) {
                status = "harness_fault".to_string();
            }
            if let Some(lost) = jv.as_ref().and_then(runner_lost) {
                status = "harness_fault".to_string();
                runner_lines.push(format!("runner-lost: {lost}"));
                let market = gh.call(
                    Some(repo),
                    &["api", "repos/{owner}/{repo}/actions/variables/SPILL_MARKET"],
                );
                let market = parse(&market.stdout)
                    .and_then(|v| jstr(&v, "value"))
                    .filter(|m| !m.is_empty())
                    .unwrap_or_else(|| "unknown".into());
                runner_lines.push(format!("runner-market: {market}"));
            }
        }
    }

    let mut artifact_out = String::new();
    if status == "red" {
        if let Some(rid) = &run_id {
            artifact_out = zipread::red_suites_artifact(gh, proc, repo, rid).unwrap_or_else(|_| {
                reads.missed();
                String::new()
            });
            if let Some(rest) = artifact_out.strip_prefix("artifact-truncated:") {
                let _ = rest;
                status = "harness_fault".to_string();
                artifact_out.clear();
            }
        }
    }

    let mut lines = vec![status.clone()];
    if listed_empty && !missing_workflow {
        lines.push(format!("no-run: {workflow}"));
    }
    if missing_workflow {
        lines.push(format!("missing-workflow: {workflow}"));
    }
    if !head_sha.is_empty() {
        lines.push(format!("head-sha: {head_sha}"));
    }
    if run_attributable && !run_url.is_empty() {
        lines.push(format!("run-url: {run_url}"));
    }
    if run_attributable {
        if let Some(rid) = &run_id {
            lines.push(format!("run-id: {rid}"));
        }
    }
    if status == "red" {
        lines.extend(step_lines);
    }
    lines.extend(capacity_line);
    lines.extend(provision_lines);
    lines.extend(runner_lines);
    for l in &build_err_lines {
        if !l.is_empty() {
            lines.push(format!("build-error: {l}"));
        }
    }
    if (status == "green" || status == "red") && run_id.is_some() {
        if !artifact_out.is_empty() {
            lines.extend(artifact_out.lines().map(str::to_string));
        } else {
            lines.extend(zipread::red_suites_annotations(gh, proc, repo, &jobs_json));
        }
    }
    let out = ok(lines);
    if let Some(key) = key.filter(|_| reads.all_answered()) {
        finished.keep(key, &out);
    }
    out
}

fn job_skipped(v: &Value, name: &str) -> bool {
    let jobs = v.get("jobs").and_then(Value::as_array);
    jobs.into_iter().flatten().any(|j| {
        jstr(j, "name").as_deref() == Some(name)
            && jstr(j, "conclusion").as_deref() == Some("skipped")
    })
}

/// A job named `name` exists and its conclusion is neither empty nor `success`.
fn job_bad(v: &Value, name: &str) -> bool {
    let Some(jobs) = v.get("jobs").and_then(Value::as_array) else {
        return false;
    };
    for j in jobs {
        if jstr(j, "name").as_deref() == Some(name) {
            let concl = jstr(j, "conclusion").unwrap_or_default().to_lowercase();
            if !concl.is_empty() && concl != "success" {
                return true;
            }
        }
    }
    false
}

const CAPACITY_MARKERS: [&str; 5] = [
    "VcpuLimitExceeded",
    "InstanceLimitExceeded",
    "MaxSpotInstanceCountExceeded",
    "InsufficientInstanceCapacity",
    "spill ceiling",
];

/// The first capacity marker a provision job's log names: a failure that retrying cannot change.
fn capacity_marker(log: &str) -> Option<&'static str> {
    CAPACITY_MARKERS.iter().copied().find(|m| log.contains(m))
}

const PROVISION_ERRORS: [&str; 2] = ["never registered within", "has apt automation enabled"];

/// `provision-error:` and the first line of a provision job's log naming each cause the queue
/// counts. A line holding a `$` is the step's echoed script, not its output.
fn provision_errors(log: &str) -> Vec<String> {
    PROVISION_ERRORS
        .iter()
        .filter_map(|m| log.lines().find(|l| l.contains(m) && !l.contains('$')))
        .map(|l| format!("provision-error: {}", redact_line(without_timestamp(l))))
        .collect()
}

/// The line the gate workflow prints when the suites step ended in a testenv FAULT (the branch
/// was never tested), then exits non-zero: the job reads as a plain failure without it.
const GATE_FAULT_MARKER: &str = "gate: HARNESS FAULT";

const STEP_LOG_TAIL: usize = 20;
const MAX_FAILED_JOBS: usize = 3;

/// `(job id, job name, step name)` for the first failed step of each failed job.
fn failed_steps(v: &Value) -> Vec<(String, String, String)> {
    let Some(jobs) = v.get("jobs").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for j in jobs {
        if jstr(j, "conclusion").as_deref() != Some("failure") {
            continue;
        }
        let (Some(id), Some(name)) = (j.get("id"), jstr(j, "name")) else {
            continue;
        };
        let step = j
            .get("steps")
            .and_then(Value::as_array)
            .and_then(|ss| {
                ss.iter()
                    .find(|s| jstr(s, "conclusion").as_deref() == Some("failure"))
            })
            .and_then(|s| jstr(s, "name"))
            .unwrap_or_else(|| "<unknown step>".into());
        out.push((id.to_string(), name, step));
        if out.len() == MAX_FAILED_JOBS {
            break;
        }
    }
    out
}

fn without_timestamp(l: &str) -> &str {
    l.split_once(' ')
        .filter(|(t, _)| t.ends_with('Z') && t.contains('T'))
        .map_or(l, |(_, r)| r)
}

fn is_step_header(l: &str) -> bool {
    l.strip_prefix("##[group]").is_some_and(|g| {
        g.starts_with("Run ") || g.starts_with("Post ") || g == "Set up job" || g == "Complete job"
    })
}

/// The failed step's own output: from the step header before the job's last `##[error]` line
/// to that line. A log with no step headers or no `##[error]` is returned whole.
fn failed_step_section(log: &str) -> String {
    let lines: Vec<&str> = log.lines().collect();
    let Some(err) = lines
        .iter()
        .rposition(|l| without_timestamp(l).starts_with("##[error]"))
    else {
        return log.to_string();
    };
    let Some(start) = lines[..err]
        .iter()
        .rposition(|l| is_step_header(without_timestamp(l)))
    else {
        return log.to_string();
    };
    lines[start + 1..=err].join("\n")
}

/// The last `n` lines of a job log up to its final `##[error]` line (post-step cleanup after
/// the failure is dropped), with GitHub's per-line timestamp stripped and blanks removed.
fn step_log_tail(log: &str, n: usize) -> Vec<String> {
    let lines: Vec<&str> = log
        .lines()
        .map(without_timestamp)
        .filter(|l| !l.trim().is_empty())
        .collect();
    let end = lines
        .iter()
        .rposition(|l| l.starts_with("##[error]"))
        .map_or(lines.len(), |i| i + 1);
    lines[end.saturating_sub(n)..end]
        .iter()
        .map(|l| l.to_string())
        .collect()
}

const EXCERPT_CONTEXT: usize = 10;
const EXCERPT_CONTEXT_BUDGET: usize = 100;
const EXCERPT_MAX_MATCHES: usize = 60;

fn is_failing_line(l: &str) -> bool {
    let t = l.trim_start();
    l.contains("FAIL")
        || l.contains("not ok")
        || t.starts_with("!!")
        || l.contains("panicked")
        || l.contains("error[")
        || l.to_ascii_lowercase().contains("assert")
}

fn is_pytest_failed_line(l: &str) -> bool {
    l.strip_prefix("FAILED ").is_some_and(|rest| {
        rest.split_once(" - ")
            .map_or(rest, |(id, _)| id)
            .trim()
            .contains("::")
    })
}

fn is_summary_line(l: &str) -> bool {
    let low = l.to_ascii_lowercase();
    l.chars().any(|c| c.is_ascii_digit())
        && (low.contains(" passed")
            || low.contains(" failed")
            || low.contains("# pass")
            || low.contains("# fail")
            || low.contains("# tests")
            || low.starts_with("pass:")
            || low.starts_with("tests:"))
}

/// Every failing line of a job log (`FAIL`, `not ok`, `!!`, `panicked`, `error[`, `assert`) with up to `EXCERPT_CONTEXT` lines
/// either side while the context budget lasts, then the summary-count lines; timestamps stripped
/// and credentials blanked. Gaps between kept runs are marked `...`.
fn failure_excerpt(log: &str) -> Vec<String> {
    let lines: Vec<&str> = log
        .lines()
        .map(|l| {
            l.split_once(' ')
                .filter(|(t, _)| t.ends_with('Z') && t.contains('T'))
                .map_or(l, |(_, r)| r)
        })
        .filter(|l| !l.trim().is_empty())
        .collect();
    let matches: Vec<usize> = (0..lines.len())
        .filter(|&i| is_failing_line(lines[i]))
        .take(EXCERPT_MAX_MATCHES)
        .collect();
    let mut keep = vec![false; lines.len()];
    for &i in &matches {
        keep[i] = true;
    }
    let mut budget = EXCERPT_CONTEXT_BUDGET;
    for &i in &matches {
        let (lo, hi) = (
            i.saturating_sub(EXCERPT_CONTEXT),
            (i + EXCERPT_CONTEXT + 1).min(lines.len()),
        );
        for flag in &mut keep[lo..hi] {
            if !*flag && budget > 0 {
                *flag = true;
                budget -= 1;
            }
        }
    }
    let mut counts: Vec<usize> = (0..lines.len())
        .filter(|&i| is_summary_line(lines[i]))
        .collect();
    let skip = counts.len().saturating_sub(5);
    counts.drain(..skip);
    for i in counts {
        keep[i] = true;
    }
    for i in (0..lines.len()).filter(|&i| is_pytest_failed_line(lines[i])) {
        keep[i] = true;
    }
    let mut out = Vec::new();
    let mut last: Option<usize> = None;
    for i in (0..lines.len()).filter(|&i| keep[i]) {
        if last.is_some_and(|p| i > p + 1) {
            out.push("...".to_string());
        }
        out.push(redact_line(lines[i]));
        last = Some(i);
    }
    if matches.is_empty() {
        out.clear();
    }
    out
}

fn bad_job_id(v: &Value, name: &str) -> Option<String> {
    let jobs = v.get("jobs")?.as_array()?;
    for j in jobs {
        if jstr(j, "name").as_deref() == Some(name) {
            let concl = jstr(j, "conclusion").unwrap_or_default().to_lowercase();
            if !concl.is_empty() && concl != "success" {
                return j.get("id").map(|id| id.to_string());
            }
        }
    }
    None
}

/// `<job> / <step>` of the first job or step a vanished runner ended: cancelled or timed out,
/// never a test failing. A red batch carrying one is the environment's, not a member's.
fn runner_lost(v: &Value) -> Option<String> {
    const LOST: [&str; 2] = ["cancelled", "timed_out"];
    let lost = |x: &Value| {
        jstr(x, "conclusion").is_some_and(|c| LOST.contains(&c.to_lowercase().as_str()))
    };
    for j in v.get("jobs").and_then(Value::as_array)? {
        let name = jstr(j, "name").unwrap_or_default();
        let step = j
            .get("steps")
            .and_then(Value::as_array)
            .and_then(|ss| ss.iter().find(|s| lost(s)))
            .and_then(|s| jstr(s, "name"));
        if let Some(step) = step {
            return Some(format!("{name} / {step}"));
        }
        if lost(j) {
            return Some(name);
        }
    }
    None
}

/// A failed run whose tree was never judged: the runner or provisioning went away, or the gate
/// declared a harness fault. `check_status` calls it untested and `rerun_refusal` re-runs it.
fn never_tested(gh: &dyn Gh, repo: &Path, jobs: &Value) -> bool {
    suites_job_faulted(jobs)
        || runner_lost(jobs).is_some()
        || job_bad(jobs, "provision")
        || failed_steps(jobs).into_iter().any(|(job_id, _, _)| {
            crate::ports::job_log(gh, repo, job_id)
                .text()
                .contains(GATE_FAULT_MARKER)
        })
}

fn suites_job_faulted(v: &Value) -> bool {
    const FAULT: [&str; 2] = ["cancelled", "timed_out"];
    let Some(jobs) = v.get("jobs").and_then(Value::as_array) else {
        return false;
    };
    for j in jobs {
        if jstr(j, "name").as_deref() != Some("suites") {
            continue;
        }
        let concl = jstr(j, "conclusion").unwrap_or_default().to_lowercase();
        if FAULT.contains(&concl.as_str()) {
            return true;
        }
        if let Some(steps) = j.get("steps").and_then(Value::as_array) {
            for s in steps {
                if jstr(s, "name").as_deref() == Some("Suites") {
                    let sc = jstr(s, "conclusion").unwrap_or_default().to_lowercase();
                    if FAULT.contains(&sc.as_str()) {
                        return true;
                    }
                }
            }
            let step_concl = |name: &str| {
                steps
                    .iter()
                    .find(|s| jstr(s, "name").as_deref() == Some(name))
                    .map(|s| jstr(s, "conclusion").unwrap_or_default().to_lowercase())
            };
            let ran = |c: &Option<String>| matches!(c.as_deref(), Some("success" | "failure"));
            if step_concl("Acquire the test image").as_deref() == Some("failure")
                && !ran(&step_concl("Suites"))
            {
                return true;
            }
        }
    }
    false
}

/// `grep -E '^error(\[E[0-9]+\])?:|^error: could not compile|failed to load manifest for
/// (workspace member|package)' | awk '!seen[$0]++' | head -5`, after stripping GitHub's
/// per-line UTC timestamp prefix.
fn extract_build_errors(log: &str) -> Vec<String> {
    // sed -E 's/^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9:.]+Z //' — GitHub's per-line UTC timestamp
    // (variable-length fractional seconds), stripped when present; the line is unchanged
    // otherwise.
    fn ts_prefixed(l: &str) -> &str {
        let b = l.as_bytes();
        let digit = |i: usize| b.get(i).map(u8::is_ascii_digit).unwrap_or(false);
        if !(digit(0) && digit(1) && digit(2) && digit(3) && b.get(4) == Some(&b'-')) {
            return l;
        }
        if !(digit(5) && digit(6) && b.get(7) == Some(&b'-')) {
            return l;
        }
        if !(digit(8) && digit(9) && b.get(10) == Some(&b'T')) {
            return l;
        }
        let mut i = 11;
        while matches!(b.get(i), Some(c) if c.is_ascii_digit() || *c == b':' || *c == b'.') {
            i += 1;
        }
        if i == 11 || b.get(i) != Some(&b'Z') || b.get(i + 1) != Some(&b' ') {
            return l;
        }
        &l[i + 2..]
    }
    let is_error_line = |l: &str| -> bool {
        if let Some(rest) = l.strip_prefix("error") {
            if rest.starts_with(':') {
                return true;
            }
            if let Some(rest2) = rest.strip_prefix('[') {
                if let Some(close) = rest2.find(']') {
                    let code = &rest2[..close];
                    if code.starts_with('E')
                        && code[1..].chars().all(|c| c.is_ascii_digit())
                        && rest2[close + 1..].starts_with(':')
                    {
                        return true;
                    }
                }
            }
            return false;
        }
        l.starts_with("error: could not compile")
            || l.starts_with("failed to load manifest for workspace member")
            || l.starts_with("failed to load manifest for package")
    };
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for raw in log.lines() {
        let l = ts_prefixed(raw);
        if is_error_line(l) && seen.insert(l.to_string()) {
            out.push(l.to_string());
            if out.len() == 5 {
                break;
            }
        }
    }
    out
}

// ── run-id ───────────────────────────────────────────────────────────────────────────────

pub fn run_id(gh: &dyn Gh, repo: &Path, workflow: &str, branch: &str) -> Out {
    let r = gh.call(
        Some(repo),
        &[
            "run",
            "list",
            "--branch",
            branch,
            "--workflow",
            workflow,
            "--json",
            "databaseId",
            "--limit",
            "1",
            "-q",
            ".[0].databaseId",
        ],
    );
    ok(vec![r.text().trim().to_string()])
}

// ── runs-for-branch ──────────────────────────────────────────────────────────────────────

pub fn runs_for_branch(gh: &dyn Gh, repo: &Path, workflow: &str, branch: &str) -> Out {
    if branch.is_empty() {
        return ok(vec![]);
    }
    let r = gh.call(
        Some(repo),
        &[
            "run",
            "list",
            "--branch",
            branch,
            "--workflow",
            workflow,
            "--json",
            "databaseId,status",
            "--limit",
            "20",
        ],
    );
    let mut lines = Vec::new();
    if let Some(Value::Array(items)) = parse(&r.stdout) {
        for run in items {
            let st = jstr(&run, "status").unwrap_or_default();
            if st != "completed" {
                if let Some(id) = run.get("databaseId") {
                    lines.push(format!("{id} {st}"));
                }
            }
        }
    }
    ok(lines)
}

// ── runs-queue-branches ──────────────────────────────────────────────────────────────────

pub fn runs_queue_branches(gh: &dyn Gh, repo: &Path, workflow: &str) -> Out {
    let r = gh.call(
        Some(repo),
        &[
            "run",
            "list",
            "--workflow",
            workflow,
            "--json",
            "databaseId,headBranch,status",
            "--limit",
            "100",
        ],
    );
    let mut lines = Vec::new();
    if let Some(Value::Array(items)) = parse(&r.stdout) {
        for run in items {
            let hb = jstr(&run, "headBranch").unwrap_or_default();
            let st = jstr(&run, "status").unwrap_or_default();
            if hb.starts_with("spira/queue/") && st != "completed" {
                if let Some(id) = run.get("databaseId") {
                    lines.push(format!("{id} {hb} {st}"));
                }
            }
        }
    }
    ok(lines)
}

// ── batch-ci-status ──────────────────────────────────────────────────────────────────────

pub fn batch_ci_status(
    gh: &dyn Gh,
    proc: &dyn Proc,
    repo: &Path,
    workflow: &str,
    branch: &str,
    finished: &Finished,
) -> Out {
    let run_list = gh.call_merged(
        Some(repo),
        &[
            "run",
            "list",
            "--branch",
            branch,
            "--workflow",
            workflow,
            "--json",
            "databaseId,attempt,conclusion,status,updatedAt,headSha,url",
            "--limit",
            "1",
        ],
        None,
    );
    let unread = |why: &str| {
        fail(vec![format!(
            "gh run list for {workflow} on {branch}: {why}"
        )])
    };
    if !run_list.ok() {
        return unread(run_list.text().trim());
    }
    let rl = match parse(&run_list.stdout) {
        Some(v) if v.is_array() => v,
        _ => return unread(&format!("not a JSON array: {}", run_list.text().trim())),
    };
    let Some(first) = first_elem(&rl) else {
        return ok(vec!["runs: 0".into()]);
    };
    let key = Key::of("batch-ci-status", repo, workflow, branch, first);
    if let Some(held) = key.as_ref().and_then(|k| finished.get(k)) {
        return held;
    }
    let reads = Witness::new(gh, proc);
    let (gh, proc): (&dyn Gh, &dyn Proc) = (&reads, &reads);
    let Some(run_id) = first.get("databaseId").map(|v| v.to_string()) else {
        return ok(vec![]);
    };
    let mut lines = vec![format!("run-id: {run_id}")];
    let conclusion = jstr(first, "conclusion").unwrap_or_default();
    if !conclusion.is_empty() {
        lines.push(format!("run-conclusion: {conclusion}"));
        let e = epoch(&jstr(first, "updatedAt").unwrap_or_default());
        if e > 0 {
            lines.push(format!("run-completed-at: {e}"));
        }
    }
    if let Some(sha) = jstr(first, "headSha") {
        if !sha.is_empty() {
            lines.push(format!("head-sha: {sha}"));
        }
    }
    if let Some(url) = jstr(first, "url") {
        if !url.is_empty() {
            lines.push(format!("run-url: {url}"));
        }
    }
    let jobs_raw = gh.call(
        Some(repo),
        &[
            "api",
            &format!("repos/{{owner}}/{{repo}}/actions/runs/{run_id}/jobs"),
        ],
    );
    if !jobs_raw.ok() {
        return ok(lines);
    }
    if let Some(qs) = queued_since_of(&jobs_raw.stdout) {
        lines.push(format!("queued-since: {qs}"));
    }
    if conclusion == "failure" {
        let mut artifact_out = zipread::red_suites_artifact(gh, proc, repo, &run_id)
            .unwrap_or_else(|_| {
                reads.missed();
                String::new()
            });
        if artifact_out.starts_with("artifact-truncated:") {
            artifact_out.clear();
        }
        if !artifact_out.is_empty() {
            lines.extend(artifact_out.lines().map(str::to_string));
        } else {
            lines.extend(zipread::red_suites_annotations(
                gh,
                proc,
                repo,
                &jobs_raw.text(),
            ));
        }
    }
    let out = ok(lines);
    if let Some(key) = key.filter(|_| reads.all_answered()) {
        finished.keep(key, &out);
    }
    out
}

fn queued_since_of(jobs_json: &[u8]) -> Option<u64> {
    let v = parse(jobs_json)?;
    let jobs = v.get("jobs")?.as_array()?;
    let mut earliest = 0u64;
    for j in jobs {
        if jstr(j, "status").as_deref() == Some("queued") {
            let e = epoch(&jstr(j, "created_at").unwrap_or_default());
            if e > 0 && (earliest == 0 || e < earliest) {
                earliest = e;
            }
        }
    }
    if earliest > 0 {
        Some(earliest)
    } else {
        None
    }
}

// ── queued-since ─────────────────────────────────────────────────────────────────────────

pub fn queued_since(gh: &dyn Gh, repo: &Path, branch: &str) -> Out {
    let r = gh.call(
        Some(repo),
        &[
            "run",
            "list",
            "--branch",
            branch,
            "--json",
            "databaseId",
            "--limit",
            "1",
            "-q",
            ".[0].databaseId",
        ],
    );
    let run_id = r.text().trim().to_string();
    if run_id.is_empty() {
        return ok(vec![]);
    }
    let jr = gh.call(
        Some(repo),
        &[
            "api",
            &format!("repos/{{owner}}/{{repo}}/actions/runs/{run_id}/jobs"),
        ],
    );
    if !jr.ok() {
        return ok(vec![]);
    }
    match queued_since_of(&jr.stdout) {
        Some(e) => ok(vec![e.to_string()]),
        None => ok(vec![]),
    }
}

// ── runs-active ──────────────────────────────────────────────────────────────────────────

pub fn runs_active(gh: &dyn Gh, repo: &Path) -> Out {
    let runs = gh.call(
        Some(repo),
        &["api", "repos/{owner}/{repo}/actions/runs?per_page=100"],
    );
    if !runs.ok() || runs.stdout.is_empty() {
        return ok(vec!["?".into()]);
    }
    let Some(d) = parse(&runs.stdout) else {
        return ok(vec!["?".into()]);
    };
    let Some(all) = d.get("workflow_runs").and_then(Value::as_array) else {
        return ok(vec!["?".into()]);
    };

    let open_prs = gh.call(
        Some(repo),
        &["pr", "list", "--state", "open", "--json", "number"],
    );
    // None (unparseable / failed) means "cannot tell which PRs are open" — every run then
    // counts (law-absence-needs-a-positive-control); Some(empty set) is a real empty answer.
    let open_numbers: Option<std::collections::HashSet<i64>> = if open_prs.ok() {
        parse(&open_prs.stdout).and_then(|v| {
            v.as_array().map(|a| {
                a.iter()
                    .filter_map(|p| p.get("number").and_then(Value::as_i64))
                    .collect()
            })
        })
    } else {
        None
    };

    let mut n = 0u64;
    for r in all {
        if jstr(r, "event").as_deref() != Some("pull_request") {
            continue;
        }
        let status = jstr(r, "status").unwrap_or_default();
        if !["queued", "in_progress", "waiting", "requested", "pending"].contains(&status.as_str())
        {
            continue;
        }
        let belongs = match &open_numbers {
            None => true,
            Some(open) => {
                let prs = r
                    .get("pull_requests")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                prs.is_empty()
                    || prs.iter().any(|p| {
                        p.get("number")
                            .and_then(Value::as_i64)
                            .map(|n| open.contains(&n))
                            .unwrap_or(false)
                    })
            }
        };
        if belongs {
            n += 1;
        }
    }
    ok(vec![n.to_string()])
}

// ── stranded-runners ─────────────────────────────────────────────────────────────────────

const GENERIC_LABELS: [&str; 9] = [
    "self-hosted",
    "linux",
    "macos",
    "windows",
    "x64",
    "arm64",
    "x86_64",
    "arm",
    "ubuntu-latest",
];

/// A job in any other state is running or about to; a run holding one is not stranded.
const NOT_RUNNING: [&str; 5] = ["queued", "waiting", "pending", "requested", "completed"];

fn running(job_state: &str) -> bool {
    !NOT_RUNNING.contains(&job_state)
}

fn vmid_of(name: &str) -> String {
    let mut best = String::new();
    let mut cur = String::new();
    for c in name.chars().chain(std::iter::once(' ')) {
        if c.is_ascii_digit() {
            cur.push(c);
        } else {
            if cur.len() >= 2 && best.is_empty() {
                best = cur.clone();
            }
            cur.clear();
        }
    }
    if !best.is_empty() {
        best
    } else if name.is_empty() {
        "?".into()
    } else {
        name.into()
    }
}

/// One `STRANDED` line per queued job older than `min_age` whose per-run label (any label
/// outside the generic set) is carried by no online runner, in a run with no job in progress.
/// A listing that fails or comes back cut short is an error with no lines: it cannot tell.
pub fn stranded_runners(gh: &dyn Gh, repo: &Path, now: u64, min_age: u64) -> Out {
    let cannot = |why: String| {
        warn!("forge stranded-runners: {why}");
        fail(vec![])
    };
    let listing = |path: &str, rows: &str, whole: bool| -> Result<Vec<Value>, String> {
        let out = gh.call(Some(repo), &["api", path]);
        let v = if out.ok() { parse(&out.stdout) } else { None }
            .ok_or_else(|| format!("{path} did not answer"))?;
        let list = v
            .get(rows)
            .and_then(Value::as_array)
            .cloned()
            .ok_or_else(|| format!("{path} has no {rows}"))?;
        if whole
            && v.get("total_count")
                .and_then(Value::as_u64)
                .is_some_and(|n| n > list.len() as u64)
        {
            return Err(format!(
                "{path} is cut short at {} of {} rows",
                list.len(),
                v["total_count"]
            ));
        }
        Ok(list)
    };
    let runs = match listing(
        "repos/{owner}/{repo}/actions/runs?per_page=50",
        "workflow_runs",
        false,
    ) {
        Ok(r) => r,
        Err(e) => return cannot(e),
    };
    let ids: Vec<String> = runs
        .iter()
        .filter(|r| jstr(r, "status").as_deref() != Some("completed"))
        .filter_map(|r| r.get("id").map(|i| i.to_string()))
        .collect();
    if ids.is_empty() {
        return ok(vec![]);
    }
    let mut runners = Vec::new();
    for path in [
        "repos/{owner}/{repo}/actions/runners?per_page=100",
        "orgs/{owner}/actions/runners?per_page=100",
    ] {
        match listing(path, "runners", true) {
            Ok(r) => runners.extend(r),
            Err(e) => return cannot(e),
        }
    }

    let mut lines = Vec::new();
    for id in ids {
        let jobs = match listing(
            &format!("repos/{{owner}}/{{repo}}/actions/runs/{id}/jobs?per_page=100"),
            "jobs",
            true,
        ) {
            Ok(j) => j,
            Err(e) => return cannot(e),
        };
        if jobs
            .iter()
            .any(|j| running(&jstr(j, "status").unwrap_or_default()))
        {
            continue;
        }
        for j in jobs {
            if jstr(&j, "status").as_deref() != Some("queued") {
                continue;
            }
            let created = epoch(&jstr(&j, "created_at").unwrap_or_default());
            let age = now.saturating_sub(created);
            if created == 0 || age < min_age {
                continue;
            }
            let labels: Vec<String> = j
                .get("labels")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|l| l.as_str().map(str::to_string))
                        .filter(|l| !GENERIC_LABELS.contains(&l.to_lowercase().as_str()))
                        .collect()
                })
                .unwrap_or_default();
            if labels.is_empty() {
                continue;
            }
            let considered: Vec<&Value> = runners
                .iter()
                .filter(|r| {
                    r.get("labels")
                        .and_then(Value::as_array)
                        .map(|ls| {
                            ls.iter().any(|l| {
                                l.get("name")
                                    .and_then(Value::as_str)
                                    .map(|n| labels.iter().any(|x| x == n))
                                    .unwrap_or(false)
                            })
                        })
                        .unwrap_or(false)
                })
                .collect();
            if considered
                .iter()
                .any(|r| jstr(r, "status").as_deref() == Some("online"))
            {
                continue;
            }
            let (runner, vmid) = match considered.first() {
                Some(r) => {
                    let n = jstr(r, "name").unwrap_or_default();
                    let v = vmid_of(&n);
                    (n, v)
                }
                None => ("none".to_string(), "?".to_string()),
            };
            lines.push(format!(
                "STRANDED run={id} job=\"{}\" label={} queued={age}s runner={runner} vmid={vmid}",
                jstr(&j, "name").unwrap_or_default(),
                labels.join(",")
            ));
        }
    }
    ok(lines)
}

// ── run-metadata ─────────────────────────────────────────────────────────────────────────

pub fn run_metadata(gh: &dyn Gh, repo: &Path, run_id: &str) -> Out {
    if run_id.is_empty() {
        return fail(vec![]);
    }
    let mut lines = Vec::new();
    let run_json = gh.call(
        Some(repo),
        &[
            "api",
            &format!("repos/{{owner}}/{{repo}}/actions/runs/{run_id}"),
        ],
    );
    if let Some(v) = parse(&run_json.stdout) {
        if let Some(st) = jstr(&v, "status").filter(|s| !s.is_empty()) {
            lines.push(format!("run-status: {st}"));
        }
        let started = jstr(&v, "run_started_at")
            .filter(|s| !s.is_empty())
            .or_else(|| jstr(&v, "created_at"))
            .unwrap_or_default();
        let e = epoch(&started);
        if e > 0 {
            lines.push(format!("started-at: {e}"));
        }
        // run.updated_at advances while CI runs; job/step timestamps stall for the duration
        // of a single-step job until it completes — the jobs-derived line below can refine
        // (and print again after) this one; a reader takes the last `last-activity:` line.
        let u = epoch(&jstr(&v, "updated_at").unwrap_or_default());
        if u > 0 {
            lines.push(format!("last-activity: {u}"));
        }
        let wf = jstr(&v, "path").unwrap_or_default();
        let sha = jstr(&v, "head_sha").unwrap_or_default();
        let wf = wf.split('@').next().unwrap_or("");
        if !wf.is_empty() && !sha.is_empty() {
            let src = gh.call(
                Some(repo),
                &[
                    "api",
                    "-H",
                    "Accept: application/vnd.github.raw",
                    &format!("repos/{{owner}}/{{repo}}/contents/{wf}?ref={sha}"),
                ],
            );
            if src.code == 0 {
                if let Some(m) = declared_timeout_minutes(&String::from_utf8_lossy(&src.stdout)) {
                    lines.push(format!("timeout-sec: {}", m * 60));
                }
            }
        }
    }
    let jobs_json = gh.call(
        Some(repo),
        &[
            "api",
            &format!("repos/{{owner}}/{{repo}}/actions/runs/{run_id}/jobs"),
        ],
    );
    if let Some(v) = parse(&jobs_json.stdout) {
        if let Some(jobs) = v.get("jobs").and_then(Value::as_array) {
            let mut latest = 0u64;
            for j in jobs {
                if jstr(j, "completed_at").is_none() && jstr(j, "started_at").is_some() {
                    if let Some(id) = j.get("id").and_then(Value::as_u64) {
                        let log = crate::ports::job_log(gh, repo, id);
                        if log.ok() {
                            latest = latest.max(last_log_stamp(&log.text()));
                        }
                    }
                }
                for f in ["started_at", "completed_at"] {
                    let e = epoch(&jstr(j, f).unwrap_or_default());
                    latest = latest.max(e);
                }
                if let Some(steps) = j.get("steps").and_then(Value::as_array) {
                    for s in steps {
                        for f in ["started_at", "completed_at"] {
                            let e = epoch(&jstr(s, f).unwrap_or_default());
                            latest = latest.max(e);
                        }
                    }
                }
            }
            if let Some(step) = running_step(jobs) {
                lines.push(format!("running-step: {step}"));
            }
            if latest > 0 {
                lines.push(format!("last-activity: {latest}"));
            }
        }
    }
    ok(lines)
}

/// `job / step` of the first in-progress job, the step omitted when none is running yet.
const GH_STATE_KEY: &str = "status";
const GH_RUNNING: &str = "in_progress";

fn gh_running(v: &Value) -> bool {
    jstr(v, GH_STATE_KEY).as_deref() == Some(GH_RUNNING)
}

fn running_step(jobs: &[Value]) -> Option<String> {
    let job = jobs.iter().find(|j| gh_running(j))?;
    let name = jstr(job, "name").filter(|n| !n.is_empty())?;
    let step = job
        .get("steps")
        .and_then(Value::as_array)
        .and_then(|ss| ss.iter().find(|s| gh_running(s)))
        .and_then(|s| jstr(s, "name"));
    Some(match step {
        Some(s) => format!("{name} / {s}"),
        None => name,
    })
}

/// The largest `timeout-minutes:` a workflow file declares (the longest job bounds the run).
fn declared_timeout_minutes(yaml: &str) -> Option<u64> {
    yaml.lines()
        .filter_map(|l| l.trim_start().strip_prefix("timeout-minutes:"))
        .filter_map(|v| v.split('#').next().unwrap_or("").trim().parse::<u64>().ok())
        .max()
}

/// Epoch of the last timestamped line of a job log (`2026-10-10T12:00:00.1234567Z msg`); 0 when none parses.
fn last_log_stamp(log: &str) -> u64 {
    log.lines()
        .rev()
        .find_map(|l| l.get(..19).map(epoch).filter(|e| *e > 0))
        .unwrap_or(0)
}

// ── run-cancel / workflow-rerun / pr-close / pr-comment / dispatch ─────────────────────────

pub fn run_cancel(gh: &dyn Gh, repo: &Path, run_id: &str) -> Out {
    let r = gh.change(Some(repo), &["run", "cancel", run_id]);
    timed_out("run cancel", &r).unwrap_or_else(|| ok(passthrough(&r)))
}

/// Escalation once `run-cancel` did not take. Force-cancel abandons the job graph, so the
/// workflow's own teardown never runs; the runner label(s) are printed first so the VM can
/// be destroyed at once rather than by the reaper's age cutoff.
pub fn force_cancel(gh: &dyn Gh, repo: &Path, run_id: &str) -> Out {
    if run_id.is_empty() {
        warn!("forge: force-cancel: run id required");
        return fail(vec![]);
    }
    let jobs = gh.call(
        Some(repo),
        &[
            "api",
            &format!("repos/{{owner}}/{{repo}}/actions/runs/{run_id}/jobs"),
        ],
    );
    let mut labels: Vec<String> = serde_json::from_slice::<Value>(&jobs.stdout)
        .ok()
        .and_then(|v| v.get("jobs").and_then(Value::as_array).cloned())
        .unwrap_or_default()
        .iter()
        .flat_map(|j| {
            j.get("labels")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
        })
        .filter_map(|l| l.as_str().map(str::to_string))
        .filter(|l| l != "self-hosted")
        .collect();
    labels.sort();
    labels.dedup();
    if labels.is_empty() {
        warn!("forge: force-cancel: run {run_id} - no runner label found in its jobs");
    } else {
        warn!("forge: force-cancel: run {run_id} provisioned runner(s) - destroy explicitly, do not wait for the reaper:\n{}", labels.join("\n"));
    }
    let r = gh.change(
        Some(repo),
        &[
            "api",
            "--method",
            "POST",
            &format!("repos/{{owner}}/{{repo}}/actions/runs/{run_id}/force-cancel"),
        ],
    );
    timed_out("force-cancel", &r);
    Out {
        code: r.code,
        lines: passthrough(&r),
    }
}

/// A completed run with a verdict (success, or red outside a faulted suites job) was decided by
/// its tree, its workflow file and the harness at that commit; re-running it can only repeat
/// the answer, so it is refused with that reason. Only a fault or an unfinished run is re-run.
pub fn rerun_refusal(gh: &dyn Gh, repo: &Path, run_id: &str) -> Option<String> {
    refusal(gh, repo, run_id, false)
}

/// With `flip`, a `failure` on its first attempt is admitted once: the attempt number is the
/// input that changes, and the forge's own `run_attempt` records that it did.
fn refusal(gh: &dyn Gh, repo: &Path, run_id: &str, flip: bool) -> Option<String> {
    let run = parse(
        &gh.call(
            Some(repo),
            &[
                "api",
                &format!("repos/{{owner}}/{{repo}}/actions/runs/{run_id}"),
            ],
        )
        .stdout,
    )?;
    if jstr(&run, "status").as_deref() != Some("completed") {
        return None;
    }
    let concl = jstr(&run, "conclusion").unwrap_or_default().to_lowercase();
    if concl != "success" && concl != "failure" {
        return None;
    }
    if flip && concl == "failure" {
        return match run.get("run_attempt").and_then(Value::as_u64) {
            Some(1) => None,
            attempt => {
                let attempt = attempt.map_or_else(|| "unreadable".to_string(), |a| a.to_string());
                Some(format!("run {run_id} is at attempt {attempt}: the one discriminating rerun is of attempt 1"))
            }
        };
    }
    if concl == "failure" {
        let jobs = parse(
            &gh.call(
                Some(repo),
                &[
                    "api",
                    &format!("repos/{{owner}}/{{repo}}/actions/runs/{run_id}/jobs"),
                ],
            )
            .stdout,
        )?;
        if never_tested(gh, repo, &jobs) {
            return None;
        }
    }
    let sha = jstr(&run, "head_sha").unwrap_or_default();
    let wf = jstr(&run, "path").unwrap_or_default();
    Some(format!("run {run_id} concluded {concl} on tree {sha}, workflow {wf}, same harness: no input changed, a rerun can only repeat the verdict"))
}

pub const CANCEL_POLL_SECS: u64 = 2;

pub fn workflow_rerun(gh: &dyn Gh, repo: &Path, run_id: &str) -> Out {
    workflow_rerun_after_cancel(gh, repo, run_id, None, &|_| {})
}

/// With `wait_cancel`, a run this call cancelled is polled until it is `completed` before the
/// rerun is asked for: the forge refuses a rerun of a run that has not completed.
pub fn workflow_rerun_after_cancel(
    gh: &dyn Gh,
    repo: &Path,
    run_id: &str,
    wait_cancel: Option<u64>,
    sleep: &dyn Fn(u64),
) -> Out {
    workflow_rerun_as(gh, repo, run_id, false, wait_cancel, sleep)
}

/// [`workflow_rerun_after_cancel`], with `flip` for the rerun of a red test.
pub fn workflow_rerun_as(
    gh: &dyn Gh,
    repo: &Path,
    run_id: &str,
    flip: bool,
    wait_cancel: Option<u64>,
    sleep: &dyn Fn(u64),
) -> Out {
    if let Some(why) = refusal(gh, repo, run_id, flip) {
        warn!("forge: workflow-rerun refused: {why}");
        return Out {
            code: 3,
            lines: vec![],
        };
    }
    let read_status = || {
        gh.call(
            Some(repo),
            &["run", "view", run_id, "--json", "status", "-q", ".status"],
        )
        .text()
        .trim()
        .to_string()
    };
    let status = read_status();
    if status == "in_progress" || status == "queued" {
        let cancel = gh.change(Some(repo), &["run", "cancel", run_id]);
        timed_out("run cancel", &cancel);
        if let Some(limit) = wait_cancel {
            let mut waited = 0;
            let mut now = read_status();
            while now != "completed" {
                if waited >= limit {
                    warn!("forge: workflow-rerun: run {run_id} still {now} {limit}s after cancel");
                    return Out {
                        code: 4,
                        lines: vec![],
                    };
                }
                sleep(CANCEL_POLL_SECS);
                waited += CANCEL_POLL_SECS;
                now = read_status();
            }
        }
    }
    let r = gh.change(Some(repo), &["run", "rerun", run_id]);
    timed_out("run rerun", &r);
    Out {
        code: r.code,
        lines: passthrough(&r),
    }
}

pub fn pr_close(gh: &dyn Gh, repo: &Path, pr_n: &str) -> Out {
    let r = gh.change(Some(repo), &["pr", "close", pr_n]);
    timed_out("pr close", &r).unwrap_or_else(|| ok(passthrough(&r)))
}

pub fn pr_comment(gh: &dyn Gh, repo: &Path, pr_n: &str, body: &str) -> Out {
    // Merged, so a refusal carries gh's own words.
    let r = gh.change_merged(Some(repo), &["pr", "comment", pr_n, "--body", body], None);
    timed_out("pr comment", &r);
    Out {
        code: r.code,
        lines: passthrough(&r),
    }
}

pub fn dispatch(gh: &dyn Gh, repo: &Path, workflow: &str, ref_: &str, suites: &str) -> Out {
    if ref_.is_empty() {
        warn!("forge: dispatch: ref required");
        return fail(vec![]);
    }
    let r = gh.change(
        Some(repo),
        &[
            "workflow",
            "run",
            workflow,
            "--ref",
            ref_,
            "-f",
            &format!("suites={suites}"),
        ],
    );
    timed_out("dispatch", &r);
    Out {
        code: r.code,
        lines: passthrough(&r),
    }
}

/// A write the door killed, said and failed: some verbs otherwise answer 0 whatever gh did.
fn timed_out(what: &str, r: &GhOut) -> Option<Out> {
    (r.code == spira_config::bounded::EXIT_DEADLINE).then(|| {
        warn!("forge: {what}: gh was killed at its time limit; the change may or may not have been made");
        Out {
            code: r.code,
            lines: vec![],
        }
    })
}

fn passthrough(r: &GhOut) -> Vec<String> {
    let t = r.text();
    if t.is_empty() {
        vec![]
    } else {
        t.lines().map(str::to_string).collect()
    }
}

// ── variable-set ─────────────────────────────────────────────────────────────────────────

/// Creates or replaces the repository variable `name`; `gh` reads the value from stdin.
pub fn variable_set(gh: &dyn Gh, repo: &Path, name: &str, value: &[u8]) -> Out {
    if name.is_empty() || value.is_empty() {
        warn!("forge: variable-set: name and a value on stdin are required");
        return fail(vec![]);
    }
    let r = gh.change_merged(Some(repo), &["variable", "set", name], Some(value));
    if !r.ok() {
        warn!(
            "forge: variable-set {name}: gh exited {}: {}",
            r.code,
            r.text().trim()
        );
        return fail(vec![]);
    }
    ok(vec![])
}

// ── fail-lines ───────────────────────────────────────────────────────────────────────────

pub fn fail_lines(gh: &dyn Gh, proc: &dyn Proc, repo: &Path, run_id: &str, suites: &str) -> Out {
    if run_id.is_empty() {
        return ok(vec![]);
    }
    let list: Vec<&str> = suites.split_whitespace().collect();
    ok(zipread::fail_lines_artifact(gh, proc, repo, run_id, &list))
}

// ── branch-protect / branch-protection-status ───────────────────────────────────────────

pub fn branch_protect(gh: &dyn Gh, repo: &Path, base: &str, checks: &[&str], app_id: &str) -> Out {
    if base.is_empty() || checks.is_empty() {
        warn!("forge: branch-protect: usage: forge branch-protect <repo-dir> <base> <check>...");
        return fail(vec![]);
    }
    let checks = checks
        .iter()
        .map(|c| format!(r#"{{"context":{},"app_id":{app_id}}}"#, Value::from(*c)))
        .collect::<Vec<_>>()
        .join(",");
    let body = format!(
        r#"{{"required_status_checks":{{"strict":false,"checks":[{checks}]}},"enforce_admins":true,"required_pull_request_reviews":null,"restrictions":null,"allow_force_pushes":false,"allow_deletions":false,"block_creations":false}}"#
    );
    let r = gh.change_merged(
        Some(repo),
        &[
            "api",
            &format!("repos/{{owner}}/{{repo}}/branches/{base}/protection"),
            "--method",
            "PUT",
            "--input",
            "-",
        ],
        Some(body.as_bytes()),
    );
    timed_out("branch-protect", &r).unwrap_or_else(|| ok(passthrough(&r)))
}

pub fn branch_protection_status(gh: &dyn Gh, repo: &Path, base: &str) -> Out {
    if base.is_empty() {
        return ok(vec!["unprotected".into()]);
    }
    let r = gh.call(
        Some(repo),
        &["api", &format!("repos/{{owner}}/{{repo}}/branches/{base}")],
    );
    let word = parse(&r.stdout)
        .and_then(|v| v.get("protected").and_then(Value::as_bool))
        .map(|p| if p { "protected" } else { "unprotected" })
        .unwrap_or("unprotected");
    ok(vec![word.to_string()])
}
