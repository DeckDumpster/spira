//! `intake.gh`'s row: the decision is the `intake-gh` decider's, called on the decider contract.
//! Here are the observe, which reads GitHub, the page cache, git config and the registry for it,
//! and the runners that file, note, close, mail and publish what it asks for.

use std::collections::BTreeMap;

use decider::Decider;
pub use deciders::intake_gh::*;
use crate::Host;
use gh_intake::logic as gh;
use gh_intake::ports::ExistingIssues as Registered;
use runtime::event::*;
use serde::{Deserialize, Serialize};
use task_kernel::decide::{Decides, Wiring};

/// The decider on its own stream, with the store reads it declares made by the scheduler.
pub fn registration(pinned: BTreeMap<String, String>) -> Registration {
    let decide = Decide::default();
    let asks = decide.declares().to_vec();
    let wiring = Wiring {
        stream: STREAM,
        wake: TICK,
        state: STATE,
        heard: "intake.gh.heard",
        source: None,
    };
    Registration::new(NAME, Decides::new(decide, Config(pinned), wiring))
        .with_facts(&asks)
        .with_rows(runtime::row_codec!(STREAM, STATE, ROW_PARTS))
}

pub fn boot() -> (&'static str, &'static str, EventKind) {
    ("intake.gh/boot", STREAM, EventKind::new(TICK, ""))
}

const CALL_TIMEOUT_S: u64 = 5;

const ROW_PARTS: &[runtime::rows::Part] = &[
    runtime::rows::Part::Map { name: "seen", drop: &[] },
    runtime::rows::Part::Map { name: "filing", drop: &[] },
    runtime::rows::Part::Map { name: "digested", drop: &[] },
    runtime::rows::Part::Map { name: "refused", drop: &[] },
    runtime::rows::Part::Field("last_ok_hour"),
    runtime::rows::Part::Field("watch"),
    runtime::rows::Part::Map { name: "open", drop: &[] },
    runtime::rows::Part::Map { name: "untrusted", drop: &[] },
    runtime::rows::Part::Map { name: "warned", drop: &[] },
    runtime::rows::Part::Field("look_at"),
    runtime::rows::Part::Field("asking"),
];

// ── runners ─────────────────────────────────────────────────────────────────────────────────

fn parse<T: serde::de::DeserializeOwned>(input: &str) -> Result<Pinned<T>, String> {
    serde_json::from_str(input).map_err(|e| format!("{NAME}: unreadable input: {e}"))
}

fn get<'a>(cfg: &'a BTreeMap<String, String>, k: &str) -> &'a str {
    cfg.get(k).map(String::as_str).unwrap_or("")
}

fn bd() -> Result<gh_intake::real::RealBd, String> {
    Ok(gh_intake::real::RealBd::default())
}

fn mail(cfg: &BTreeMap<String, String>) -> gh_intake::real::RealMail {
    gh_intake::real::RealMail::new(
        Some(get(cfg, "SPIRA_MAIL_BIN").to_string()).filter(|m| !m.is_empty()),
    )
}

fn explicit_target(
    repo: &dyn gh_intake::ports::Repo,
    cfg: &BTreeMap<String, String>,
) -> Option<Target> {
    let slug = Some(get(cfg, "SPIRA_GH_INTAKE_REPO")).filter(|s| !s.is_empty())?;
    let bead_repo = get(cfg, "SPIRA_GH_INTAKE_BEAD_REPO").to_string();
    // The registry resolves an empty name to the home repository, so it is never asked.
    let root_ok = !bead_repo.is_empty() && repo.root_with_git(&bead_repo).is_some();
    Some(Target {
        slug: slug.into(),
        root_ok,
        bead_repo,
        existing_issues: None,
    })
}

/// The targets: the explicit one, then each registered repo with a forge remote. The choice is
/// read only for a slug with no carried `seen`, so no choice can fail a pass over read slugs.
fn probe_targets(
    repo: &dyn gh_intake::ports::Repo,
    cfg: &BTreeMap<String, String>,
    seen: &mut BTreeMap<String, Vec<u64>>,
) -> Result<Vec<Target>, String> {
    let mut targets: Vec<Target> = explicit_target(repo, cfg).into_iter().collect();
    for name in repo.all_names() {
        if let Some(slug) = repo.forge_slug(&name) {
            if !targets.iter().any(|t| t.slug.eq_ignore_ascii_case(&slug)) {
                targets.push(Target {
                    slug,
                    bead_repo: name,
                    root_ok: true,
                    existing_issues: None,
                });
            }
        }
    }
    for t in targets
        .iter_mut()
        .filter(|t| t.root_ok && !seen.contains_key(&t.slug))
    {
        t.existing_issues = repo.existing_issues(&t.bead_repo)?.map(|choice| match choice {
            Registered::File => ExistingIssues::File,
            Registered::FromNow => ExistingIssues::FromNow,
        });
    }
    file_first_reads(&targets, seen);
    Ok(targets)
}

