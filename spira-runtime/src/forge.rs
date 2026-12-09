//! The forge over HTTP. Each question is one REST call with a short timeout; a call that fails is
//! `None`, never an empty answer, so a forge that is down cannot look like a repository with
//! nothing open.

use std::fmt;
use std::fs;
use std::io::Read;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Deserialize;
use serde_json::Value;

use crate::api_budget;
use crate::watchers::deploy_verdict::{DeployRun, Run};
use crate::wiki_git::gh_auth_token;

const CALL_TIMEOUT: Duration = Duration::from_secs(5);
const PAGE_SIZE: usize = 100;
const PAGE: &str = "per_page=100";

#[derive(Clone, Default, PartialEq, Eq)]
pub struct Forge {
    pub api: String,
    pub token: String,
    pub gh_config_dir: String,
    pub gh: String,
    pub metrics_endpoint: Option<String>,
    pub fetched: FetchedToken,
}

/// The token `gh auth token` last answered, shared by every clone of a `Forge`. Always equal
/// to another, and prints nothing, so it changes neither `Forge`'s equality nor its `Debug`.
#[derive(Clone, Default)]
pub struct FetchedToken(Arc<Mutex<Option<String>>>);

impl PartialEq for FetchedToken {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for FetchedToken {}

pub const NO_CREDENTIAL: &str = "no forge credential";

impl fmt::Debug for Forge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Forge")
            .field("api", &self.api)
            .field("token", &(!self.token.is_empty()))
            .field("gh_config_dir", &self.gh_config_dir)
            .finish()
    }
}

fn remotes(repo_dir: &Path) -> Vec<(String, String)> {
    let Ok(text) = fs::read_to_string(repo_dir.join(".git/config")) else {
        return vec![];
    };
    let mut remotes: Vec<(String, String)> = vec![];
    let mut current: Option<String> = None;
    for l in text.lines().map(str::trim) {
        if let Some(h) = l.strip_prefix('[') {
            current = h
                .strip_prefix("remote \"")
                .and_then(|r| r.strip_suffix("\"]"))
                .map(str::to_string);
        } else if let (Some(name), Some(url)) = (
            &current,
            l.strip_prefix("url")
                .map(|r| r.trim_start().trim_start_matches('=').trim()),
        ) {
            remotes.push((name.clone(), url.to_string()));
        }
    }
    remotes
}

fn slug_of(url: &str) -> Option<String> {
    let path = url
        .trim_end_matches('/')
        .trim_end_matches(".git")
        .rsplit(['/', ':'])
        .take(2)
        .collect::<Vec<_>>();
    match path[..] {
        [repo, owner] if !repo.is_empty() && !owner.is_empty() => Some(format!("{owner}/{repo}")),
        _ => None,
    }
}

/// The URL of a checkout's forge remote: `origin` when it has one, else the first remote.
pub fn origin_url(repo_dir: &Path) -> Option<String> {
    let remotes = remotes(repo_dir);
    let (_, url) = remotes
        .iter()
        .find(|(n, _)| n == "origin")
        .or(remotes.first())?;
    Some(url.clone())
}

/// The URL of the named remote.
pub fn remote_url(repo_dir: &Path, remote: &str) -> Option<String> {
    remotes(repo_dir)
        .into_iter()
        .find(|(n, _)| n == remote)
        .map(|(_, url)| url)
}

/// `owner/repo` of [`origin_url`], on whatever host it is.
pub fn slug(repo_dir: &Path) -> Option<String> {
    slug_of(&origin_url(repo_dir)?)
}

/// `owner/repo` of a URL, only when it is on github.com.
pub fn github_slug_of(url: &str) -> Option<String> {
    ["github.com", "ssh.github.com"]
        .iter()
        .any(|h| host_of(url).eq_ignore_ascii_case(h))
        .then(|| slug_of(url))
        .flatten()
}

/// `owner/repo` of the named remote, only when that remote is on github.com.
pub fn github_slug(repo_dir: &Path, remote: &str) -> Option<String> {
    github_slug_of(&remote_url(repo_dir, remote)?)
}

