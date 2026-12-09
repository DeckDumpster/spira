use super::{DeployRun, Run};
use crate::forge::{
    annotations_of, epoch, failed_job_lines, listed_jobs, messages_at, text, Get, PAGE,
};

pub(crate) fn deploy_run_from(get: &Get, slug: &str, sha: &str) -> Result<DeployRun, String> {
    let path = format!("/repos/{slug}/actions/workflows/deploy.yml/runs?head_sha={sha}&{PAGE}"); // not a path: GitHub API route or JSON pointer
    let runs = match get("deploy_run", &path) {
        Err(why) if why.ends_with(": status code 404") => return Ok(DeployRun::NoWorkflow),
        other => other?,
    };
    let listed = runs["workflow_runs"]
        .as_array()
        .ok_or_else(|| format!("{path} has no workflow_runs"))?;
    let Some(r) = listed.iter().find(|r| r["status"] == "completed") else {
        return Ok(DeployRun::NotYet);
    };
    let at = |key: &str| r[key].as_str().and_then(epoch);
    let secs = at("updated_at")
        .zip(at("created_at"))
        .map_or(0, |(u, c)| u.saturating_sub(c));
    let id = r["id"]
        .as_u64()
        .ok_or_else(|| format!("{path} lists a run with no id"))?;
    Ok(DeployRun::Completed(Run {
        conclusion: r["conclusion"].as_str().unwrap_or("unknown").to_string(),
        secs,
        url: text(r, "html_url"),
        id,
        ..Run::default()
    }))
}

const ACCEPTANCE_RUNS: &str =
    "actions/workflows/acceptance-daily.yml/runs?branch=main&status=completed&per_page=1"; // not a path: GitHub API route or JSON pointer

/// The newest completed run of the daily acceptance workflow on `main`.
pub(crate) fn acceptance_run_from(get: &Get, slug: &str) -> Result<DeployRun, String> {
    let path = format!("/repos/{slug}/{ACCEPTANCE_RUNS}"); // not a path: GitHub API route or JSON pointer
    let runs = match get("acceptance_run", &path) {
        Err(why) if why.ends_with(": status code 404") => return Ok(DeployRun::NoWorkflow),
        other => other?,
    };
    let listed = runs["workflow_runs"]
        .as_array()
        .ok_or_else(|| format!("{path} has no workflow_runs"))?;
    let Some(r) = listed.first() else {
        return Ok(DeployRun::NotYet);
    };
    let at = |key: &str| r[key].as_str().and_then(epoch);
    let secs = at("updated_at")
        .zip(at("created_at"))
        .map_or(0, |(u, c)| u.saturating_sub(c));
    let id = r["id"]
        .as_u64()
        .ok_or_else(|| format!("{path} lists a run with no id"))?;
    Ok(DeployRun::Completed(Run {
        conclusion: r["conclusion"].as_str().unwrap_or("unknown").to_string(),
        secs,
        url: text(r, "html_url"),
        id,
        sha: text(r, "head_sha"),
        ..Run::default()
    }))
}

/// What ephemeral-ci's `scripts/teardown.sh` warns when the runner's instance was reclaimed.
const SPOT_RECLAIM: &str = "was reclaimed by EC2 spot";

/// `failure_lines_from`, with a spot reclaim warned on the `teardown` job put first: a lost runner leaves only an exit-143 line.
pub(crate) fn acceptance_failure_lines_from(
    get: &Get,
    slug: &str,
    run_id: u64,
) -> Result<Vec<String>, String> {
    let jobs = listed_jobs(get, slug, run_id)?;
    let (failed, read) = failed_job_lines(get, slug, &jobs)?;
    let Some(teardown) = jobs.iter().find(|j| j.name.as_deref() == Some("teardown")) else {
        return Ok(failed);
    };
    let fetched;
    let annotations = match read.iter().find(|(id, _)| *id == teardown.id) {
        Some((_, read)) => read,
        None => match annotations_of(get, slug, teardown.id) {
            Ok(got) => {
                fetched = got;
                &fetched
            }
            Err(_) => return Ok(failed),
        },
    };
    let mut lines = messages_at(annotations, "warning", SPOT_RECLAIM);
    lines.extend(failed);
    Ok(lines)
}
