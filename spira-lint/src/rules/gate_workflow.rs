//! `gate-workflow` — the CI workflows run the real gate, and a release is cut only from a
//! gate that actually ran something. Ported from `spira/test-gate-workflow.sh`, whose
//! header gives the six properties this holds and why each one cannot be allowed to drift.
//! Block extraction mirrors that suite's awk exactly, so each check reads the same scope.
//! Contract: DESIGN.md.

use regex::Regex;

use crate::{Entry, Finding, LintError, Rule, Tree};

pub struct GateWorkflow;

const NAME: &str = "gate-workflow";
pub const GATE: &str = ".github/workflows/gate.yml";
pub const RELEASE: &str = ".github/workflows/release.yml";
pub const ACCEPTANCE: &str = ".github/workflows/acceptance.yml";
pub const ACCEPTANCE_DAILY: &str = ".github/workflows/acceptance-daily.yml";
pub const FIXTURE: &str = "spira/release-fixture.sh";
pub const TRAILER: &str = "spira/release-trailer.sh";
pub const IMAGE: &str = ".github/workflows/testenv-image.yml";
pub const PROV_FIX: &str = "spira/test-fixtures/ephemeral-ci-v1/provision-action.yml";
pub const TEAR_FIX: &str = "spira/test-fixtures/ephemeral-ci-v1/teardown-action.yml";

fn is_key2(l: &str) -> bool {
    // ^  [a-z_-]+:$
    l.strip_prefix("  ")
        .and_then(|r| r.strip_suffix(':'))
        .is_some_and(|w| {
            !w.is_empty()
                && w.bytes()
                    .all(|b| b.is_ascii_lowercase() || b == b'_' || b == b'-')
        })
}

fn join(ls: &[&str]) -> String {
    let mut s = String::new();
    for l in ls {
        s.push_str(l);
        s.push('\n');
    }
    s
}

/// The lines after the first line equal to `  <name>:`, up to the next two-space key.
pub fn block(text: &str, name: &str) -> String {
    let head = format!("  {name}:");
    let ls: Vec<&str> = text.lines().collect();
    let Some(i) = ls.iter().position(|l| *l == head) else {
        return String::new();
    };
    let body: Vec<&str> = ls[i + 1..]
        .iter()
        .take_while(|l| !is_key2(l))
        .copied()
        .collect();
    join(&body)
}

/// A job's `if:` value (the first `    if:` line of its block), with the key stripped.
pub fn job_if(text: &str, name: &str) -> String {
    block(text, name)
        .lines()
        .find_map(|l| {
            l.strip_prefix("    if:")
                .map(|r| r.trim_start_matches(' ').to_string())
        })
        .unwrap_or_default()
}

/// A step's lines: after the first `      - name: <title>` line (a prefix match unless
/// `exact`), up to the next `      - name:`.
pub fn step(text: &str, title: &str, exact: bool) -> String {
    let head = format!("      - name: {title}");
    let ls: Vec<&str> = text.lines().collect();
    let Some(i) = ls.iter().position(|l| {
        if exact {
            *l == head
        } else {
            l.starts_with(&head)
        }
    }) else {
        return String::new();
    };
    join(
        &ls[i + 1..]
            .iter()
            .take_while(|l| !l.starts_with("      - name:"))
            .copied()
            .collect::<Vec<_>>(),
    )
}

/// The lines after the first line satisfying `start`, up to (not including) `end`.
fn between(text: &str, start: impl Fn(&str) -> bool, end: impl Fn(&str) -> bool) -> String {
    let ls: Vec<&str> = text.lines().collect();
    let Some(i) = ls.iter().position(|l| start(l)) else {
        return String::new();
    };
    join(
        &ls[i + 1..]
            .iter()
            .take_while(|l| !end(l))
            .copied()
            .collect::<Vec<_>>(),
    )
}

/// The top-level `on:` block, through the next top-level key.
fn on_block(text: &str) -> String {
    let ls: Vec<&str> = text.lines().collect();
    let Some(i) = ls.iter().position(|l| l.starts_with("on:")) else {
        return String::new();
    };
    join(
        &ls[i + 1..]
            .iter()
            .take_while(|l| !l.starts_with(|c: char| c.is_ascii_lowercase()))
            .copied()
            .collect::<Vec<_>>(),
    )
}

/// The top-level `concurrency:` block, through the next top-level key.
pub fn concurrency(text: &str) -> String {
    let ls: Vec<&str> = text.lines().collect();
    let Some(i) = ls.iter().position(|l| l.starts_with("concurrency:")) else {
        return String::new();
    };
    let mut out = vec![ls[i]];
    for l in &ls[i + 1..] {
        out.push(l);
        if l.starts_with(|c: char| c.is_ascii_lowercase()) && !l.starts_with("concurrency:") {
            break;
        }
    }
    join(&out)
}

/// An action.yml's required inputs.
pub fn required_inputs(action: &str) -> Vec<String> {
    let (mut in_inputs, mut name, mut out) = (false, String::new(), Vec::new());
    for l in action.lines() {
        if l.starts_with("inputs:") {
            in_inputs = true;
            continue;
        }
        if l.starts_with("outputs:") || l.starts_with("runs:") {
            in_inputs = false;
            continue;
        }
        if in_inputs {
            if let Some(w) = l.strip_prefix("  ").and_then(|r| r.strip_suffix(':')) {
                if w.starts_with(|c: char| c.is_ascii_lowercase())
                    && w.len() > 1
                    && w.bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                {
                    name = w.to_string();
                }
            }
            if !name.is_empty() && l == "    required: true" {
                out.push(name.clone());
            }
        }
    }
    out
}

/// A workflow passes provision's vm-token to teardown.
pub fn vm_token_wired(text: &str) -> bool {
    text.contains("vm-token: ${{ steps.vm.outputs.vm-token }}")
        && text.find("vm-token:").is_some_and(|i| {
            text[i + "vm-token:".len()..].contains("needs.provision.outputs.vm-token")
        })
}

/// The teardown inputs a spilling workflow must pass so the EC2 instance is read and
/// terminated; empty when provision does not spill (or the spill is `off`).
pub fn spill_teardown_missing(text: &str) -> Vec<&'static str> {
    let spills = block(text, "provision").lines().any(|l| {
        l.trim()
            .strip_prefix("spill:")
            .is_some_and(|v| !v.trim().is_empty() && v.trim() != "off")
    });
    if !spills {
        return Vec::new();
    }
    let (p, t) = (block(text, "provision"), block(text, "teardown"));
    let wired = |inp: &str| match inp {
        "aws-role-to-assume" => t
            .lines()
            .any(|l| l.trim().starts_with("aws-role-to-assume:") && l.contains("secrets.")),
        _ => {
            p.contains(&format!("{inp}: ${{{{ steps.vm.outputs.{inp} }}}}"))
                && t.lines().any(|l| {
                    l.trim().starts_with(&format!("{inp}:"))
                        && l.contains(&format!("needs.provision.outputs.{inp}"))
                })
        }
    };
    ["backend", "instance-id", "run-record", "aws-role-to-assume"]
        .into_iter()
        .filter(|i| !wired(i))
        .collect()
}

/// A job that runs on the provisioned runner must not bypass a failed provision: its `if:`
/// either is absent, checks `needs.provision.result == 'success'`, or uses neither
/// `always()` nor `cancelled()`.
pub fn provision_if_ok(cond: &str) -> bool {
    cond.is_empty()
        || cond.contains("needs.provision.result == 'success'")
        || !(cond.contains("always()") || cond.contains("cancelled()"))
}

/// Jobs whose own `runs-on:` names the provisioned label.
pub fn provisioned_jobs(text: &str) -> Vec<String> {
    let (mut job, mut out) = (String::new(), Vec::new());
    for l in text.lines() {
        if is_key2(l) {
            job = l.trim().trim_end_matches(':').to_string();
        }
        if l.starts_with("    runs-on:") && l.contains("needs.provision.outputs.label") {
            out.push(job.clone());
        }
    }
    out
}

/// The text without its comment lines: a comment naming a command provides nothing.
fn code_of(text: &str) -> String {
    join(
        &text
            .lines()
            .filter(|l| !l.trim_start().starts_with('#'))
            .collect::<Vec<_>>(),
    )
}

/// The jobs of a workflow, as (name, code of its block).
fn jobs_of(text: &str) -> Vec<(String, String)> {
    let ls: Vec<&str> = text.lines().collect();
    let Some(start) = ls.iter().position(|l| *l == "jobs:") else {
        return Vec::new();
    };
    let mut out: Vec<(String, Vec<&str>)> = Vec::new();
    for l in &ls[start + 1..] {
        if is_key2(l) {
            out.push((l.trim().trim_end_matches(':').to_string(), Vec::new()));
        } else if let Some(cur) = out.last_mut() {
            cur.1.push(l);
        }
    }
    out.into_iter()
        .map(|(n, b)| (n, code_of(&join(&b))))
        .collect()
}