/// A first read that files the backlog asks what any read of new issues asks, so the probe is
/// handed the empty set `decide` will carry for it.
fn file_first_reads(targets: &[Target], seen: &mut BTreeMap<String, Vec<u64>>) {
    for t in targets
        .iter()
        .filter(|t| t.existing_issues == Some(ExistingIssues::File))
    {
        seen.entry(t.slug.clone()).or_default();
    }
}

/// Whether a git config of `root` pulls in another file, whose moves the held key does not see.
fn includes_other_config(root: &std::path::Path) -> bool {
    let Some((gitdir, common)) = spira_config::git_refs::git_dirs(root) else {
        return true;
    };
    [common.join("config"), gitdir.join("config.worktree")]
        .iter()
        .filter_map(|f| std::fs::read_to_string(f).ok())
        .any(|text| {
            text.lines()
                .map(str::trim)
                .any(|l| l.to_ascii_lowercase().starts_with("[include"))
        })
}

/// A repository's forge slug, read again only when its git config files move.
struct HeldSlugs<'a> {
    run: &'a std::path::Path,
    inner: gh_intake::real::RealRepo,
    stamp: &'a dyn Fn(&[std::path::PathBuf]) -> String,
}

impl gh_intake::ports::Repo for HeldSlugs<'_> {
    fn root_with_git(&self, name: &str) -> Option<String> {
        self.inner.root_with_git(name)
    }

    fn forge_slug(&self, name: &str) -> Option<String> {
        let root = self.inner.root_with_git(name)?;
        let root = std::path::Path::new(&root);
        let key = (self.stamp)(&match spira_config::git_refs::git_dirs(root) {
            Some((gitdir, common)) => vec![common.join("config"), gitdir.join("config.worktree")],
            None => vec![root.join(".git")],
        });
        if includes_other_config(root) {
            return self.inner.forge_slug(name);
        }
        spira_config::git_refs::held(
            self.run,
            &format!("{NAME} forge slug of {}", root.display()),
            &key,
            || Ok(self.inner.forge_slug(name)),
        )
        .unwrap_or(None)
    }

    fn all_names(&self) -> Vec<String> {
        self.inner.all_names()
    }

    fn existing_issues(&self, name: &str) -> Result<Option<Registered>, String> {
        self.inner.existing_issues(name)
    }
}

/// What `intake.gh.observe` reads through: the run directory and store, the repositories under
/// the home, GitHub, and the clock.
pub struct ObservePorts<'a> {
    pub run: &'a std::path::Path,
    /// The home checkout and the registry of repositories under it, read once the world is not
    /// halted.
    pub repos: &'a dyn Fn() -> Result<(std::path::PathBuf, spira_config::repos::Registry), String>,
    /// A key that changes when any of the files does.
    pub stamp: &'a dyn Fn(&[std::path::PathBuf]) -> String,
    pub http: &'a dyn gh_intake::ports::Http,
    /// One GitHub API answer, counted under the caller.
    pub tally: fn(&str, Option<u16>),
    /// Epoch seconds.
    pub now_secs: &'a dyn Fn() -> u64,
}

/// `intake.gh.observe`: the targets, the store's refs, every open issue page and, for each
/// issue not yet handled, GitHub's trust answer.
pub fn observe(p: &ObservePorts, input: &str) -> Result<String, String> {
    let mut input: ObserveIn =
        serde_json::from_str(input).map_err(|e| format!("{NAME}: unreadable input: {e}"))?;
    let cfg = &input.cfg.clone();
    let now = (p.now_secs)();
    let halted = p.run.join("world.halted").exists();
    let empty = Snapshot {
        halted,
        targets: vec![],
        store: vec![],
        now,
        pages: BTreeMap::new(),
        accept: vec![],
        contributor_hidden: vec![],
        reopens: vec![],
        closed: vec![],
        offline: false,
    };
    if halted {
        return serde_json::to_string(&empty).map_err(|e| e.to_string());
    }
    let (home, registry) = (p.repos)()?;
    let repo = HeldSlugs {
        stamp: p.stamp,
        run: p.run,
        inner: gh_intake::real::RealRepo::over(home.to_string_lossy().into_owned(), registry),
    };
    let targets = probe_targets(&repo, cfg, &mut input.seen)?;
    if targets.is_empty() {
        return serde_json::to_string(&empty).map_err(|e| e.to_string());
    }
    let api = Some(get(cfg, "SPIRA_GH_INTAKE_API"))
        .filter(|a| !a.is_empty())
        .unwrap_or(gh::GITHUB_API)
        .to_string();
    let http = Counted {
        inner: p.http,
        caller: NAME,
        tally: p.tally,
    };
    let held = DiskPages(p.run.join(PAGES_DIR));
    let by_ref = |r: &str| {
        Ok(input
            .refs
            .iter()
            .filter(|k| k.ext_ref == r)
            .map(|k| gh_intake::store::KnownRef {
                id: k.id.clone(),
                ext_ref: k.ext_ref.clone(),
                labels: k.labels.clone(),
            })
            .collect())
    };
    let probed = probe(
        &targets,
        &http,
        &held,
        &api,
        &input,
        now,
        p.now_secs,
        &by_ref,
    )?;
    serde_json::to_string(&probed.snapshot(halted, targets, now, input.offline))
        .map_err(|e| e.to_string())
}