fn host_of(url: &str) -> &str {
    let authority = match url.split_once("://") {
        Some((_, rest)) => rest.split('/').next().unwrap_or(""),
        None => url.split(':').next().unwrap_or(""),
    };
    authority
        .rsplit('@')
        .next()
        .unwrap_or("")
        .split(':')
        .next()
        .unwrap_or("")
}

fn text(v: &Value, key: &str) -> String {
    v[key].as_str().unwrap_or("").to_string()
}

pub(crate) fn epoch(stamp: &str) -> Option<u64> {
    let (date, time) = stamp.strip_suffix('Z')?.split_once('T')?;
    let d: Vec<i64> = date.split('-').filter_map(|p| p.parse().ok()).collect();
    let t: Vec<i64> = time.split(':').filter_map(|p| p.parse().ok()).collect();
    let [y, m, day] = d[..] else { return None };
    let [h, mi, s] = t[..] else { return None };
    let y = y - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    u64::try_from(((era * 146_097 + doe - 719_468) * 86_400) + h * 3600 + mi * 60 + s).ok()
}

/// The first run of two or more digits in a runner's name, else the name itself.
fn vmid_of(name: &str) -> String {
    let first = name
        .split(|c: char| !c.is_ascii_digit())
        .find(|run| run.len() >= 2);
    match first {
        Some(d) => d.to_string(),
        None if name.is_empty() => "?".into(),
        None => name.to_string(),
    }
}

/// One GET of the forge's REST API, as `(caller, path)`.
pub(crate) type Get<'a> = dyn Fn(&str, &str) -> Result<Value, String> + 'a;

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

fn read_as<T: serde::de::DeserializeOwned>(get: &Get, path: &str) -> Result<T, String> {
    serde_json::from_value(get("failure_lines", path)?).map_err(|e| format!("{path}: {e}"))
}

fn listed_jobs(get: &Get, slug: &str, run_id: u64) -> Result<Vec<Job>, String> {
    let path = format!("/repos/{slug}/actions/runs/{run_id}/jobs?{PAGE}"); // not a path: GitHub API route or JSON pointer
    let Jobs { total_count, jobs } = read_as(get, &path)?;
    if total_count > jobs.len() as u64 {
        return Err(format!(
            "{path} is cut short at {} of {total_count} rows",
            jobs.len()
        ));
    }
    Ok(jobs)
}

fn annotations_of(get: &Get, slug: &str, job_id: u64) -> Result<Vec<Annotation>, String> {
    let path = format!("/repos/{slug}/check-runs/{job_id}/annotations?{PAGE}"); // not a path: GitHub API route or JSON pointer
    let annotations: Vec<Annotation> = read_as(get, &path)?;
    if annotations.len() >= PAGE_SIZE {
        return Err(format!("{path} fills a page, so it may be cut short"));
    }
    Ok(annotations)
}

fn messages_at(annotations: &[Annotation], level: &str, containing: &str) -> Vec<String> {
    annotations
        .iter()
        .filter(|a| a.annotation_level.as_deref() == Some(level))
        .filter_map(|a| a.message.clone())
        .filter(|m| m.contains(containing))
        .collect()
}

type JobAnnotations = Vec<(u64, Vec<Annotation>)>;

/// The failure lines of the failed jobs, and the annotations read for each job by id.
fn failed_job_lines(
    get: &Get,
    slug: &str,
    jobs: &[Job],
) -> Result<(Vec<String>, JobAnnotations), String> {
    let mut lines = vec![];
    let mut read = vec![];
    for job in jobs
        .iter()
        .filter(|j| j.conclusion.as_deref() == Some("failure"))
    {
        let annotations = annotations_of(get, slug, job.id)?;
        lines.extend(messages_at(&annotations, "failure", ""));
        read.push((job.id, annotations));
    }
    Ok((lines, read))
}