/// The jobs a job names in `needs:` (a name or a flow list).
fn needs_of(body: &str) -> Vec<String> {
    body.lines()
        .find_map(|l| l.strip_prefix("    needs:"))
        .map(|r| {
            r.trim()
                .trim_start_matches('[')
                .trim_end_matches(']')
                .split(',')
                .map(|n| n.trim().to_string())
                .filter(|n| !n.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

/// Whether `job` is `target` or needs it, directly or through other jobs.
fn needs_through(jobs: &[(String, String)], job: &str, target: &str) -> bool {
    let mut seen: Vec<String> = Vec::new();
    let mut todo = vec![job.to_string()];
    while let Some(j) = todo.pop() {
        if j == target {
            return true;
        }
        if seen.contains(&j) {
            continue;
        }
        if let Some((_, body)) = jobs.iter().find(|(n, _)| *n == j) {
            todo.extend(needs_of(body));
        }
        seen.push(j);
    }
    false
}

/// A line that pushes a ref (a notes push is not one) or makes a release or draft.
fn makes_tag_or_release(code: &str) -> bool {
    code.lines().any(|l| {
        l.contains("gh release create")
            || l.contains("gh release edit")
            || l.contains("gh release upload")
            || ((l.contains("git push") || l.contains("push origin")) && !l.contains("refs/notes"))
    })
}

/// A line that writes to the forge at all: a tag, release, draft or note, or a deletion of one.
fn writes_to_forge(code: &str) -> bool {
    makes_tag_or_release(code)
        || code.lines().any(|l| {
            l.contains("git notes")
                || l.contains("refs/notes")
                || l.contains("release-retract.sh")
                || l.contains("gh release delete")
                || l.contains("--method DELETE")
        })
}

/// The release cut's order: the tag and the release come last, from the file acceptance
/// tested, one cut at a time, and a ref other than main writes nothing.
/// Job-level `env:` lines that read the runner context, which GitHub accepts only inside steps.
fn job_env_runner_context(body: &str) -> bool {
    let mut in_env = false;
    for l in body.lines() {
        let indent = l.len() - l.trim_start().len();
        if l.trim().is_empty() {
            continue;
        }
        if indent == 4 {
            in_env = l.trim_end() == "    env:";
        } else if in_env && indent > 4 && l.contains("runner.") {
            return true;
        }
    }
    false
}

fn release_order(j: &mut Judge, w: &Workflows) {
    let Some(g) = w.gate.as_deref() else { return };
    let jobs = jobs_of(g);
    for (name, body) in &jobs {
        if job_env_runner_context(body) {
            j.fail(GATE, format!("job '{name}' reads the runner context in its job-level env: GitHub refuses the workflow; set it in a step's env"));
        }
    }
    other_files_make_nothing(j, w);
    let acceptance_job = jobs
        .iter()
        .find(|(_, b)| b.contains("uses: ./.github/workflows/acceptance.yml"))
        .map(|(n, _)| n.clone());
    j.located(
        GATE,
        "the job calling acceptance.yml",
        acceptance_job.as_deref().unwrap_or(""),
    );
    let conc = concurrency(g);
    for needle in ["'release-cut'", "inputs.cut"] {
        j.want(
            GATE,
            "gate.yml's concurrency group admits one cut at a time",
            needle,
            &conc,
        );
    }
    for (name, body) in &jobs {
        if makes_tag_or_release(body) {
            publisher_follows_acceptance(j, g, &jobs, name, acceptance_job.as_deref());
        }
        if writes_to_forge(body) && !job_if(g, name).contains("github.ref == 'refs/heads/main'") {
            j.fail(GATE, format!("job '{name}' can write a tag, release, draft or note from a ref other than main"));
        }
        if name != "publish" && body.contains("\"done\"") {
            j.fail(
                GATE,
                format!("job '{name}' states done: only a published release does"),
            );
        }
    }
    rehearsal_runs_every_job(j, g, &jobs);
    publication_and_retraction(j, w, g, acceptance_job.as_deref().unwrap_or(""));
}

/// The other workflows make no tag, release or draft, and none builds an archive after acceptance.
fn other_files_make_nothing(j: &mut Judge, w: &Workflows) {
    for (file, text) in [
        (RELEASE, &w.release),
        (ACCEPTANCE, &w.acceptance),
        (ACCEPTANCE_DAILY, &w.acceptance_daily),
    ] {
        let Some(t) = text.as_deref() else { continue };
        let code = code_of(t);
        if makes_tag_or_release(&code) {
            j.fail(
                file,
                "pushes a release tag or makes a release or draft outside gate.yml's publish job: it is outside the concurrency group that admits one cut at a time, and acceptance's verdict is not reported before it".into(),
            );
        }
        if code.contains("gh workflow run") || code.contains("cut=true") {
            j.fail(
                file,
                "dispatches gate.yml or asks for a cut: releases are cut only by release.sh cut --dispatch".into(),
            );
        }
        if file == ACCEPTANCE && (code.contains("build-tarball.sh") || code.contains("tar -c")) {
            j.fail(file, "builds an archive after acceptance: the published asset must be the file acceptance tested".into());
        }
    }
}

/// A job that can push a tag or make a release needs the acceptance job's success, and takes
/// the file it tested from the run's artifact without rebuilding it.
fn publisher_follows_acceptance(
    j: &mut Judge,
    g: &str,
    jobs: &[(String, String)],
    name: &str,
    acceptance_job: Option<&str>,
) {
    let body = jobs
        .iter()
        .find(|(n, _)| n == name)
        .map_or("", |(_, b)| b.as_str());
    let after_verdict = acceptance_job.is_some_and(|a| name != a && needs_through(jobs, name, a))
        && job_if(g, name).contains("needs.acceptance.result == 'success'");
    if !after_verdict {
        j.fail(GATE, format!("job '{name}' can push a release tag or make a release or draft before the acceptance verdict is reported"));
    }
    for needle in [
        "build-tarball.sh",
        "make release-bins",
        "tar -c",
        "gh release upload",
    ] {
        if body.contains(needle) {
            j.fail(GATE, format!("job '{name}' runs {needle:?}: the published asset must be the file acceptance tested, never rebuilt or repacked"));
        }
    }
    if !(body.contains("download-artifact") && body.contains("release-tarball-")) {
        j.fail(
            GATE,
            format!("job '{name}' does not take the tested tarball from the run's artifact"),
        );
    }
}

/// A dispatched cut off main runs the cut, build and acceptance jobs, and ends in a rehearsal
/// that writes nothing.
fn rehearsal_runs_every_job(j: &mut Judge, g: &str, jobs: &[(String, String)]) {
    for job in ["cut", "release", "acceptance"] {
        let cond = job_if(g, job);
        j.located(GATE, &format!("the {job} job's if:"), &cond);
        if cond.contains("github.ref") {
            j.fail(GATE, format!("a dispatched branch cut skips the {job} job: a rehearsal runs the same jobs on any ref"));
        }
    }
    match jobs.iter().find(|(n, _)| n == "rehearse") {
        Some((_, body)) => {
            if writes_to_forge(body) {
                j.fail(GATE, "the rehearse job writes to the forge".into());
            }
            j.want(
                GATE,
                "a rehearsal's notice says idle, never done",
                "\"idle\"",
                body,
            );
        }
        None => j.fail(
            GATE,
            "the rehearse job was not located (positive control)".into(),
        ),
    }
}

/// Publication checks the tarball's commit, a failed one is retracted, and the build uploads
/// the file acceptance and publication both take.
fn publication_and_retraction(j: &mut Judge, w: &Workflows, g: &str, acceptance_job: &str) {
    let publish = block(g, "publish");
    j.located(GATE, "the publish job block", &publish);
    j.want(
        GATE,
        "publication is refused when the tarball's commit differs from the tag's",
        "Verify the tarball is the tested commit's",
        &publish,
    );
    j.want(
        GATE,
        "the tag is made for the number the tarball was named with",
        "--tag \"$VERSION\"",
        &publish,
    );
    let retract_if = job_if(g, "retract");
    j.located(GATE, "the retract job's if:", &retract_if);
    for (d, n) in [
        ("retract fires even when publish is cancelled", "always()"),
        (
            "retract fires on a failed publication",
            "needs.publish.result == 'failure'",
        ),
        (
            "retract fires on a cancelled publication",
            "needs.publish.result == 'cancelled'",
        ),
    ] {
        j.want(GATE, d, n, &retract_if);
    }
    j.want(
        GATE,
        "retract runs release-retract.sh",
        "spira/release-retract.sh",
        &block(g, "retract"),
    );
    if let Some(r) = w.release.as_deref() {
        j.want(
            RELEASE,
            "release.yml uploads the tarball for acceptance and publication",
            "name: release-tarball-",
            r,
        );
    }
    j.want(
        GATE,
        "acceptance is handed the build's artifact",
        "artifact: release-tarball-",
        &block(g, acceptance_job),
    );
}

/// The workflow files, as read (`None` = absent).
pub struct Workflows {
    pub gate: Option<String>,
    pub release: Option<String>,
    pub fixture: Option<String>,
    pub trailer: Option<String>,
    pub acceptance: Option<String>,
    pub acceptance_daily: Option<String>,
    pub image: Option<String>,
    pub prov_fix: Option<String>,
    pub tear_fix: Option<String>,
}

/// The findings so far, as (file, message).
struct Judge(Vec<(&'static str, String)>);

impl Judge {
    fn fail(&mut self, file: &'static str, m: String) {
        self.0.push((file, m));
    }
    fn want(&mut self, file: &'static str, d: &str, needle: &str, hay: &str) {
        if !hay.contains(needle) {
            self.fail(file, format!("{d}: expected {needle:?}"));
        }
    }
    fn nowant(&mut self, file: &'static str, d: &str, needle: &str, hay: &str) {
        if hay.contains(needle) {
            self.fail(file, format!("{d}: {needle:?} is present"));
        }
    }
    /// A block the checks below read came back empty: they would be vacuous.
    fn located(&mut self, file: &'static str, what: &str, b: &str) {
        if b.is_empty() {
            self.fail(
                file,
                format!(
                    "{what} was not located (positive control) — the checks on it would be vacuous"
                ),
            );
        }
    }
}

/// The `acceptance` job installs the host's podman, promptlessly, before its release smoke.
fn host_podman(j: &mut Judge, file: &'static str, workflow: &str) {
    // The step's code only: a comment naming the command provides nothing.
    let job = block(workflow, "acceptance");
    let before_smoke = job.split("- name: Run release smoke").next().unwrap_or("");
    let podman: String = step(before_smoke, "Install podman", true)
        .lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .map(|l| l.split(" #").next().unwrap_or(l))
        .collect::<Vec<_>>()
        .join("\n")
        .replace("\\\n", " ");
    // sudo drops the caller's environment, and -y does not answer dpkg's conffile
    // prompt: every command installing podman has to carry every part itself.
    let mut installs: Vec<&str> = podman
        .split(['\n', ';', '&', '|'])
        .filter(|c| c.contains("apt-get install") && c.split_whitespace().any(|w| w == "podman"))
        .collect();
    if installs.is_empty() {
        installs.push("");
    }
    for install in installs {
        for needle in [
            "sudo DEBIAN_FRONTEND=noninteractive apt-get install -yq",
            "-o Dpkg::Options::=--force-confdef",
            "-o Dpkg::Options::=--force-confold",
        ] {
            j.want(
                file,
                "acceptance provides podman from the host's packages",
                needle,
                install,
            );
        }
    }
}

/// Every unmet property, as (file, message).
pub fn judge(w: &Workflows) -> Vec<(&'static str, String)> {
    let mut j = Judge(Vec::new());
    let Some(g) = w.gate.as_deref() else {
        j.fail(GATE, "missing".into());
        return j.0;
    };

    // 1. the real gate, not a cheaper subset
    j.want(GATE, "the file has a name (positive control)", "name:", g);
    j.want(
        GATE,
        "runs spira-lint's inventory rule",
        "spira-lint --only inventory",
        g,
    );
    j.want(
        GATE,
        "runs spira-lint's literal-lint rule",
        "spira-lint --only literal-lint",
        g,
    );
    j.want(
        GATE,
        "runs spira-lint's scratch-fence rule",
        "spira-lint --only scratch-fence",
        g,
    );
    j.want(
        GATE,
        "runs the testenv runner on the staged release's build",
        "testenv --artifacts \"$SPIRA_RELEASE/bin\" --suites -",
        g,
    );
    j.want(
        GATE,
        "its retry tests the same prebuilt set",
        "GATE_RETRY_ARTIFACTS=\"$SPIRA_RELEASE/bin\" bash spira/gate-retry.sh",
        g,
    );
    // 2. queue and publish PRs run the whole corpus
    j.want(
        GATE,
        "the selected list is piped via --suites",
        "--suites",
        g,
    );
    j.want(
        GATE,
        "queue and publish PRs match their branches",
        "spira/(queue|publish)/",
        g,
    );
    // 3. an infrastructure fault is not a branch failure
    j.want(GATE, "the harness-fault exit code is handled", "75", g);
    // 4. release only by explicit dispatch, only on the base branch
    let cut_if = job_if(g, "cut");
    let pub_if = job_if(g, "publish");
    j.located(GATE, "the cut job's if: condition", &cut_if);
    j.want(GATE, "a job depends on the gate", "needs:", g);
    j.want(GATE, "release.sh cut is what tags", "release.sh", g);
    j.nowant(
        GATE,
        "a dispatched branch cut is a rehearsal, so the cut job is not skipped off main",
        "github.ref",
        &cut_if,
    );
    j.want(
        GATE,
        "cut requires an explicit workflow_dispatch",
        "github.event_name == 'workflow_dispatch'",
        &cut_if,
    );
    j.want(
        GATE,
        "cut requires the cut input to be true",
        "inputs.cut == true",
        &cut_if,
    );
    // 4b. cut and publish survive skipped suites (sp-7k4qh)
    j.want(GATE, "cut names a status function", "!cancelled()", &cut_if);
    j.want(
        GATE,
        "cut requires the gate to have passed",
        "needs.gate.result == 'success'",
        &cut_if,
    );
    j.want(
        GATE,
        "publish names a status function",
        "!cancelled()",
        &pub_if,
    );
    j.want(
        GATE,
        "publish requires acceptance to have passed",
        "needs.acceptance.result == 'success'",
        &pub_if,
    );
    j.want(
        GATE,
        "publish writes only from main",
        "github.ref == 'refs/heads/main'",
        &pub_if,
    );
    // 4c. cut sources its positive control from the run that tested the SHA (sp-5h238)
    let cut_step = {
        let ls: Vec<&str> = g.lines().collect();
        match ls.iter().position(|l| *l == "  cut:") {
            Some(i) => join(
                &ls[i..]
                    .iter()
                    .take_while(|l| **l != "  release:")
                    .copied()
                    .collect::<Vec<_>>(),
            ),
            None => String::new(),
        }
    };
    j.want(
        GATE,
        "cut walks the runs for an artifact",
        "for _rid in",
        &cut_step,
    );
    // 5. the cut builds and tests its candidate by direct calls; no tag trigger is involved
    j.want(
        GATE,
        "release.yml is invoked directly",
        "uses: ./.github/workflows/release.yml",
        g,
    );
    j.want(
        GATE,
        "acceptance.yml is invoked directly",
        "uses: ./.github/workflows/acceptance.yml",
        g,
    );
    match w.release.as_deref() {
        Some(r) => {
            j.want(
                RELEASE,
                "release.yml accepts being called",
                "workflow_call",
                r,
            );
            // the release names the anonymously pullable fixture of its own tree
            let fx = step(r, "Name the published Testenv fixture", true);
            j.located(RELEASE, "the name-the-fixture step", &fx);
            j.want(
                RELEASE,
                "release.yml runs the fixture script on the release's own testenv",
                "bash spira/release-fixture.sh target/x86_64-unknown-linux-gnu/release/testenv",
                &fx,
            );
            match w.fixture.as_deref() {
                Some(f) => {
                    j.want(
                        FIXTURE,
                        "release.yml reads the testenv manifest without credentials",
                        "https://ghcr.io/token?service=ghcr.io&scope=repository:",
                        f,
                    );
                    j.want(
                        FIXTURE,
                        "release.yml derives the testenv tag from the release tree",
                        "container tag --tree",
                        f,
                    );
                    j.want(
                        FIXTURE,
                        "the fixture script survives a failed request under bash -e",
                        "\nset +e\n",
                        f,
                    );
                    j.want(
                        FIXTURE,
                        "the fixture script accepts exactly 64 hex characters of digest",
                        "^sha256:[0-9a-f]{64}$",
                        f,
                    );
                }
                None => j.fail(FIXTURE, "missing".into()),
            }
            let pb = step(g, "Publish the release", true);
            j.located(GATE, "the publish job's Publish the release step", &pb);
            j.want(
                GATE,
                "the publish step records the testenv fixture in the notes",
                "bash spira/release-trailer.sh \"$SHA\" \"$TESTENV_IMAGE\" \"$TESTENV_DIGEST\"",
                &pb,
            );
            j.want(
                GATE,
                "the release is pinned to the tested commit",
                "--target \"$SHA\"",
                &pb,
            );
            j.want(
                GATE,
                "the release is made only on the tag it names",
                "--verify-tag",
                &pb,
            );
            j.want(
                GATE,
                "the release links the run that tested it",
                "--run-url \"$run_url\"",
                &pb,
            );
            match w.trailer.as_deref() {
                Some(t) => {
                    j.want(
                        TRAILER,
                        "release.yml records testenv-image: in the notes",
                        "testenv-image: %s",
                        t,
                    );
                    j.want(
                        TRAILER,
                        "release.yml records testenv-digest: in the notes",
                        "testenv-digest: %s",
                        t,
                    );
                }
                None => j.fail(TRAILER, "missing".into()),
            }
        }
        None => j.fail(RELEASE, "missing".into()),
    }
    // 6. history and tags are fetched
    j.want(GATE, "fetch-depth is set", "fetch-depth", g);
    j.want(GATE, "tags are fetched", "fetch-tags", g);
    // 7. the runner is provisioned per run
    j.want(
        GATE,
        "the VM is provisioned",
        "ephemeral-ci/provision@v2",
        g,
    );
    j.want(
        GATE,
        "the gate targets that VM",
        "needs.provision.outputs.label",
        g,
    );
    // 8. the VM is destroyed whatever the outcome
    j.want(GATE, "teardown runs", "ephemeral-ci/teardown@v2", g);
    j.want(GATE, "teardown is unconditional", "always()", g);
    // 9. the gate confirms which machine it landed on
    j.want(GATE, "the runner identity is checked", "RUNNER_NAME", g);
    // 10. host dependencies are installed
    j.want(GATE, "host dependencies are installed", "runner-deps.sh", g);
    j.want(
        GATE,
        "the selected suites are preflighted",
        "testenv preflight",
        g,
    );
    // 11. the test image is acquired, not built
    j.want(
        GATE,
        "the gate names a registry",
        "SPIRA_TESTENV_REGISTRY",
        g,
    );
    j.want(GATE, "the gate authenticates to it", "podman login", g);
    // 12. the image is published only under the closure hash
    match w.image.as_deref() {
        Some(i) => {
            j.want(IMAGE, "the file has a name (positive control)", "name:", i);
            j.want(
                IMAGE,
                "it publishes through testenv's container driver",
                "testenv container publish",
                i,
            );
            j.want(
                IMAGE,
                "an already-published tag is skipped",
                "manifest inspect",
                i,
            );
            j.want(
                IMAGE,
                "the registry path is lowercased",
                "tr '[:upper:]' '[:lower:]'",
                i,
            );
            j.want(
                IMAGE,
                "the publish is grouped by its tag (over-broad-scopes #15)",
                "group: testenv-image-${{ needs.tag.outputs.tag }}",
                i,
            );
            j.nowant(
                IMAGE,
                "the testenv closure is derived, not hand-kept",
                "TESTENV_CLOSURE",
                i,
            );
            j.want(
                IMAGE,
                "the driver key hashes the computed closure",
                "steps.closure.outputs.closure",
                i,
            );
            j.want(
                IMAGE,
                "the driver is built only on a cache miss",
                "if: steps.driver.outputs.cache-hit != 'true'",
                i,
            );
        }
        None => j.fail(IMAGE, "missing".into()),
    }
    // 13. two pushes to the base branch cannot cancel one another
    let conc = concurrency(g);
    j.want(
        GATE,
        "the concurrency block was found (positive control)",
        "group:",
        &conc,
    );
    j.want(
        GATE,
        "the push group is keyed on the commit",
        "github.sha",
        &conc,
    );
    j.want(
        GATE,
        "a pull request still supersedes itself",
        "cancel-in-progress",
        &conc,
    );
    // 13b. a closed PR joins its own PR's group, never the ref main shares with a dispatch (sp-i09tf9)
    let pr = block(g, "pull_request");
    j.located(GATE, "the pull_request trigger block", &pr);
    j.want(
        GATE,
        "the pull_request trigger adds the closed type",
        "closed",
        &pr,
    );
    j.want(GATE, "the pull_request trigger keeps opened", "opened", &pr);
    j.want(GATE, "a pull_request run keys its group on its PR number, never on the ref a merged PR shares with main", "github.event.pull_request.number", &conc);
    j.want(
        GATE,
        "the pull_request arm is chosen before the ref fallback",
        "github.event_name == 'pull_request' && format('pr-{0}', github.event.pull_request.number)",
        &conc,
    );
    // 13c. a closed-PR run does no work
    let sel_job = block(g, "select");
    j.located(GATE, "the select job block", &sel_job);
    j.want(
        GATE,
        "select refuses to run for a closed PR",
        "event.action != 'closed'",
        &sel_job,
    );
    // the suites job is bounded
    let suites_job = block(g, "suites");
    j.located(GATE, "the suites job block", &suites_job);
    let tm = Regex::new(r"(?m)^[ \t]*timeout-minutes:[ \t]*([0-9]+)").expect("static regex");
    match tm.captures(&suites_job).and_then(|c| c[1].parse::<u64>().ok()) {
        None => j.fail(GATE, "the suites job sets no timeout-minutes: it inherits GitHub's 360-minute default and a wedge holds a provisioned VM for six hours".into()),
        Some(t) if !(t > 24 && t < 360) => {
            j.fail(GATE, format!("the suites timeout-minutes is {t}: it must exceed one measured pass (24) and stay under the 360 default"))
        }
        Some(_) => {}
    }
    // 14. push to main selects nothing
    let sel = step(g, "Select suites", false);
    j.located(GATE, "the Select suites step", &sel);
    j.want(
        GATE,
        "select matches queue and publish PRs",
        "spira/(queue|publish)/",
        &sel,
    );
    j.want(
        GATE,
        "queue and publish selection enumerates the corpus",
        "find spira -maxdepth 1 -name 'test-*.sh'",
        &sel,
    );
    j.want(GATE, "select has a dedicated push branch", "\"push\"", &sel);
    let push_branch = between(
        &sel,
        |l| l.contains("= \"push\""),
        |l| l == "          else",
    );
    j.located(GATE, "the push branch of the select step", &push_branch);
    j.want(GATE, "push selects nothing", "_s=\"\"", &push_branch);
    let fallback = between(&sel, |l| l == "          else", |l| l == "          fi");
    j.located(GATE, "the merge_group/dispatch fallback branch", &fallback);
    j.want(
        GATE,
        "the merge_group/dispatch fallback enumerates the corpus",
        "test-*.sh",
        &fallback,
    );
    let suites_step = step(g, "Suites", false);
    j.located(GATE, "the Suites step block", &suites_step);
    j.want(
        GATE,
        "the suites step pipes the pre-computed list to the runner",
        "--suites -",
        &suites_step,
    );
    // 15. cut asserts a green gate check and non-empty suite results before tagging
    let cut = block(g, "cut");
    j.located(GATE, "the cut job block", &cut);
    for (d, n) in [
        ("cut confirms the SHA is a queue PR head", "spira/queue/*"),
        ("cut queries check-runs for the SHA", "check-runs"),
        ("cut filters on the gate check name", "\"gate\""),
        ("cut looks up the queue PR's own run", "event=pull_request"),
        ("cut checks the batch-results artifact", "batch-results"),
        ("cut counts .result files", ".result"),
        (
            "cut has actions:read to read the queue PR's run",
            "actions: read",
        ),
        ("release.sh cut receives the workspace", "release.sh cut"),
        ("cut chooses the candidate without making a tag", "--plan"),
        ("a refused cut exits the job non-zero", "exit 1"),
    ] {
        j.want(GATE, d, n, &cut);
    }
    let assert = step(&cut, "Assert gate check", true);
    j.located(GATE, "the cut's Assert gate check step", &assert);
    j.want(
        GATE,
        "the green gate assertion runs on main",
        "if: ${{ github.ref == 'refs/heads/main' }}",
        &assert,
    );
    for (d, n) in [
        (
            "cut accepts queue and publish PR heads (sp-3e2wt)",
            "spira/queue/*|spira/publish/*)",
        ),
        (
            "cut refuses any other head",
            "is not the head of a queue batch PR",
        ),
        (
            "cut counts only a successful gate check",
            "select(.name == \"gate\" and .conclusion == \"success\")",
        ),
        (
            "cut compares the result count against the corpus",
            "_want=\"$(find spira -maxdepth 1 -name 'test-*.sh' | wc -l)\"",
        ),
        (
            "a tree with no suite asserts only the green gate check",
            "the green gate check is the whole assertion",
        ),
        ("a run short of the corpus refuses", "-ge \"${_want:-1}\""),
    ] {
        j.want(GATE, d, n, &assert);
    }
    let build = step(&cut, "Build spira-config for release.sh", true);
    j.located(GATE, "the cut's Build spira-config step", &build);
    j.want(
        GATE,
        "cut builds spira-config",
        "cargo build --release --locked -p spira-config",
        &build,
    );
    j.want(
        GATE,
        "cut puts spira-config on PATH",
        ">> \"$GITHUB_PATH\"",
        &build,
    );
    let line_of = |t: &str| cut.lines().position(|l| l == t);
    match (line_of("      - name: Build spira-config for release.sh"), line_of("      - name: Choose the candidate release number")) {
        (Some(b), Some(c)) if b < c => {}
        _ => j.fail(GATE, "cut builds spira-config before release.sh runs (sp-y5wki): expected the build step before \"Choose the candidate release number\"".into()),
    }
    let cut_out = between(
        &cut,
        |l| l.starts_with("    outputs:"),
        |l| {
            l.strip_prefix("    ").is_some_and(|r| {
                r.split_once(':').is_some_and(|(k, _)| {
                    !k.is_empty()
                        && k.bytes()
                            .all(|b| b.is_ascii_lowercase() || b == b'_' || b == b'-')
                })
            })
        },
    );
    j.want(GATE, "cut outputs prev-tag", "prev-tag", &cut_out);
    // 16. a failed provision leaves the gate check failing, not skipped
    let gate_job = block(g, "gate");
    j.located(GATE, "the gate verdict job block", &gate_job);
    for (d, n) in [
        ("gate needs provision", "provision"),
        ("gate needs suites", "suites"),
        ("gate needs build", "build"),
        ("gate runs even when needs failed", "!cancelled()"),
        ("gate runs on a hosted runner", "ubuntu-latest"),
        ("gate exits 75 on a provision fault", "75"),
        ("gate checks provision.result", "provision.result"),
        ("gate checks suites.result", "suites.result"),
        // 19. an empty selection is green
        ("gate exits cleanly on an empty selection", "exit 0"),
        (
            "gate checks the select output before provision",
            "select.outputs.suites",
        ),
    ] {
        j.want(GATE, d, n, &gate_job);
    }
    // 16b. build runs in parallel with provision; suites downloads its binaries
    let build = block(g, "build");
    j.located(GATE, "the build job block", &build);
    j.want(GATE, "the build job needs select", "needs: select", &build);
    j.want(GATE, "the build job calls make build", "make build", &build);
    j.want(
        GATE,
        "the build job uploads the binaries artifact",
        "upload-artifact",
        &build,
    );
    j.want(GATE, "the suites job needs build", "build", &suites_job);
    j.want(
        GATE,
        "the suites job downloads the binaries artifact",
        "download-artifact",
        &suites_job,
    );
    // 29. GitHub Actions is a launcher: the suites job stages its build as a release and
    // sets SPIRA_RELEASE and PATH from it for every later step (sp-6cbna). Without it
    // conf.sh fails closed on a missing spira-config and every by-name tool resolves to
    // nothing of this commit's.
    let stage = step(g, "Stage the build as a release", true);
    j.located(GATE, "the Stage the build as a release step", &stage);
    j.want(
        GATE,
        "the staging step lays out a release from the tested build",
        "/release\" build",
        &stage,
    ); // not a path: substring of a workflow text
    j.want(
        GATE,
        "the staging step takes the downloaded binaries, running no cargo",
        "--bin-dir",
        &stage,
    );
    j.want(
        GATE,
        "the staging step sets SPIRA_RELEASE for every later step",
        "SPIRA_RELEASE=%s",
        &stage,
    );
    j.want(
        GATE,
        "the staging step sets PATH for every later step",
        "PATH=%s",
        &stage,
    );
    j.want(
        GATE,
        "the staging step names the checkout as the repository under test",
        "SPIRA_REPO=%s",
        &stage,
    );
    j.want(
        GATE,
        "the staging step declares SPIRA_HOME for the release tool",
        "SPIRA_HOME: ${{ github.workspace }}/spira",
        &stage,
    );
    j.want(
        GATE,
        "the staging step writes both to GITHUB_ENV",
        "GITHUB_ENV",
        &stage,
    );
    j.want(
        GATE,
        "PATH starts with the staged release",
        "_path=\"$_rel/bin:$_rel/spira:",
        &stage,
    );
    j.want(
        GATE,
        "the suites step runs after the staging step",
        "Stage the build as a release",
        &suites_job,
    );
    // 30. lints never scan build output: the binaries land outside the checkout, and the
    // lints run spira-lint by name from the release, never a bin/ inside the tree.
    let dl = step(g, "Download binaries", true);
    j.located(GATE, "the Download binaries step", &dl);
    j.want(
        GATE,
        "binaries download outside the checkout",
        "path: ${{ runner.temp }}/",
        &dl,
    );
    let lints = step(g, "Lints", true);
    j.located(GATE, "the Lints step", &lints);
    j.want(
        GATE,
        "the lints assert spira-lint resolves from the staged release",
        "\"$SPIRA_RELEASE/bin/spira-lint\"",
        &lints,
    );
    j.nowant(
        GATE,
        "the lints do not run a spira-lint inside the checkout",
        "bin/spira-lint --only",
        &lints,
    );
    // 19/20. provision is conditional on a selection and waits for the guest agent
    let prov = block(g, "provision");
    j.located(GATE, "the provision job block", &prov);
    j.want(GATE, "provision needs the select job", "select", &prov);
    j.want(
        GATE,
        "provision is conditional on suite selection",
        "needs.select.outputs.suites",
        &prov,
    );
    j.want(GATE, "provision sets AGENT_TIMEOUT", "AGENT_TIMEOUT", &prov);
    j.want(
        GATE,
        "provision raises it to 300",
        "AGENT_TIMEOUT: 300",
        &prov,
    );
    // 22/22b. attribution can dispatch a run scoped to suites; cut is a boolean input
    let wd = block(g, "workflow_dispatch");
    j.located(GATE, "the workflow_dispatch block", &wd);
    for (d, n) in [
        ("workflow_dispatch accepts a suites input", "suites:"),
        ("the suites input is optional", "required: false"),
        ("workflow_dispatch accepts a cut input", "cut:"),
        ("the cut input is a boolean", "type: boolean"),
        ("the cut input defaults to false", "default: false"),
    ] {
        j.want(GATE, d, n, &wd);
    }
    j.want(
        GATE,
        "select checks for workflow_dispatch",
        "workflow_dispatch",
        &sel,
    );
    j.want(GATE, "select reads the suites input", "inputs.suites", &sel);
    j.want(GATE, "select checks the cut input", "inputs.cut", &sel);
    // 17. every required action input at the pinned v1 is passed
    let (prov_req, tear_req) = match (w.prov_fix.as_deref(), w.tear_fix.as_deref()) {
        (Some(p), Some(t)) => (required_inputs(p), required_inputs(t)),
        _ => {
            j.fail(
                PROV_FIX,
                "the ephemeral-ci v1 action fixtures (provision, teardown) are missing".into(),
            );
            (Vec::new(), Vec::new())
        }
    };
    let check_inputs = |j: &mut Judge, file: &'static str, text: &str| {
        for (job, req) in [("provision", &prov_req), ("teardown", &tear_req)] {
            let b = block(text, job);
            j.located(file, &format!("the {job} job block"), &b);
            for inp in req.iter() {
                j.want(
                    file,
                    &format!("{job} passes required action input {inp}"),
                    inp,
                    &b,
                );
            }
        }
    };
    check_inputs(&mut j, GATE, g);
    // 21. teardown receives provision's vm-token; 28. no job bypasses a failed provision
    let provisioned = |file: &'static str, text: &str| {
        let mut o = Vec::new();
        if !vm_token_wired(text) {
            o.push((file, "provision must output vm-token and teardown must receive needs.provision.outputs.vm-token".to_string()));
        }
        for inp in spill_teardown_missing(text) {
            let why = if inp == "run-record" {
                "the instance-end line otherwise lacks when the runner registered and whether it was online"
            } else {
                "the EC2 instance is otherwise never read or terminated"
            };
            o.push((
                file,
                format!("provision spills, so teardown must pass {inp} ({why})"),
            ));
        }
        let pb = block(text, "provision");
        if pb.is_empty() {
            o.push((
                file,
                "the provision job was located (positive control): not found".to_string(),
            ));
        } else if !pb.contains("AGENT_TIMEOUT: 300") {
            o.push((
                file,
                "provision sets AGENT_TIMEOUT to 300: expected \"AGENT_TIMEOUT: 300\"".to_string(),
            ));
        }
        for job in provisioned_jobs(text) {
            let cond = job_if(text, &job);
            if !provision_if_ok(&cond) {
                o.push((file, format!(
                    "job '{job}' runs on the provisioned runner but its if: [{cond}] uses always()/cancelled() without checking needs.provision.result — it queues on a label a failed provision never registers"
                )));
            }
        }
        o
    };
    let mut late = provisioned(GATE, g);
    match w.acceptance.as_deref() {
        Some(a) => {
            check_inputs(&mut j, ACCEPTANCE, a);
            late.extend(provisioned(ACCEPTANCE, a));
            for (d, n) in [
                (
                    "acceptance.yml was read (positive control)",
                    "workflow_dispatch",
                ),
                ("acceptance.yml accepts a tag input", "tag:"),
                (
                    "acceptance.yml can be called with the candidate's artifact",
                    "artifact:",
                ),
                (
                    "acceptance puts nix on PATH for spira-install",
                    "uses: ./.github/actions/nix",
                ),
            ] {
                j.want(ACCEPTANCE, d, n, a);
            }
            host_podman(&mut j, ACCEPTANCE, a);
            // acceptance is called by a cut or run by hand on an existing release; no push fires it
            let on = on_block(a);
            j.located(ACCEPTANCE, "the on: block", &on);
            j.want(
                ACCEPTANCE,
                "acceptance is called by the cut",
                "workflow_call",
                &on,
            );
            j.nowant(
                ACCEPTANCE,
                "acceptance does not fire on a push",
                "push:",
                &on,
            );
            j.nowant(
                ACCEPTANCE,
                "acceptance does not fire on a branch push",
                "branches",
                &on,
            );
            j.nowant(
                ACCEPTANCE,
                "acceptance does not fire on pull requests",
                "pull_request",
                &on,
            );
            let code = code_of(a);
            for needle in ["release-retract", "release delete", "release edit"] {
                j.nowant(
                    ACCEPTANCE,
                    "acceptance never deletes or publishes a release or its tag",
                    needle,
                    &code,
                );
            }
            let note = step(a, "Record the verdict in refs/notes/acceptance", true);
            j.located(ACCEPTANCE, "the note step", &note);
            j.want(
                ACCEPTANCE,
                "only a run by hand on an existing tag writes a note",
                "inputs.tag != ''",
                &note,
            );
            j.want(
                ACCEPTANCE,
                "acceptance reports its verdict as a job output",
                "verdict:",
                a,
            );
        }
        None => j.fail(ACCEPTANCE, "missing".into()),
    }
    match w.acceptance_daily.as_deref() {
        Some(a) => host_podman(&mut j, ACCEPTANCE_DAILY, a),
        None => j.fail(ACCEPTANCE_DAILY, "missing".into()),
    }
    release_order(&mut j, w);
    // The absences: pushes cannot cut, no fixed runner label, no floating image tag.
    j.nowant(
        GATE,
        "a push event cannot reach cut",
        "github.event_name == 'push'",
        &cut_if,
    );
    j.nowant(
        GATE,
        "cut does not take the newest run blindly",
        "select(.name == \"Gate\" and .conclusion == \"success\")][0].id",
        &cut_step,
    );
    j.nowant(GATE, "no fixed runner label", "self-hosted, linux, x64", g);
    j.nowant(
        GATE,
        "push does not enumerate the corpus",
        "test-*.sh",
        &push_branch,
    );
    j.nowant(
        GATE,
        "the build job does not need provision",
        "provision",
        &build,
    );
    if let Some(i) = w.image.as_deref() {
        j.nowant(IMAGE, "no floating tag is published", ":latest", i);
    }
    if let Some(a) = w.acceptance.as_deref() {
        j.nowant(
            ACCEPTANCE,
            "the comment no longer claims push auto-tests every release",
            "automatically tests each release",
            a,
        );
    }
    j.0.extend(late);
    j.0
}

impl Rule for GateWorkflow {
    fn name(&self) -> &'static str {
        NAME
    }

    fn applies_to(&self, e: &Entry) -> bool {
        [
            GATE,
            RELEASE,
            FIXTURE,
            TRAILER,
            ACCEPTANCE,
            ACCEPTANCE_DAILY,
            IMAGE,
            PROV_FIX,
            TEAR_FIX,
        ]
        .contains(&e.path.as_str())
    }

    fn check(&self, tree: &Tree) -> Result<Vec<Finding>, LintError> {
        let w = Workflows {
            gate: tree.text_of(GATE),
            release: tree.text_of(RELEASE),
            fixture: tree.text_of(FIXTURE),
            trailer: tree.text_of(TRAILER),
            acceptance: tree.text_of(ACCEPTANCE),
            acceptance_daily: tree.text_of(ACCEPTANCE_DAILY),
            image: tree.text_of(IMAGE),
            prov_fix: tree.text_of(PROV_FIX),
            tear_fix: tree.text_of(TEAR_FIX),
        };
        Ok(judge(&w)
            .into_iter()
            .map(|(path, message)| Finding {
                rule: NAME,
                path: path.into(),
                line: None,
                message,
            })
            .collect())
    }

    fn hint(&self) -> &'static str {
        "Make true each property the finding names; the workflow's own comments say why each is load-bearing."
    }
}

pub fn rules() -> Vec<Box<dyn crate::Rule>> {
    vec![Box::new(GateWorkflow)]
}

#[cfg(test)]
mod tests {
    use super::*;

    // The shipped workflows are the passing fixture; each test plants one violation in a
    // copy and requires the finding that names it.
    fn shipped() -> Workflows {
        Workflows {
            gate: Some(include_str!("../../../.github/workflows/gate.yml").to_string()),
            release: Some(include_str!("../../../.github/workflows/release.yml").to_string()),
            fixture: Some(include_str!("../../../spira/release-fixture.sh").to_string()),
            trailer: Some(include_str!("../../../spira/release-trailer.sh").to_string()),
            acceptance: Some(include_str!("../../../.github/workflows/acceptance.yml").to_string()),
            acceptance_daily: Some(
                include_str!("../../../.github/workflows/acceptance-daily.yml").to_string(),
            ),
            image: Some(include_str!("../../../.github/workflows/testenv-image.yml").to_string()),
            prov_fix: Some(
                include_str!("../../../spira/test-fixtures/ephemeral-ci-v1/provision-action.yml")
                    .to_string(),
            ),
            tear_fix: Some(
                include_str!("../../../spira/test-fixtures/ephemeral-ci-v1/teardown-action.yml")
                    .to_string(),
            ),
        }
    }

    fn planted(
        field: fn(&mut Workflows) -> &mut Option<String>,
        from: &str,
        to: &str,
    ) -> Vec<String> {
        let mut w = shipped();
        let f = field(&mut w);
        let before = f.clone().unwrap();
        let after = before.replacen(from, to, 1);
        assert_ne!(
            before, after,
            "the plant {from:?} no longer exists in the shipped file — update this test"
        );
        *f = Some(after);
        judge(&w)
            .into_iter()
            .map(|(p, m)| format!("{p}: {m}"))
            .collect()
    }

    fn gate(w: &mut Workflows) -> &mut Option<String> {
        &mut w.gate
    }
    fn trailer(w: &mut Workflows) -> &mut Option<String> {
        &mut w.trailer
    }
    fn fixture(w: &mut Workflows) -> &mut Option<String> {
        &mut w.fixture
    }
    fn acc(w: &mut Workflows) -> &mut Option<String> {
        &mut w.acceptance
    }
    fn daily(w: &mut Workflows) -> &mut Option<String> {
        &mut w.acceptance_daily
    }
    fn image(w: &mut Workflows) -> &mut Option<String> {
        &mut w.image
    }

    /// Over-broad-scopes #15 (sp-ipwlic): one global group queued every PR's image check behind
    /// every other's, and every run cold-built testenv to name a tag.
    #[test_id(t2cpzpu)]
    #[test]
    fn the_image_publish_is_grouped_by_tag_and_names_it_without_a_cold_build() {
        let got = planted(
            image,
            "group: testenv-image-${{ needs.tag.outputs.tag }}",
            "group: testenv-image",
        );
        assert!(
            got.iter().any(|m| m.contains("grouped by its tag")),
            "{got:?}"
        );
        let got = planted(
            image,
            "if: steps.driver.outputs.cache-hit != 'true'",
            "if: true",
        );
        assert!(
            got.iter().any(|m| m.contains("only on a cache miss")),
            "{got:?}"
        );
    }

    #[test_id(tob90yz)]
    #[test]
    fn the_testenv_closure_is_derived_not_listed() {
        assert_eq!(
            judge(&shipped())
                .into_iter()
                .filter(|(p, _)| *p == IMAGE)
                .count(),
            0
        );
        let got = planted(
            image,
            "steps.closure.outputs.closure",
            "env.TESTENV_CLOSURE",
        );
        assert!(
            got.iter()
                .any(|m| m.contains("the testenv closure is derived, not hand-kept")),
            "{got:?}"
        );
        assert!(
            got.iter()
                .any(|m| m.contains("the driver key hashes the computed closure")),
            "{got:?}"
        );
    }

    #[test_id(tyal65w)]
    #[test]
    fn the_shipped_workflows_pass() {
        assert_eq!(judge(&shipped()), Vec::<(&str, String)>::new());
    }

    #[test_id(t9dd567)]
    #[test]
    fn a_gate_teardown_without_provisions_run_record_is_caught() {
        let got = planted(
            gate,
            "          run-record:         ${{ needs.provision.outputs.run-record }}\n",
            "",
        );
        assert!(
            got.iter()
                .any(|m| m.contains("teardown must pass run-record")),
            "{got:?}"
        );
        let got = planted(
            gate,
            "      run-record: ${{ steps.vm.outputs.run-record }}\n",
            "",
        );
        assert!(
            got.iter()
                .any(|m| m.contains("teardown must pass run-record")),
            "{got:?}"
        );
    }

    /// sp-3e2wt: the cut accepted only queue heads and refused every publish-PR head.
    #[test_id(tkhiwgo)]
    #[test]
    fn a_cut_that_refuses_publish_heads_is_caught() {
        let got = planted(gate, "spira/queue/*|spira/publish/*)", "spira/queue/*)");
        assert!(
            got.iter()
                .any(|m| m.contains("cut accepts queue and publish PR heads")),
            "{got:?}"
        );
    }

    /// sp-y5wki: release.sh dies with no spira-config on PATH.
    #[test_id(tftp28c)]
    #[test]
    fn a_cut_without_the_spira_config_build_is_caught() {
        let build = "      - name: Build spira-config for release.sh";
        let cut = "      - name: Choose the candidate release number";
        let got = planted(gate, build, "      - name: Something else");
        assert!(
            got.iter()
                .any(|m| m.contains("cut's Build spira-config step")),
            "{got:?}"
        );
        let got = planted(
            gate,
            "cargo build --release --locked -p spira-config",
            "true",
        );
        assert!(
            got.iter()
                .any(|m| m.contains("cut builds spira-config: expected")),
            "{got:?}"
        );
        let got = planted(gate, ">> \"$GITHUB_PATH\"", ">> /dev/null");
        assert!(
            got.iter()
                .any(|m| m.contains("cut puts spira-config on PATH")),
            "{got:?}"
        );
        let mut w = shipped();
        let g = w.gate.take().unwrap();
        w.gate = Some(
            g.replacen(build, "@@", 1)
                .replacen(cut, build, 1)
                .replacen("@@", cut, 1),
        );
        let got: Vec<String> = judge(&w).into_iter().map(|(_, m)| m).collect();
        assert!(
            got.iter()
                .any(|m| m.contains("cut builds spira-config before release.sh runs")),
            "{got:?}"
        );
    }

    #[test_id(t9df517)]
    #[test]
    fn a_cut_the_forge_does_not_vouch_for_is_caught() {
        let got = planted(
            gate,
            ".conclusion == \"success\")] | length",
            "true)] | length",
        );
        assert!(
            got.iter()
                .any(|m| m.contains("cut counts only a successful gate check")),
            "{got:?}"
        );
        let got = planted(gate, "is not the head of a queue batch PR", "is odd");
        assert!(
            got.iter().any(|m| m.contains("cut refuses any other head")),
            "{got:?}"
        );
        let got = planted(gate, "-ge \"${_want:-1}\"", "-ge 0");
        assert!(
            got.iter()
                .any(|m| m.contains("a run short of the corpus refuses")),
            "{got:?}"
        );
    }

    #[test_id(trmtpal)]
    #[test]
    fn a_push_that_can_reach_cut_is_caught() {
        let got = planted(
            gate,
            "inputs.cut == true",
            "inputs.cut == true || github.event_name == 'push'",
        );
        assert!(
            got.iter()
                .any(|m| m.contains("a push event cannot reach cut")),
            "{got:?}"
        );
    }

    #[test_id(tdodknx)]
    #[test]
    fn a_pull_request_group_keyed_on_the_ref_is_caught() {
        let got = planted(
            gate,
            "group: gate-${{ github.event_name == 'pull_request' && format('pr-{0}', github.event.pull_request.number) ||",
            "group: gate-${{ ",
        );
        assert!(
            got.iter()
                .any(|m| m.contains("keys its group on its PR number")),
            "{got:?}"
        );
    }

    #[test_id(tvemal9)]
    #[test]
    fn a_fixed_runner_label_is_caught() {
        let got = planted(gate, "name:", "runs-on: [self-hosted, linux, x64]\nname:");
        assert!(
            got.iter().any(|m| m.contains("no fixed runner label")),
            "{got:?}"
        );
    }

    #[test_id(t8pbqwo)]
    #[test]
    fn an_unbounded_suites_job_is_caught() {
        let t = Regex::new(r"(?m)^([ \t]*)timeout-minutes:[ \t]*[0-9]+").unwrap();
        let mut w = shipped();
        let g = w.gate.clone().unwrap();
        let s = block(&g, "suites");
        let unbounded = t.replace(&s, "${1}timeout-minutes: 400").into_owned();
        w.gate = Some(g.replacen(&s, &unbounded, 1));
        let got: Vec<String> = judge(&w).into_iter().map(|(_, m)| m).collect();
        assert!(
            got.iter().any(|m| m.contains("timeout-minutes is 400")),
            "{got:?}"
        );
    }

    #[test_id(tq8a8tm)]
    #[test]
    fn a_dropped_required_action_input_is_caught() {
        let mut w = shipped();
        let g = w.gate.clone().unwrap();
        let tear = block(&g, "teardown");
        let stripped = join(
            &tear
                .lines()
                .filter(|l| !l.contains("pve-ca-cert"))
                .collect::<Vec<_>>(),
        );
        assert_ne!(
            tear, stripped,
            "teardown no longer passes pve-ca-cert — update this test"
        );
        w.gate = Some(g.replacen(&tear, &stripped, 1));
        let got: Vec<String> = judge(&w).into_iter().map(|(_, m)| m).collect();
        assert!(
            got.iter()
                .any(|m| m.contains("teardown passes required action input pve-ca-cert")),
            "{got:?}"
        );
    }

    #[test_id(tt2t00h)]
    #[test]
    fn a_job_that_bypasses_a_failed_provision_is_caught() {
        assert!(!provision_if_ok(
            "always() && needs.guard.outputs.already-published != 'true'"
        ));
        assert!(provision_if_ok(
            "${{ !cancelled() && needs.provision.result == 'success' }}"
        ));
        assert!(provision_if_ok(""));
        let got = planted(
            acc,
            "!cancelled() && needs.provision.result == 'success' }}",
            "always() }}",
        );
        assert!(
            got.iter()
                .any(|m| m.contains("runs on the provisioned runner")),
            "{got:?}"
        );
    }

    #[test_id(tmmyuro)]
    #[test]
    fn a_retract_that_ignores_cancellation_is_caught() {
        let got = planted(
            gate,
            "|| needs.publish.result == 'cancelled') }}",
            "|| needs.publish.result == 'skipped') }}",
        );
        assert!(
            got.iter()
                .any(|m| m.contains("retract fires on a cancelled publication")),
            "{got:?}"
        );
    }

    #[test_id(tyig7bv)]
    #[test]
    fn an_unwired_vm_token_is_caught() {
        let mut w = shipped();
        let g = w.gate.clone().unwrap();
        w.gate = Some(join(
            &g.lines()
                .filter(|l| !l.contains("vm-token"))
                .collect::<Vec<_>>(),
        ));
        let got: Vec<String> = judge(&w).into_iter().map(|(_, m)| m).collect();
        assert!(
            got.iter()
                .any(|m| m.contains("teardown must receive needs.provision.outputs.vm-token")),
            "{got:?}"
        );
    }

    #[test_id(t8qc2rf)]
    #[test]
    fn a_spilling_teardown_without_the_ec2_inputs_is_caught() {
        type Field = fn(&mut Workflows) -> &mut Option<String>;
        for (field, file) in [(gate as Field, GATE), (acc as Field, ACCEPTANCE)] {
            let text = field(&mut shipped()).clone().unwrap();
            assert!(
                block(&text, "provision").contains("spill:"),
                "{file}: positive control"
            );
            assert!(spill_teardown_missing(&text).is_empty(), "{file}");
            for inp in ["backend", "instance-id", "run-record", "aws-role-to-assume"] {
                let t = text.find("  teardown:").unwrap();
                let (head, tail) = text.split_at(t);
                let tail: String = tail
                    .lines()
                    .filter(|l| !l.trim().starts_with(&format!("{inp}:")))
                    .map(|l| format!("{l}\n"))
                    .collect();
                let mut w = shipped();
                *field(&mut w) = Some(format!("{head}{tail}"));
                let got: Vec<String> = judge(&w).into_iter().map(|(_, m)| m).collect();
                assert!(
                    got.iter()
                        .any(|m| m.contains(&format!("teardown must pass {inp}"))),
                    "{file} {inp}: {got:?}"
                );
            }
            let no_output =
                text.replacen("      backend: ${{ steps.vm.outputs.backend }}\n", "", 1);
            assert_eq!(
                spill_teardown_missing(&no_output),
                vec!["backend"],
                "{file}"
            );
            let no_record = text.replacen(
                "      run-record: ${{ steps.vm.outputs.run-record }}\n",
                "",
                1,
            );
            assert_eq!(
                spill_teardown_missing(&no_record),
                vec!["run-record"],
                "{file}"
            );
        }
        assert!(spill_teardown_missing(
            "  provision:\n    steps:\n      spill: off\n  teardown:\n"
        )
        .is_empty());
    }

    #[test_id(te7pnev)]
    #[test]
    fn a_release_that_drafts_without_naming_the_testenv_fixture_is_caught() {
        let got = planted(trailer, "testenv-digest: %s", "digest: %s");
        assert!(
            got.iter()
                .any(|m| m.contains("release.yml records testenv-digest: in the notes")),
            "{got:?}"
        );
        let got = planted(
            fixture,
            "https://ghcr.io/token?service=ghcr.io",
            "https://ghcr.io/login",
        );
        assert!(
            got.iter()
                .any(|m| m.contains("release.yml reads the testenv manifest without credentials")),
            "{got:?}"
        );
    }

    #[test_id(tc3m9l6)]
    #[test]
    fn a_suites_job_that_never_stages_a_release_is_caught() {
        let got = planted(
            gate,
            "      - name: Stage the build as a release",
            "      - name: Build the release somewhere else",
        );
        assert!(
            got.iter()
                .any(|m| m.contains("the Stage the build as a release step was not located")),
            "{got:?}"
        );
        let got = planted(
            gate,
            "printf 'PATH=%s\\n' \"$_path\" >> \"$GITHUB_ENV\"",
            "true",
        );
        assert!(
            got.iter()
                .any(|m| m.contains("the staging step sets PATH for every later step")),
            "{got:?}"
        );
        let got = planted(
            gate,
            "printf 'SPIRA_REPO=%s\\n' \"$GITHUB_WORKSPACE\" >> \"$GITHUB_ENV\"",
            "true",
        );
        assert!(
            got.iter()
                .any(|m| m.contains("names the checkout as the repository under test")),
            "{got:?}"
        );
    }

    #[test_id(tvosm1i)]
    #[test]
    fn build_output_inside_the_checkout_is_caught() {
        let got = planted(gate, "path: ${{ runner.temp }}/build", "path: bin/");
        assert!(
            got.iter()
                .any(|m| m.contains("binaries download outside the checkout")),
            "{got:?}"
        );
        let got = planted(
            gate,
            "          spira-lint --only inventory",
            "          bin/spira-lint --only inventory",
        );
        assert!(
            got.iter()
                .any(|m| m.contains("do not run a spira-lint inside the checkout")),
            "{got:?}"
        );
    }

    #[test_id(ti4769v)]
    #[test]
    fn acceptance_firing_on_a_branch_push_is_caught() {
        let got = planted(
            acc,
            "on:\n  workflow_call:",
            "on:\n  push:\n    branches: [main]\n  workflow_call:",
        );
        assert!(
            got.iter()
                .any(|m| m.contains("does not fire on a branch push")),
            "{got:?}"
        );
        assert!(
            got.iter().any(|m| m.contains("does not fire on a push")),
            "{got:?}"
        );
        let got = planted(
            acc,
            "on:\n  workflow_call:",
            "on:\n  push:\n    tags: ['spira-*']\n  workflow_call:",
        );
        assert!(
            got.iter().any(|m| m.contains("does not fire on a push")),
            "{got:?}"
        );
        assert!(on_block("on:\n  push:\n    tags: [x]\njobs:\n  a:\n").contains("tags"));
        assert!(!on_block("on:\n  push:\n    tags: [x]\njobs:\n  a:\n").contains("jobs"));
    }

    #[test_id(ttj00wm)]
    #[test]
    fn an_acceptance_without_nix_on_path_is_caught() {
        let got = planted(
            acc,
            "uses: ./.github/actions/nix",
            "uses: ./.github/actions/none",
        );
        assert!(
            got.iter()
                .any(|m| m.contains("acceptance puts nix on PATH")),
            "{got:?}"
        );
    }

    #[test_id(tsz9620)]
    #[test]
    fn an_acceptance_without_podman_from_the_host_is_caught() {
        let a = shipped().acceptance.unwrap();
        let podman = format!(
            "      - name: Install podman\n{}",
            step(&a, "Install podman", true)
        );
        let commented: String = podman.lines().map(|l| format!("#{l}\n")).collect();
        let line = "sudo apt-get update -q && sudo DEBIAN_FRONTEND=noninteractive \
                    apt-get install -yq podman -o Dpkg::Options::=--force-confdef \
                    -o Dpkg::Options::=--force-confold";
        let command_commented = podman.replacen(line, &format!("# {line}"), 1);
        for planted_step in ["", &commented, &command_commented] {
            let got = planted(acc, &podman, planted_step);
            assert!(
                got.iter()
                    .any(|m| m.contains("acceptance provides podman from the host's packages")),
                "{got:?}"
            );
        }
    }

    #[test_id(thf39el)]
    #[test]
    fn an_acceptance_podman_install_that_could_prompt_is_caught() {
        let a = shipped().acceptance.unwrap();
        let shipped_step = step(&a, "Install podman", true);
        let frontend = "DEBIAN_FRONTEND=noninteractive ";
        let confdef = " -o Dpkg::Options::=--force-confdef";
        let confold = " -o Dpkg::Options::=--force-confold";
        let command = format!(
            "sudo apt-get update -q && sudo {frontend}apt-get install -yq podman{confdef}{confold}"
        );
        let step_running = |run: &str| format!("        run: |\n          {run}\n");
        let comment_only = format!(
            "# {frontend}{confdef}{confold}\n          {}",
            command
                .replace(frontend, "")
                .replace(confdef, "")
                .replace(confold, "")
        );
        let trailing_comment = format!(
            "{} #{confdef}{confold}",
            command.replace(confdef, "").replace(confold, "")
        );
        let bare_retry = format!("{command} || sudo apt-get install -yq podman");
        for (run, missing) in [
            (command.replace(frontend, ""), frontend),
            (command.replace(confdef, ""), confdef),
            (command.replace(confold, ""), confold),
            (comment_only.clone(), frontend),
            (comment_only.clone(), confdef),
            (comment_only, confold),
            (trailing_comment, confold),
            (bare_retry, frontend),
        ] {
            let got = planted(acc, &shipped_step, &step_running(&run));
            assert!(
                got.iter().any(|m| m
                    .contains("acceptance provides podman from the host's packages")
                    && m.contains(missing.trim())),
                "{missing}: {got:?}"
            );
        }
    }

    #[test_id(tv7y5os)]
    #[test]
    fn a_daily_acceptance_that_dispatches_a_cut_is_caught() {
        let got = planted(
            daily,
            "  stale-drafts:\n",
            "  cut:\n    runs-on: ubuntu-latest\n    steps:\n      - run: gh workflow run gate.yml -f cut=true\n\n  stale-drafts:\n",
        );
        assert!(
            got.iter().any(|m| m.starts_with(ACCEPTANCE_DAILY)
                && m.contains("releases are cut only by release.sh cut --dispatch")),
            "{got:?}"
        );
    }

    #[test_id(t5rx8ij)]
    #[test]
    fn a_daily_acceptance_without_a_promptless_host_podman_is_caught() {
        let a = shipped().acceptance_daily.unwrap();
        let podman = format!(
            "      - name: Install podman\n{}",
            step(&a, "Install podman", true)
        );
        let commented: String = podman.lines().map(|l| format!("#{l}\n")).collect();
        let line = "sudo apt-get update -q && sudo DEBIAN_FRONTEND=noninteractive \
                    apt-get install -yq podman -o Dpkg::Options::=--force-confdef \
                    -o Dpkg::Options::=--force-confold";
        let frontend = "DEBIAN_FRONTEND=noninteractive";
        let confdef = "-o Dpkg::Options::=--force-confdef";
        let confold = "-o Dpkg::Options::=--force-confold";
        let all = [frontend, confdef, confold];
        let without = |part: &str| podman.replacen(&format!(" {part}"), "", 1);
        for (planted_step, missing) in [
            (String::new(), &all[..]),
            (commented, &all[..]),
            (podman.replacen(line, &format!("# {line}"), 1), &all[..]),
            (without(frontend), &all[..1]),
            (without(confdef), &all[1..2]),
            (without(confold), &all[2..]),
        ] {
            let got = planted(daily, &podman, &planted_step);
            for part in missing {
                assert!(
                    got.iter().any(|m| m.starts_with(ACCEPTANCE_DAILY)
                        && m.contains("acceptance provides podman from the host's packages")
                        && m.contains(part)),
                    "{part}: {got:?}"
                );
            }
        }
        let mut w = shipped();
        w.acceptance_daily = None;
        assert_eq!(judge(&w), vec![(ACCEPTANCE_DAILY, "missing".to_string())]);
    }

    #[test_id(t4gvqh1)]
    #[test]
    fn a_missing_gate_workflow_is_a_finding() {
        let mut w = shipped();
        w.gate = None;
        assert_eq!(judge(&w), vec![(GATE, "missing".to_string())]);
    }

    #[test_id(tiyn7yi)]
    #[test]
    fn block_extraction_matches_the_suites_awk() {
        let t = "on:\n  push:\n    branches: [main]\n  pull_request:\n    types: [closed]\njobs:\n  cut:\n    if: x\n    outputs:\n      prev-tag: y\n    steps:\n      - name: A\n        run: a\n      - name: B\n  publish:\n    if: z\n";
        assert_eq!(block(t, "pull_request"), "    types: [closed]\njobs:\n");
        assert_eq!(job_if(t, "cut"), "x");
        assert_eq!(step(t, "A", true), "        run: a\n");
        assert_eq!(
            concurrency("concurrency:\n  group: g\njobs:\n  x:\n"),
            "concurrency:\n  group: g\njobs:\n"
        );
        assert_eq!(
            required_inputs("inputs:\n  vm-token:\n    required: false\n  pve-ca-cert:\n    required: true\nruns:\n  x:\n    required: true\n"),
            vec!["pve-ca-cert"]
        );
    }
    fn has(got: &[String], needle: &str) -> bool {
        got.iter().any(|m| m.contains(needle))
    }

    #[test_id(tjy6c94)]
    #[test]
    fn a_workflow_set_that_can_push_a_tag_or_make_a_release_before_the_verdict_is_reported() {
        let got = planted(
            gate,
            "if: ${{ !cancelled() && github.ref == 'refs/heads/main' && needs.release.result == 'success' && needs.acceptance.result == 'success' &&",
            "if: ${{ !cancelled() && github.ref == 'refs/heads/main' && needs.release.result == 'success' &&",
        );
        assert!(
            has(&got, "job 'publish' can push a release tag or make a release or draft before the acceptance verdict is reported"),
            "{got:?}"
        );
        let got = planted(
            gate,
            "      - name: Build spira-config for release.sh\n",
            "      - name: Tag early\n        run: git push origin \"refs/tags/$tag\"\n\n      - name: Build spira-config for release.sh\n",
        );
        assert!(
            has(
                &got,
                "job 'cut' can push a release tag or make a release or draft before"
            ),
            "{got:?}"
        );
        let got = planted(
            acc,
            "      - name: Report the verdict\n",
            "      - name: Draft early\n        run: gh release create \"$tag\" --draft\n\n      - name: Report the verdict\n",
        );
        assert!(has(&got, "outside gate.yml's publish job"), "{got:?}");
        let mut w = shipped();
        w.release = w.release.map(|r| {
            r.replacen(
                "      - name: Upload the tarball\n",
                "      - name: Draft\n        run: gh release create \"$tag\" --draft\n\n      - name: Upload the tarball\n",
                1,
            )
        });
        let got: Vec<String> = judge(&w).into_iter().map(|(_, m)| m).collect();
        assert!(has(&got, "outside gate.yml's publish job"), "{got:?}");
    }

    #[test_id(thw0q07)]
    #[test]
    fn a_publication_outside_the_one_cut_at_a_time_group_is_reported() {
        let got = planted(gate, "&& 'release-cut' ||", "&& github.ref ||");
        assert!(
            has(
                &got,
                "gate.yml's concurrency group admits one cut at a time"
            ),
            "{got:?}"
        );
        let got = planted(
            acc,
            "      - name: Report the verdict\n",
            "      - name: Publish\n        run: gh release edit \"$tag\" --draft=false\n\n      - name: Report the verdict\n",
        );
        assert!(
            has(
                &got,
                "outside the concurrency group that admits one cut at a time"
            ),
            "{got:?}"
        );
    }

    #[test_id(thllmpl)]
    #[test]
    fn a_job_level_env_reading_the_runner_context_is_reported() {
        let got = planted(
            gate,
            "      GH_TOKEN: ${{ secrets.GITHUB_TOKEN }}\n      # A RELEASE TAG",
            "      GH_TOKEN: ${{ secrets.GITHUB_TOKEN }}\n      SPIRA_TOML: ${{ runner.temp }}/ci-config.toml\n      # A RELEASE TAG",
        );
        assert!(
            has(&got, "reads the runner context in its job-level env"),
            "{got:?}"
        );
    }

    #[test_id(tivua06)]
    #[test]
    fn a_published_asset_rebuilt_after_acceptance_is_reported() {
        let got = planted(
            gate,
            "      - name: Publish the release\n",
            "      - name: Rebuild\n        run: bash spira/build-tarball.sh build --name x\n\n      - name: Publish the release\n",
        );
        assert!(
            has(
                &got,
                "the published asset must be the file acceptance tested, never rebuilt or repacked"
            ),
            "{got:?}"
        );
        let got = planted(
            gate,
            "      - name: Publish the release\n",
            "      - name: Repack\n        run: tar -czf x.tar.gz y\n\n      - name: Publish the release\n",
        );
        assert!(has(&got, "never rebuilt or repacked"), "{got:?}");
        let got = planted(
            gate,
            "          name: release-tarball-${{ needs.cut.outputs.version }}\n          path: ${{ runner.temp }}/tested",
            "          name: something-else\n          path: ${{ runner.temp }}/tested",
        );
        assert!(
            has(
                &got,
                "does not take the tested tarball from the run's artifact"
            ),
            "{got:?}"
        );
        let got = planted(
            acc,
            "      - name: Report the verdict\n",
            "      - name: Repack\n        run: tar -czf x.tar.gz y\n\n      - name: Report the verdict\n",
        );
        assert!(has(&got, "builds an archive after acceptance"), "{got:?}");
    }

    #[test_id(tpck01j)]
    #[test]
    fn a_branch_that_can_write_to_the_forge_or_skip_the_cut_is_reported() {
        let got = planted(
            gate,
            "if: ${{ !cancelled() && github.ref == 'refs/heads/main' && needs.release.result == 'success'",
            "if: ${{ !cancelled() && needs.release.result == 'success'",
        );
        assert!(
            has(
                &got,
                "job 'publish' can write a tag, release, draft or note from a ref other than main"
            ),
            "{got:?}"
        );
        let got = planted(
            gate,
            "if: ${{ always() && github.ref == 'refs/heads/main' && needs.cut.outputs.version != ''",
            "if: ${{ always() && needs.cut.outputs.version != ''",
        );
        assert!(
            has(
                &got,
                "job 'retract' can write a tag, release, draft or note from a ref other than main"
            ),
            "{got:?}"
        );
        let got = planted(
            gate,
            "&& inputs.cut == true }}\n    runs-on",
            "&& inputs.cut == true && github.ref == 'refs/heads/main' }}\n    runs-on",
        );
        assert!(
            has(&got, "a dispatched branch cut skips the cut job"),
            "{got:?}"
        );
        let got = planted(
            gate,
            "if: ${{ !cancelled() && needs.release.result == 'success' }}\n    uses: ./.github/workflows/acceptance.yml",
            "if: ${{ !cancelled() && github.ref == 'refs/heads/main' && needs.release.result == 'success' }}\n    uses: ./.github/workflows/acceptance.yml",
        );
        assert!(
            has(&got, "a dispatched branch cut skips the acceptance job"),
            "{got:?}"
        );
        let got = planted(
            gate,
            "if: ${{ !cancelled() && needs.cut.result == 'success' && needs.cut.outputs.version != '' }}\n    uses: ./.github/workflows/release.yml",
            "if: ${{ !cancelled() && github.ref == 'refs/heads/main' && needs.cut.result == 'success' && needs.cut.outputs.version != '' }}\n    uses: ./.github/workflows/release.yml",
        );
        assert!(
            has(&got, "a dispatched branch cut skips the release job"),
            "{got:?}"
        );
        let got = planted(
            gate,
            "        if: ${{ github.ref == 'refs/heads/main' }}\n",
            "",
        );
        assert!(
            has(&got, "the green gate assertion runs on main"),
            "{got:?}"
        );
        let got = planted(
            gate,
            "\"idle\":\"a rehearsal publishes nothing\"",
            "\"done\":\"a rehearsal published\"",
        );
        assert!(has(&got, "job 'rehearse' states done"), "{got:?}");
        let got = planted(acc, "if: always() && inputs.tag != ''", "if: always()");
        assert!(
            has(&got, "only a run by hand on an existing tag writes a note"),
            "{got:?}"
        );
    }
}