/// Where the last 200 answer of each open-issue page is kept, beside the run state, so a restart
/// sends the validators it held.
const PAGES_DIR: &str = "intake-gh-pages";

/// One page's last 200: a file named for its URL, holding the validator and the body together.
struct DiskPages(std::path::PathBuf);

#[derive(Serialize, Deserialize)]
struct HeldPage {
    url: String,
    etag: String,
    body: String,
}

impl DiskPages {
    fn file(&self, url: &str) -> std::path::PathBuf {
        self.0.join(format!("{:016x}.json", fnv1a(url)))
    }
}

impl gh_intake::ports::PageHold for DiskPages {
    fn held(&self, url: &str) -> Option<(String, Vec<u8>)> {
        let page: HeldPage = serde_json::from_slice(&std::fs::read(self.file(url)).ok()?).ok()?;
        (page.url == url && !page.etag.is_empty()).then(|| (page.etag, page.body.into_bytes()))
    }

    fn keep(&self, url: &str, etag: &str, body: &[u8]) {
        let Ok(body) = String::from_utf8(body.to_vec()) else {
            return self.drop_page(url);
        };
        let file = self.file(url);
        let tmp = file.with_extension("tmp");
        let page = HeldPage {
            url: url.into(),
            etag: etag.into(),
            body,
        };
        let written = std::fs::create_dir_all(&self.0)
            .and_then(|()| std::fs::write(&tmp, serde_json::to_vec(&page).unwrap_or_default()))
            .and_then(|()| std::fs::rename(&tmp, &file));
        if let Err(e) = written {
            eprintln!("{NAME}: page validator for {url} not kept: {e}");
            self.drop_page(url);
        }
    }

    fn drop_page(&self, url: &str) {
        let _ = std::fs::remove_file(self.file(url));
    }
}

/// Counts every answer `inner` gives on `spira_gh_api_calls` under `caller`.
struct Counted<'a> {
    inner: &'a dyn gh_intake::ports::Http,
    caller: &'a str,
    tally: fn(&str, Option<u16>),
}

impl Counted<'_> {
    fn tally(&self, status: Option<u16>) {
        (self.tally)(self.caller, status);
    }
}

impl gh_intake::ports::Http for Counted<'_> {
    fn get(&self, url: &str, timeout_secs: u64) -> Result<(u16, Vec<u8>), String> {
        let got = self.inner.get(url, timeout_secs);
        self.tally(got.as_ref().ok().map(|(status, _)| *status));
        got
    }

    fn get_validated(
        &self,
        url: &str,
        timeout_secs: u64,
        etag: Option<&str>,
    ) -> Result<gh_intake::ports::Answer, String> {
        let got = self.inner.get_validated(url, timeout_secs, etag);
        self.tally(got.as_ref().ok().map(|a| a.status));
        got
    }
}

/// What the probe adds to the snapshot beyond the targets.
#[derive(Default)]
struct Probed {
    pages: BTreeMap<String, Pages>,
    store: Vec<KnownRef>,
    accept: Vec<Accept>,
    hidden: Vec<(String, String, bool)>,
    reopens: Vec<Reopened>,
    closed: Vec<Closed>,
}