pub(crate) fn failure_lines_from(
    get: &Get,
    slug: &str,
    run_id: u64,
) -> Result<Vec<String>, String> {
    let jobs = listed_jobs(get, slug, run_id)?;
    Ok(failed_job_lines(get, slug, &jobs)?.0)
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

#[derive(Deserialize)]
struct Jobs {
    total_count: u64,
    jobs: Vec<Job>,
}

#[derive(Deserialize)]
struct Job {
    id: u64,
    name: Option<String>,
    conclusion: Option<String>,
}

#[derive(Deserialize)]
struct Annotation {
    annotation_level: Option<String>,
    message: Option<String>,
}

struct Reply {
    status: u16,
    etag: Option<String>,
    rate: Option<api_budget::Rate>,
    body: String,
}

struct Got {
    value: Value,
    outcome: &'static str,
    /// The ETag to keep with `value` for the next call; `None` when the answer carried none or came from the kept body.
    etag: Option<String>,
}

fn refused_credential(r: &Reply) -> bool {
    r.status == 401 || (r.status == 403 && r.body.to_lowercase().contains("bad credentials"))
}

/// Sends with the credential; a refusal for the credential forgets it and, when a fresh one
/// differs, sends once more and returns that reply.
fn authorized(
    mut credential: impl FnMut() -> Result<String, String>,
    mut forget: impl FnMut(&str),
    mut send: impl FnMut(&str) -> Result<Reply, String>,
) -> Result<Reply, String> {
    let token = credential()?;
    let first = send(&token)?;
    if !refused_credential(&first) {
        return Ok(first);
    }
    forget(&token);
    let fresh = credential()?;
    if fresh == token {
        return Ok(first);
    }
    send(&fresh)
}

fn rate_of(r: &ureq::Response) -> Option<api_budget::Rate> {
    let num = |h: &str| r.header(h).and_then(|v| v.trim().parse::<u64>().ok());
    Some(api_budget::Rate {
        limit: num("x-ratelimit-limit")?,
        remaining: num("x-ratelimit-remaining")?,
        reset: num("x-ratelimit-reset")?,
    })
}

/// The decisions of one conditional GET, with the transport passed in. The outcome is returned,
/// never counted, so a test reads it from the return value.
fn conditional_get(
    api: &str,
    url: &str,
    path: &str,
    caller: &str,
    now: u64,
    kept: Option<(String, Value)>,
    send: impl FnOnce(Option<&str>) -> Result<Reply, String>,
) -> Result<Got, (String, &'static str)> {
    if let Some(reset) = api_budget::exhausted_until(api, now) {
        let why = format!(
            "the GitHub API budget is spent until {} (epoch {reset}); {caller} made no request",
            api_budget::clock_of(reset)
        );
        if api_budget::first_report_of(api, reset) {
            eprintln!("spira-runtime: {why}");
        }
        return Err((why, api_budget::REFUSED));
    }
    let failed = |why: String| (why, api_budget::FAILED);
    let reply = send(kept.as_ref().map(|(tag, _)| tag.as_str())).map_err(failed)?;
    if let Some(rate) = reply.rate {
        api_budget::note_rate(api, rate);
    }
    if reply.status >= 400 {
        return Err(failed(format!("{url}: status code {}", reply.status)));
    }
    if let (304, Some((_, body))) = (reply.status, kept) {
        return Ok(Got {
            value: body,
            outcome: api_budget::CACHED,
            etag: None,
        });
    }
    let value = serde_json::from_str(&reply.body).map_err(|e| failed(format!("{path}: {e}")))?;
    Ok(Got {
        value,
        outcome: api_budget::FRESH,
        etag: reply.etag,
    })
}

impl Forge {
    /// A static token when one is set, else the one `gh auth token` answered, fetched once and
    /// kept until a request is refused for it (`forget_credential`). Never logged.
    pub fn credential(&self) -> Result<String, String> {
        self.credential_or_fetch(|| {
            let (code, out) = gh_auth_token(
                if self.gh.is_empty() { "gh" } else { &self.gh },
                &self.gh_config_dir,
                CALL_TIMEOUT,
            )
            .map_err(|e| format!("{NO_CREDENTIAL}: gh: {e}"))?;
            let token = String::from_utf8_lossy(&out).trim().to_string();
            if code == Some(0) && !token.is_empty() {
                Ok(token)
            } else {
                Err(format!(
                    "{NO_CREDENTIAL}: SPIRA_BROKER_GH_TOKEN is empty and gh has no login"
                ))
            }
        })
    }

    fn credential_or_fetch(
        &self,
        fetch: impl FnOnce() -> Result<String, String>,
    ) -> Result<String, String> {
        if !self.token.is_empty() {
            return Ok(self.token.clone());
        }
        // Held across the fetch so threads that miss together run `gh` once.
        let mut kept = self.fetched.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(token) = kept.as_ref() {
            return Ok(token.clone());
        }
        let token = fetch()?;
        *kept = Some(token.clone());
        Ok(token)
    }

    /// Drops the fetched token if it is still `refused`, so threads refused together fetch once.
    pub fn forget_credential(&self, refused: &str) {
        let mut kept = self.fetched.0.lock().unwrap_or_else(|e| e.into_inner());
        if kept.as_deref() == Some(refused) {
            *kept = None;
        }
    }

    /// One GET, conditional on the ETag of the last answer for the same URL: a 304 returns that
    /// answer and is not charged against the budget. A spent budget is reported once per reset
    /// and no request is made until it passes.
    pub(crate) fn try_get(&self, caller: &str, path: &str) -> Result<Value, String> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let url = format!("{}{path}", self.api.trim_end_matches('/'));
        let kept = api_budget::etag(&url).zip(api_budget::body_for(&url));
        let send_with = |tag: Option<&str>, token: &str| {
            let mut req = ureq::AgentBuilder::new()
                .timeout(CALL_TIMEOUT)
                .build()
                .get(&url)
                .set("Accept", "application/vnd.github+json")
                .set("User-Agent", "spira-runtime")
                .set("Authorization", &format!("Bearer {token}"));
            if let Some(tag) = tag {
                req = req.set("If-None-Match", tag);
            }
            match req.call() {
                Ok(r) => {
                    let (status, etag, rate) = (
                        r.status(),
                        r.header("ETag").map(str::to_string),
                        rate_of(&r),
                    );
                    let mut body = String::new();
                    r.into_reader()
                        .take(16 << 20)
                        .read_to_string(&mut body)
                        .map_err(|e| e.to_string())?;
                    Ok(Reply {
                        status,
                        etag,
                        rate,
                        body,
                    })
                }
                Err(ureq::Error::Status(status, r)) => {
                    let rate = rate_of(&r);
                    let mut body = String::new();
                    let _ = r.into_reader().take(16 << 20).read_to_string(&mut body);
                    Ok(Reply {
                        status,
                        etag: None,
                        rate,
                        body,
                    })
                }
                Err(e) => Err(e.to_string()),
            }
        };
        let send = |tag: Option<&str>| {
            authorized(
                || self.credential(),
                |refused| self.forget_credential(refused),
                |token| send_with(tag, token),
            )
        };
        match conditional_get(&self.api, &url, path, caller, now, kept, send) {
            Ok(got) => {
                api_budget::count(caller, got.outcome);
                if let Some(tag) = got.etag {
                    api_budget::keep(&url, tag, got.value.clone());
                }
                Ok(got.value)
            }
            Err((why, outcome)) => {
                api_budget::count(caller, outcome);
                Err(why)
            }
        }
    }

    /// Pushes what this process has spent since the last flush.
    pub fn report_spend(&self) {
        api_budget::flush(self.metrics_endpoint.as_deref());
    }

    /// What the deploy workflow's listing says of a commit; an `Err` is a call that did not answer.
    pub fn deploy_run(&self, slug: &str, sha: &str) -> Result<DeployRun, String> {
        deploy_run_from(&|caller, path| self.try_get(caller, path), slug, sha)
    }

    /// The newest completed daily acceptance run on `main`; an `Err` is a call that did not answer.
    pub fn acceptance_run(&self, slug: &str) -> Result<DeployRun, String> {
        acceptance_run_from(&|caller, path| self.try_get(caller, path), slug)
    }

    /// The messages of the `failure` annotations on a run's failed jobs, in order. A listing that
    /// may be cut short is an error: it cannot say what failed.
    pub fn failure_lines(&self, slug: &str, run_id: u64) -> Result<Vec<String>, String> {
        failure_lines_from(&|caller, path| self.try_get(caller, path), slug, run_id)
    }

    /// One `STRANDED run=<id> job="<name>" label=<labels> queued=<n>s runner=<name> vmid=<id>` line per
    /// queued job older than `min_age` whose per-run label no online runner carries, in a run with
    /// no job in progress; the lines `forge stranded-runners` prints. A listing that fails or is cut
    /// short of its `total_count` is an error: it cannot tell.
    pub fn stranded_runners(
        &self,
        slug: &str,
        now: u64,
        min_age: u64,
    ) -> Result<Vec<String>, String> {
        let running = |job_state: &str| {
            !["queued", "waiting", "pending", "requested", "completed"].contains(&job_state)
        };
        const GENERIC: [&str; 9] = [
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
        let listing = |path: String, rows: &str, whole: bool| -> Result<Vec<Value>, String> {
            let v = self.try_get("stranded_runners", &path)?;
            let list = v[rows]
                .as_array()
                .cloned()
                .ok_or_else(|| format!("{path} has no {rows}"))?;
            match v["total_count"].as_u64() {
                Some(n) if whole && n > list.len() as u64 => {
                    Err(format!("{path} is cut short at {} of {n} rows", list.len()))
                }
                _ => Ok(list),
            }
        };
        let runs = listing(
            format!("/repos/{slug}/actions/runs?per_page=50"),
            "workflow_runs",
            false,
        )?; // not a path: GitHub API route or JSON pointer
        let ids: Vec<String> = runs
            .iter()
            .filter(|r| r["status"] != "completed")
            .filter_map(|r| r.get("id").map(|i| i.to_string()))
            .collect();
        if ids.is_empty() {
            return Ok(vec![]);
        }
        let owner = slug.split('/').next().unwrap_or(slug);
        let mut runners = listing(
            format!("/repos/{slug}/actions/runners?per_page=100"),
            "runners",
            true,
        )?; // not a path: GitHub API route or JSON pointer
        runners.extend(listing(
            format!("/orgs/{owner}/actions/runners?per_page=100"),
            "runners",
            true,
        )?); // not a path: GitHub API route or JSON pointer
        let mut lines = vec![];
        for id in ids {
            let jobs = listing(
                format!("/repos/{slug}/actions/runs/{id}/jobs?per_page=100"),
                "jobs",
                true,
            )?; // not a path: GitHub API route or JSON pointer
            if jobs
                .iter()
                .any(|j| running(j["status"].as_str().unwrap_or_default()))
            {
                continue;
            }
            for j in jobs {
                if j["status"] != "queued" {
                    continue;
                }
                let created = epoch(j["created_at"].as_str().unwrap_or("")).unwrap_or(0);
                let age = now.saturating_sub(created);
                if created == 0 || age < min_age {
                    continue;
                }
                let labels: Vec<String> = j["labels"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|l| l.as_str().map(str::to_string))
                            .filter(|l| !GENERIC.contains(&l.to_lowercase().as_str()))
                            .collect()
                    })
                    .unwrap_or_default();
                if labels.is_empty() {
                    continue;
                }
                let carrying: Vec<&Value> = runners
                    .iter()
                    .filter(|r| {
                        r["labels"].as_array().is_some_and(|ls| {
                            ls.iter().any(|l| {
                                l["name"]
                                    .as_str()
                                    .is_some_and(|n| labels.iter().any(|x| x == n))
                            })
                        })
                    })
                    .collect();
                if carrying.iter().any(|r| r["status"] == "online") {
                    continue;
                }
                let (runner, vmid) =
                    carrying
                        .first()
                        .map_or(("none".to_string(), "?".to_string()), |r| {
                            let name = text(r, "name");
                            let vmid = vmid_of(&name);
                            (name, vmid)
                        });
                lines.push(format!("STRANDED run={id} job=\"{}\" label={} queued={age}s runner={runner} vmid={vmid}", text(&j, "name"), labels.join(",")));
            }
        }
        Ok(lines)
    }
}