impl Probed {
    fn snapshot(self, halted: bool, targets: Vec<Target>, now: u64, offline: bool) -> Snapshot {
        Snapshot {
            halted,
            targets,
            store: self.store,
            now,
            pages: self.pages,
            accept: self.accept,
            contributor_hidden: self.hidden,
            reopens: self.reopens,
            closed: self.closed,
            offline,
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn probe(
    targets: &[Target],
    http: &dyn gh_intake::ports::Http,
    held: &dyn gh_intake::ports::PageHold,
    api: &str,
    input: &ObserveIn,
    now: u64,
    clock: &dyn Fn() -> u64,
    by_ref: &dyn Fn(&str) -> Result<Vec<gh_intake::store::KnownRef>, String>,
) -> Result<Probed, String> {
    let mut out = Probed::default();
    let mut lookups = Lookups::new(clock);
    for t in targets {
        let pages_http: &dyn gh_intake::ports::Http = if input.offline { &HeldOnly } else { http };
        match gh::fetch_open_issues_held(pages_http, api, &t.slug, held) {
            Err(gh::Fetch::RateLimited) => {
                let reset = gh::rate_limit_reset(http, api).unwrap_or(0).max(0) as u64;
                out.pages
                    .insert(t.slug.clone(), Pages::RateLimited { reset });
                break;
            }
            Err(gh::Fetch::Error(_)) if input.offline => {}
            Err(gh::Fetch::Error(err)) => {
                out.pages.insert(t.slug.clone(), Pages::Error(err));
            }
            Ok(issues) => {
                if let Some(carried) = input.open.get(&t.slug).filter(|_| !input.offline) {
                    out.closed.extend(closed_answers(
                        http,
                        api,
                        &t.slug,
                        carried,
                        &issues,
                        now,
                        &mut lookups,
                    ));
                }
                let read = read_slug(http, api, &t.slug, issues, input, by_ref)?;
                out.store.extend(read.store);
                out.accept.extend(read.accept);
                out.hidden.extend(read.contributor_hidden);
                out.reopens.extend(read.reopens);
                out.pages.insert(t.slug.clone(), Pages::Issues(read.issues));
            }
        }
    }
    Ok(out)
}

/// A GitHub that is not asked: a conditional read is answered 304, so the page held beside its
/// validator stands, and any other read fails.
struct HeldOnly;

impl gh_intake::ports::Http for HeldOnly {
    fn get(&self, url: &str, _: u64) -> Result<(u16, Vec<u8>), String> {
        Err(format!("{url}: not asked, the store woke this run"))
    }

    fn get_validated(
        &self,
        url: &str,
        timeout_secs: u64,
        etag: Option<&str>,
    ) -> Result<gh_intake::ports::Answer, String> {
        match etag {
            Some(_) => Ok(gh_intake::ports::Answer {
                status: 304,
                body: vec![],
                etag: None,
            }),
            None => self
                .get(url, timeout_secs)
                .map(|(status, body)| gh_intake::ports::Answer {
                    status,
                    body,
                    etag: None,
                }),
        }
    }
}

/// How many departed issues one probe may still ask about: a count, and a time from the first.
struct Lookups<'a> {
    left: usize,
    until: Option<u64>,
    clock: &'a dyn Fn() -> u64,
}

impl<'a> Lookups<'a> {
    fn new(clock: &'a dyn Fn() -> u64) -> Lookups<'a> {
        Lookups {
            left: CLOSED_LOOKUPS,
            until: None,
            clock,
        }
    }

    fn take(&mut self) -> bool {
        let now = (self.clock)();
        let until = *self.until.get_or_insert(now + CLOSED_LOOKUP_SECS);
        if self.left == 0 || now >= until {
            return false;
        }
        self.left -= 1;
        true
    }
}

/// What GitHub says of each number in `carried` that `issues` lacks, as far as `lookups` goes.
/// One still open, or one GitHub would not answer for, is left out.
fn closed_answers(
    http: &dyn gh_intake::ports::Http,
    api: &str,
    slug: &str,
    carried: &[u64],
    issues: &[gh_intake::model::GhIssue],
    now: u64,
    lookups: &mut Lookups,
) -> Vec<Closed> {
    let mut left: Vec<u64> = carried
        .iter()
        .copied()
        .filter(|n| !issues.iter().any(|i| i.number == *n))
        .collect();
    // The start moves with the clock, so numbers that never answer cannot hold every lookup.
    let start = (now / 60) as usize % left.len().max(1);
    left.rotate_left(start);
    let mut out = vec![];
    for number in left {
        if !lookups.take() {
            break;
        }
        match closed_answer(http, api, slug, number) {
            Ok(answer) => out.extend(answer),
            Err(e) => eprintln!("{NAME}: {slug}#{number} is left for a later tick: {e}"),
        }
    }
    out
}

/// `Ok(None)` is an issue still open.
fn closed_answer(
    http: &dyn gh_intake::ports::Http,
    api: &str,
    slug: &str,
    number: u64,
) -> Result<Option<Closed>, String> {
    let answer = Closed {
        slug: slug.to_string(),
        number,
        ..Closed::default()
    };
    let gone = || {
        Ok(Some(Closed {
            gone: true,
            ..answer.clone()
        }))
    };
    let (status, body) = http.get(
        &format!("{api}/repos/{slug}/issues/{number}"),
        CALL_TIMEOUT_S,
    )?;
    match status {
        200 => {}
        404 | 410 => return gone(),
        _ => return Err(format!("issue: HTTP {status}")),
    }
    let issue: serde_json::Value =
        serde_json::from_slice(&body).map_err(|e| format!("issue: not JSON: {e}"))?;
    // A transfer can answer as a redirect the client follows to the issue's new number.
    if issue["number"].as_u64().is_some_and(|n| n != number) {
        return gone();
    }
    if issue["state"] != "closed" {
        return Ok(None);
    }
    let commit = gh::closer_of(http, api, slug, number)?;
    let pr = if commit.is_empty() {
        None
    } else {
        merging_pr(http, api, slug, &commit)?
    };
    let reason = issue["state_reason"].as_str().unwrap_or("").to_string();
    let at = issue["closed_at"]
        .as_str()
        .and_then(gh_intake::model::epoch)
        .ok_or("issue: no readable closed_at")?;
    Ok(Some(Closed {
        reason,
        commit,
        pr,
        at,
        ..answer
    }))
}

/// The pull request whose merge made `commit`. A 404 or 422 is a commit this repository does not
/// hold (another repository's closed the issue), which no later tick would answer differently.
fn merging_pr(
    http: &dyn gh_intake::ports::Http,
    api: &str,
    slug: &str,
    commit: &str,
) -> Result<Option<u64>, String> {
    let (status, body) = http.get(
        &format!("{api}/repos/{slug}/commits/{commit}/pulls"),
        CALL_TIMEOUT_S,
    )?;
    match status {
        200 => {}
        404 | 422 => return Ok(None),
        _ => return Err(format!("commit pulls: HTTP {status}")),
    }
    let pulls: Vec<serde_json::Value> =
        serde_json::from_slice(&body).map_err(|e| format!("commit pulls: no list: {e}"))?;
    Ok(pulls
        .iter()
        .find(|p| p["merge_commit_sha"] == commit)
        .and_then(|p| p["number"].as_u64()))
}

/// What the probe adds to the snapshot for one slug's open issues.
struct SlugRead {
    issues: Vec<GhIssue>,
    store: Vec<KnownRef>,
    accept: Vec<Accept>,
    contributor_hidden: Vec<(String, String, bool)>,
    reopens: Vec<Reopened>,
}

fn read_slug(
    http: &dyn gh_intake::ports::Http,
    api: &str,
    slug: &str,
    issues: Vec<gh_intake::model::GhIssue>,
    input: &ObserveIn,
    by_ref: &dyn Fn(&str) -> Result<Vec<gh_intake::store::KnownRef>, String>,
) -> Result<SlugRead, String> {
    let (seen, untrusted) = (input.seen.get(slug), input.untrusted.get(slug));
    let store = known_for(slug, &issues, seen, untrusted, by_ref)?;
    let reopens = reopen_answers(http, api, slug, &issues, &input.settled)?;
    let (accept, contributor_hidden) = if input.offline {
        (vec![], vec![])
    } else {
        trust_answers(http, api, slug, &issues, seen, untrusted)
    };
    let issues = issues
        .into_iter()
        .map(|i| GhIssue {
            number: i.number,
            title: i.title,
            body: i.body,
            author: i.login,
            is_pr: false,
            reopened: i.reopened,
        })
        .collect();
    Ok(SlugRead {
        issues,
        store,
        accept,
        contributor_hidden,
        reopens,
    })
}

/// A seen issue recorded as untrusted that now carries the accept label.
fn accept_asked(i: &gh_intake::model::GhIssue, untrusted: Option<&Vec<u64>>) -> bool {
    untrusted.is_some_and(|u| u.contains(&i.number))
        && gh_intake::model::has_accept_label(&i.labels)
}

/// The store's beads for the refs `decide` will ask about: one point lookup per work and
/// untrusted ref of each open issue not yet handled, reopened, or recorded as untrusted and now
/// labelled. With no `untrusted` set, each other seen issue is asked for its untrusted record, and
/// for its work ref only if it has one. A slug with no carried set baselines and asks nothing.
pub fn known_for(
    slug: &str,
    issues: &[gh_intake::model::GhIssue],
    seen: Option<&Vec<u64>>,
    untrusted: Option<&Vec<u64>>,
    by_ref: &dyn Fn(&str) -> Result<Vec<gh_intake::store::KnownRef>, String>,
) -> Result<Vec<KnownRef>, String> {
    let Some(seen) = seen else { return Ok(vec![]) };
    let mut out: Vec<KnownRef> = vec![];
    // Whether the store holds the ref.
    let mut ask = |prefix: &str, number: u64| -> Result<bool, String> {
        let ext_ref = format!("{prefix}:{slug}#{number}");
        let mut held = false;
        for k in by_ref(&ext_ref)?
            .into_iter()
            .filter(|k| k.ext_ref == ext_ref)
        {
            held = true;
            if !out.iter().any(|o| o.id == k.id) {
                out.push(KnownRef {
                    id: k.id,
                    ext_ref: k.ext_ref,
                    labels: k.labels,
                    state: String::new(),
                    updated_at: 0,
                });
            }
        }
        Ok(held)
    };
    for i in issues {
        if i.reopened || !seen.contains(&i.number) || accept_asked(i, untrusted) {
            ask("github", i.number)?;
            ask("github-untrusted", i.number)?;
        } else if untrusted.is_none() && ask("github-untrusted", i.number)? {
            ask("github", i.number)?;
        }
    }
    Ok(out)
}

/// For each reopened issue the decider names as having every work bead settled: answers its last
/// reopen; access and the comments since the close are read only when that reopen makes the issue
/// new work. An issue GitHub would not answer for is left out, and `decide` leaves it as it was.
pub fn reopen_answers(
    http: &dyn gh_intake::ports::Http,
    api: &str,
    slug: &str,
    issues: &[gh_intake::model::GhIssue],
    settled: &[Settled],
) -> Result<Vec<Reopened>, String> {
    let mut out = vec![];
    for i in issues.iter().filter(|i| i.reopened) {
        let Some(settled) = settled.iter().find(|s| s.slug == slug && s.number == i.number) else {
            continue;
        };
        let ext_ref = format!("github:{slug}#{}", i.number);
        let answer = gh::reopen_event_of(http, api, slug, i.number).and_then(|event| {
            let Some(event) = event else { return Ok(None) };
            let refile = event.at > settled.last_write;
            let has_access = refile
                && !event.actor.is_empty()
                && gh::actor_has_access(http, api, slug, &event.actor);
            let hidden = refile
                && !has_access
                && !event.actor.is_empty()
                && gh::membership_hidden(http, api, slug, &event.actor);
            let comments = if has_access {
                gh::comments_since(http, api, slug, i.number, event.closed_at.unwrap_or(0))?
            } else {
                vec![]
            };
            Ok(Some(Reopened {
                slug: slug.to_string(),
                number: i.number,
                at: event.at,
                at_text: event.at_text,
                actor: event.actor,
                has_access,
                hidden,
                comments,
            }))
        });
        match answer {
            Ok(reopen) => out.extend(reopen),
            Err(e) => eprintln!("{NAME}: {ext_ref} is left for a later tick: {e}"),
        }
    }
    Ok(out)
}

/// Trust answers for the issues not seen before, and those recorded as untrusted and now
/// labelled: who is admitted, and which CONTRIBUTOR authors are hidden members.
pub fn trust_answers(
    http: &dyn gh_intake::ports::Http,
    api: &str,
    slug: &str,
    issues: &[gh_intake::model::GhIssue],
    seen: Option<&Vec<u64>>,
    untrusted: Option<&Vec<u64>>,
) -> (Vec<Accept>, Vec<(String, String, bool)>) {
    let (mut accept, mut hidden) = (vec![], vec![]);
    for i in issues
        .iter()
        .filter(|i| seen.is_some_and(|s| !s.contains(&i.number) || accept_asked(i, untrusted)))
    {
        if gh::author_has_access(http, api, slug, i) {
            accept.push(Accept {
                slug: slug.to_string(),
                number: i.number,
                actor: None,
                has_access: true,
                hidden: false,
            });
            continue;
        }
        if gh_intake::model::has_accept_label(&i.labels) {
            let actor = gh::accept_actor_of(http, api, slug, i.number);
            if !actor.is_empty() {
                let has_access = gh::actor_has_access(http, api, slug, &actor);
                let hidden = !has_access && gh::membership_hidden(http, api, slug, &actor);
                accept.push(Accept {
                    slug: slug.to_string(),
                    number: i.number,
                    actor: Some(actor),
                    has_access,
                    hidden,
                });
                if has_access {
                    continue;
                }
            }
        }
        if i.association == "CONTRIBUTOR" {
            hidden.push((
                slug.to_string(),
                i.login.clone(),
                gh::membership_hidden(http, api, slug, &i.login),
            ));
        }
    }
    (accept, hidden)
}

fn file<E: Host>(
    e: &E,
    s: &EffectSpec,
    labels: impl Fn(&BTreeMap<String, String>, &Filing) -> (String, String),
    body: impl Fn(&Filing) -> String,
) -> Result<String, String> {
    use gh_intake::real::Filed;
    let p: Pinned<Filing> = parse(&s.input)?;
    let known = gh_intake::real::by_ref_on(
        &spira_store::lc_call::LcClient::socket(e.lc_socket()),
        &p.act.ext_ref,
    )?;
    // A reopen's filing succeeds the beads it names; any other bead means it is already filed.
    if let Some(held) = known
        .iter()
        .find(|k| k.ext_ref == p.act.ext_ref && !p.act.reopen_of.contains(&k.id))
    {
        return Err(format!(
            "{} is already in the store as {} — refusing a second bead",
            p.act.ext_ref, held.id
        ));
    }
    let (labels, priority) = labels(&p.cfg, &p.act);
    let store = gh_intake::real::RealBd {
        lc: Some(spira_store::lc_call::LcClient::socket(e.lc_socket())),
    };
    match store.create_or_refused(
        &p.act.title,
        &p.act.ext_ref,
        &labels,
        &priority,
        body(&p.act).as_bytes(),
    ) {
        Ok(Filed::Id(_)) => Ok(format!("filed {}", p.act.ext_ref)),
        Ok(Filed::Refused(refused)) => {
            serde_json::to_string(&DoorRefused { refused }).map_err(|e| e.to_string())
        }
        Err(why) => Err(not_created(&p.act.ext_ref, &why)),
    }
}

/// A work filing's body: a first filing's, or the request a reopened issue makes.
fn work_body(f: &Filing) -> String {
    match &f.reopen {
        Some(r) => gh::reopen_body(&f.ext_ref, &f.reopen_of, &r.actor, &r.at_text, &r.comments),
        None => gh::work_body(&f.ext_ref, &f.author, &f.text),
    }
}

/// `intake.gh.file_work`: a work bead for a trusted issue, an error when its ref is already filed.
pub fn run_file_work<E: Host>(e: &E, _key: &str, s: &EffectSpec) -> Result<String, String> {
    file(e, s, |cfg, f| {
        (
            gh::work_labels(
                get(cfg, "SPIRA_SCOPE_LABEL"),
                get(cfg, "SPIRA_SKULD_LABEL"),
                &f.bead_repo,
            ),
            get(cfg, "SPIRA_GH_INTAKE_PRIORITY").to_string(),
        )
    }, work_body)
}

/// `intake.gh.file_untrusted`: the untrusted record, refused when it already exists.
pub fn run_file_untrusted<E: Host>(e: &E, _key: &str, s: &EffectSpec) -> Result<String, String> {
    file(
        e,
        s,
        |_, _| (gh::UNTRUSTED_LABEL.to_string(), "4".to_string()),
        |f| gh::untrusted_body(&f.ext_ref, &f.author, &f.text),
    )
}

/// `intake.gh.note_seen`: the re-ingest note on the bead already tracking the ref.
pub fn run_note_seen<E: Host>(_: &E, _key: &str, s: &EffectSpec) -> Result<String, String> {
    use gh_intake::ports::Bd;
    let p: Pinned<Note> = parse(&s.input)?;
    bd()?
        .note(&p.act.id, &p.act.text)
        .then(|| format!("noted {}", p.act.id))
        .ok_or_else(|| format!("could not note {}", p.act.id))
}

/// `intake.gh.close_promoted`: closes the untrusted record through the lifecycle machine.
pub fn run_close_promoted<E: Host>(_: &E, _key: &str, s: &EffectSpec) -> Result<String, String> {
    use gh_intake::ports::Bd;
    let p: Pinned<Close> = parse(&s.input)?;
    bd()?
        .close(&p.act.id, &p.act.reason)
        .then(|| format!("closed {}", p.act.id))
        .ok_or_else(|| format!("could not close {}", p.act.id))
}

/// `intake.gh.digest`: one operator note per slug listing its new untrusted issues.
pub fn run_digest<E: Host>(_: &E, _key: &str, s: &EffectSpec) -> Result<String, String> {
    use gh_intake::ports::Mail;
    let p: Pinned<Digest> = parse(&s.input)?;
    if p.act.items.is_empty() {
        return Err("an empty digest is not sent".into());
    }
    let subject = gh::digest_subject(p.act.items.len(), &p.act.slug);
    mail(&p.cfg)
        .send_operator_note(&subject, gh::render_digest(&p.act.items).as_bytes())
        .then(|| subject.clone())
        .ok_or_else(|| format!("could not send: {subject}"))
}

/// `intake.gh.unverifiable`: the operator note naming a login whose membership GitHub hides.
pub fn run_unverifiable<E: Host>(_: &E, _key: &str, s: &EffectSpec) -> Result<String, String> {
    use gh_intake::ports::Mail;
    let p: Pinned<Unverifiable> = parse(&s.input)?;
    let (subject, body) = gh::unverifiable_note(&p.act.login, &p.act.slug);
    mail(&p.cfg)
        .send_operator_note(&subject, body.as_bytes())
        .then(|| subject.clone())
        .ok_or_else(|| format!("could not send: {subject}"))
}

/// `intake.gh.publish`: the issues that changed, each retained on its own topic. The first
/// publish connects, so `publisher/intake.gh` reads up.
pub fn run_publish<E: Needs>(e: &E, _key: &str, s: &EffectSpec) -> Result<String, String> {
    e.issue_connect();
    e.issue_publish(&s.input)
}

// ---- the task's row ----

/// What this task needs of the host beyond the group's `Host`.
pub trait Needs: 'static {
    fn issue_connect(&self);
    fn issue_publish(&self, input: &str) -> Result<String, String>;
}

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

impl<S: task_kernel::Settings + 'static, E: crate::Host + Needs> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: task_kernel::Reads::Only(&["planning/", "lifecycle/"]),
        plane: runtime::Plane::Work,
        signal: &[],
        boot,
        cadence_ms: |_| WAKE_GAP_MS,
        files: |_| vec![],
        units: |_| vec![],
        forge: task_kernel::forge_of!(Decide),
        topics: &[],
        period: None,
        effects: EFFECTS,
        runners: &[
            (FILE_WORK, run_file_work),
            (FILE_UNTRUSTED, run_file_untrusted),
            (NOTE_SEEN, run_note_seen),
            (CLOSE_PROMOTED, run_close_promoted),
            (DIGEST, run_digest),
            (UNVERIFIABLE, run_unverifiable),
            (PUBLISH, run_publish),
        ],
        keys: &[KEYS],
        wake: |_, w| runtime::Wake { keys: true, ..w },
        build: |s| registration(task_kernel::shape::pin(s, NAME, KEYS)),
    };
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = &[
    (
        "intake.gh.close_promoted",
        runtime::pools::EffectClass::Store,
    ),
    ("intake.gh.digest", runtime::pools::EffectClass::Store),
    (
        "intake.gh.file_untrusted",
        runtime::pools::EffectClass::Store,
    ),
    ("intake.gh.file_work", runtime::pools::EffectClass::Store),
    ("intake.gh.note_seen", runtime::pools::EffectClass::Store),
    ("intake.gh.observe", runtime::pools::EffectClass::Forge),
    ("intake.gh.publish", runtime::pools::EffectClass::Host),
    ("intake.gh.unverifiable", runtime::pools::EffectClass::Store),
];

#[cfg(test)]
impl Needs for crate::tests::Nowhere {
    fn issue_connect(&self) {}
    fn issue_publish(&self, _: &str) -> Result<String, String> {
        unreachable!("no row is run here")
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{Nowhere, Pins};

    #[test_id(tvhtwr9)]
    #[test]
    fn the_row_wakes_on_the_issue_deliveries_the_decider_declares_and_on_the_store_it_reads() {
        let row = Row::<Pins, Nowhere>::TASK;
        assert_eq!(row.forge, [runtime::ForgeKind::Issue]);
        assert!(matches!(
            row.reads,
            task_kernel::Reads::Only(prefixes) if prefixes == ["planning/", "lifecycle/"]
        ));
        let woken = (row.wake)(&Pins(BTreeMap::new()), runtime::Wake::default());
        assert!(woken.keys, "a store change wakes the run");
    }

    #[test_id(tawdwf2)]
    #[test]
    fn the_observe_reads_a_reopen_only_for_an_issue_the_decider_names_settled() {
        struct Recording(std::cell::RefCell<Vec<String>>);
        impl gh_intake::ports::Http for Recording {
            fn get(&self, url: &str, _timeout_secs: u64) -> Result<(u16, Vec<u8>), String> {
                self.0.borrow_mut().push(url.to_string());
                Ok((200, b"[]".to_vec()))
            }
        }
        let issue = gh_intake::model::GhIssue {
            number: 7,
            title: String::new(),
            body: String::new(),
            login: String::new(),
            user_type: String::new(),
            labels: vec![],
            association: String::new(),
            reopened: true,
        };
        let http = Recording(Default::default());
        let none = reopen_answers(&http, "api", "o/r", std::slice::from_ref(&issue), &[]);
        assert_eq!(none, Ok(vec![]));
        assert!(http.0.borrow().is_empty(), "an unsettled reopen costs no call");

        let other_repo = Settled { slug: "o/other".into(), number: 7, last_write: 0 };
        reopen_answers(&http, "api", "o/r", std::slice::from_ref(&issue), &[other_repo]).unwrap();
        assert!(http.0.borrow().is_empty(), "another repository's settled issue names none here");

        let named = Settled { slug: "o/r".into(), number: 7, last_write: 0 };
        reopen_answers(&http, "api", "o/r", std::slice::from_ref(&issue), &[named]).unwrap();
        assert_eq!(http.0.borrow().len(), 1);
        assert!(http.0.borrow()[0].contains("/repos/o/r/issues/7/events"));
    }

    #[test_id(tsc2igk)]
    #[test]
    fn a_publish_connects_the_issue_publisher_before_it_publishes() {
        struct Told(std::cell::RefCell<Vec<String>>);
        impl Needs for Told {
            fn issue_connect(&self) {
                self.0.borrow_mut().push("connect".into());
            }
            fn issue_publish(&self, input: &str) -> Result<String, String> {
                self.0.borrow_mut().push(format!("publish {input}"));
                Ok("published".into())
            }
        }
        let told = Told(Default::default());
        let spec = EffectSpec::keyed(PUBLISH, "k", "topics", 1_000);
        assert_eq!(run_publish(&told, "k", &spec), Ok("published".into()));
        assert_eq!(*told.0.borrow(), ["connect", "publish topics"]);
    }
}
