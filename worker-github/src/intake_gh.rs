//! `intake.gh`'s requests: the observe, which reads GitHub, the page cache, git config and the
//! registry; the filings; the operator's mail; and the issue topics' publish.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Mutex, PoisonError};

use deciders::intake_gh::text::{in_flight, BeadFact};
use deciders::intake_gh::*;
use gh_intake::logic as gh;
use gh_intake::ports::ExistingIssues as Registered;
use serde::{Deserialize, Serialize};

const CALL_TIMEOUT_S: u64 = 5;

// ── runners ─────────────────────────────────────────────────────────────────────────────────

fn parse<T: serde::de::DeserializeOwned>(input: &str) -> Result<Pinned<T>, String> {
    serde_json::from_str(input).map_err(|e| format!("{NAME}: unreadable input: {e}"))
}

fn get<'a>(cfg: &'a BTreeMap<String, String>, k: &str) -> &'a str {
    cfg.get(k).map(String::as_str).unwrap_or("")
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
        t.existing_issues = repo
            .existing_issues(&t.bead_repo)?
            .map(|choice| match choice {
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

/// What the program's instances have read of GitHub since it last started. It is shared through the
/// run directory: the host starts a second instance whenever the first is busy, which is no start.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ReadRecord {
    /// The scheduler whose instances these reads are.
    owner: u32,
    /// The slugs read whole, or whose failed read the decider holds.
    read: BTreeSet<String>,
    /// A retry of the observe itself was made, so a start owes no other.
    observe_retried: bool,
    /// The last read met the rate limit, so none is made without a cause.
    limited: bool,
    /// The settled reopens asked about: each is owed once.
    reopens: BTreeSet<Asked>,
}

/// The record beside the run state, and the lock every live instance holds shared.
const RECORD_FILE: &str = "intake-gh-read.json";
const INSTANCES_LOCK: &str = "intake-gh-instances.lock";

impl ReadRecord {
    fn held(run: &Path) -> Option<ReadRecord> {
        serde_json::from_slice(&std::fs::read(run.join(RECORD_FILE)).ok()?).ok()
    }

    fn keep(&self, run: &Path) {
        let file = run.join(RECORD_FILE);
        let tmp = run.join(format!("{RECORD_FILE}.{}", std::process::id()));
        let written = std::fs::create_dir_all(run)
            .and_then(|()| std::fs::write(&tmp, serde_json::to_vec(self).unwrap_or_default()))
            .and_then(|()| std::fs::rename(&tmp, &file));
        if let Err(e) = written {
            eprintln!("{NAME}: the read record is not kept: {e}");
        }
    }
}

/// Joins the instances serving scheduler `owner`, for as long as the lock returned is held. An
/// instance that finds no other alive, or another scheduler's record, is a start: nothing is read.
pub fn join(run: &Path, owner: u32) -> std::io::Result<std::fs::File> {
    std::fs::create_dir_all(run)?;
    let lock = std::fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(run.join(INSTANCES_LOCK))?;
    let alone = lock.try_lock().is_ok();
    if alone || ReadRecord::held(run).is_none_or(|r| r.owner != owner) {
        ReadRecord {
            owner,
            ..ReadRecord::default()
        }
        .keep(run);
        if let Err(e) = std::fs::write(run.join(STARTED_FILE), owner.to_string()) {
            eprintln!("{NAME}: the start is not marked: {e}");
        }
    }
    if alone {
        lock.unlock()?;
    }
    lock.lock_shared()?;
    Ok(lock)
}

/// A reopened issue's (slug, number, last write of its beads).
type Asked = (String, u64, u64);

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
    /// The store's beads carrying exactly one reference.
    pub by_ref: &'a dyn Fn(&str) -> Result<Vec<gh_intake::store::KnownRef>, String>,
    /// Which targets an offline ask still owes their first read.
    pub record: &'a Mutex<ReadRecord>,
}

/// `intake.gh.observe`: the targets, the store's beads for the issues it asks about, every open issue page and, for each
/// issue not yet handled, GitHub's trust answer. Asked offline it reads the held pages and makes
/// no request, saying whether it owes a read; a catch-up makes the owed reads.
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
        unsettled: vec![],
        offline: false,
        read: BTreeSet::new(),
        owes: false,
        looked: vec![],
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
    let mut record = p.record.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(shared) = ReadRecord::held(p.run) {
        *record = shared;
    }
    input.no_start |= input.given_up && record.observe_retried;
    let retry = !input.offline || (input.given_up && input.catch_up);
    if retry && (input.no_start || input.given_up) && !record.observe_retried {
        // Kept before the probe: a failing one answers nothing to record it by.
        record.observe_retried = true;
        record.keep(p.run);
    }
    let probed = probe(
        &targets, &http, &held, &api, &input, &record, now, p.now_secs, p.by_ref,
    )?;
    // Recorded only once the whole answer is made, so a read that did not finish is asked again.
    let (answered, limited) = (probed.answered.clone(), probed.limited());
    let reopens = probed.asked.clone();
    let said = serde_json::to_string(&probed.snapshot(halted, targets, now, input.offline))
        .map_err(|e| e.to_string())?;
    // Another instance may have recorded its own reads meanwhile; a later scheduler's record is
    // not this one's to write.
    let shared = ReadRecord::held(p.run);
    if shared.as_ref().is_some_and(|s| s.owner != record.owner) {
        return Ok(said);
    }
    if let Some(shared) = shared {
        record.limited = shared.limited;
        record.read.extend(shared.read);
        record.reopens.extend(shared.reopens);
        record.observe_retried |= shared.observe_retried;
    }
    record.limited = limited || (record.limited && input.offline);
    record.read.extend(answered);
    record.reopens.extend(reopens);
    record.keep(p.run);
    Ok(said)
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
        self.0
            .join(format!("{:016x}.json", runtime::event::fnv1a(url)))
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
    unsettled: Vec<Unsettled>,
    looked: Vec<Looked>,
    /// The slugs an offline ask read whole.
    read: BTreeSet<String>,
    /// A read an ask that may not make it found owed.
    owes: bool,
    /// The slugs whose whole read no later offline ask owes.
    answered: Vec<String>,
    /// The settled reopens asked about.
    asked: Vec<Asked>,
}

impl Probed {
    fn limited(&self) -> bool {
        self.pages
            .values()
            .any(|p| matches!(p, Pages::RateLimited { .. }))
    }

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
            unsettled: self.unsettled,
            offline,
            read: self.read,
            owes: self.owes,
            looked: self.looked,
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
    record: &ReadRecord,
    now: u64,
    clock: &dyn Fn() -> u64,
    by_ref: &dyn Fn(&str) -> Result<Vec<gh_intake::store::KnownRef>, String>,
) -> Result<Probed, String> {
    let mut out = Probed::default();
    let mut lookups = Lookups::new(clock);
    let may_read = !input.offline || input.catch_up;
    for t in targets {
        let delivered = input
            .delivered
            .iter()
            .any(|r| r.eq_ignore_ascii_case(&t.slug));
        let unread = !input.no_start
            && !record.limited
            && !input.owed.contains(&t.slug)
            && !record.read.contains(&t.slug);
        let whole = !input.offline || delivered || (input.catch_up && unread);
        if input.offline && whole {
            out.read.insert(t.slug.clone());
        }
        out.owes |= !may_read && !delivered && unread;
        let pages_http: &dyn gh_intake::ports::Http = if whole { http } else { &HeldOnly };
        match gh::fetch_open_issues_held(pages_http, api, &t.slug, held) {
            Err(gh::Fetch::RateLimited) => {
                let reset = gh::rate_limit_reset(http, api).unwrap_or(0).max(0) as u64;
                out.pages
                    .insert(t.slug.clone(), Pages::RateLimited { reset });
                break;
            }
            Err(gh::Fetch::Error(_)) if !whole => {}
            Err(gh::Fetch::Error(err)) => {
                if input.owed.contains(&t.slug) || input.spent.contains(&t.slug) {
                    out.answered.push(t.slug.clone());
                }
                out.pages.insert(t.slug.clone(), Pages::Error(err));
            }
            Ok(mut issues) => {
                let looked = look_for(
                    http,
                    api,
                    &t.slug,
                    &input.awaiting,
                    &mut issues,
                    whole.then_some(&mut lookups),
                );
                if whole {
                    out.looked.extend(looked);
                }
                if let Some(carried) = input.open.get(&t.slug).filter(|_| whole) {
                    let (closed, unsettled) =
                        closed_answers(http, api, &t.slug, carried, &issues, now, &mut lookups);
                    out.closed.extend(closed);
                    out.unsettled.extend(unsettled);
                }
                let (seen, untrusted) = (input.seen.get(&t.slug), input.untrusted.get(&t.slug));
                let store = known_for(&t.slug, &issues, seen, untrusted, by_ref)?;
                let settled: Vec<Settled> = settled_reopens(&t.slug, &issues, &store, &input.rows)
                    .iter()
                    .filter(|s| {
                        whole
                            || !record
                                .reopens
                                .contains(&(s.slug.clone(), s.number, s.last_write))
                    })
                    .cloned()
                    .collect();
                let settled = if may_read || delivered {
                    settled
                } else {
                    out.owes |= !settled.is_empty();
                    vec![]
                };
                out.asked.extend(
                    settled
                        .iter()
                        .map(|s| (s.slug.clone(), s.number, s.last_write)),
                );
                let read = read_slug(http, api, &t.slug, issues, input, &settled, whole, store)?;
                if whole {
                    out.answered.push(t.slug.clone());
                }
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
        Err(format!("{url}: not asked, this run reads the held pages"))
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

    /// Takes one lookup, or says why none is left.
    fn take(&mut self) -> Result<(), String> {
        let now = (self.clock)();
        let until = *self.until.get_or_insert(now + CLOSED_LOOKUP_SECS);
        if self.left == 0 {
            return Err(format!("this read's {CLOSED_LOOKUPS} lookups were used"));
        }
        if now >= until {
            return Err(format!(
                "{CLOSED_LOOKUP_SECS} s had passed since this read's first lookup"
            ));
        }
        self.left -= 1;
        Ok(())
    }
}

/// Whether the list of open issues agrees with what the deliveries said of `slug`'s issues. One
/// said to be closed or gone is dropped from `issues`, so a list behind its delivery files
/// nothing. Without `lookups` no request is made.
fn look_for(
    http: &dyn gh_intake::ports::Http,
    api: &str,
    slug: &str,
    awaiting: &Awaiting,
    issues: &mut Vec<gh_intake::model::GhIssue>,
    mut lookups: Option<&mut Lookups>,
) -> Vec<Looked> {
    let waited = awaiting
        .iter()
        .filter(|(r, _)| r.eq_ignore_ascii_case(slug))
        .flat_map(|(_, numbers)| numbers);
    let mut out = vec![];
    for (&number, &told) in waited {
        let listed = issues.iter().any(|i| i.number == number);
        let lag = match (told.open(), listed) {
            (true, true) | (false, false) => None,
            (false, true) => Some("the list of open issues still shows it".to_string()),
            // An opened issue may have closed since, which the list will never show.
            (true, false) => {
                let closed = told == Told::Opened
                    && lookups.as_mut().is_some_and(|l| l.take().is_ok())
                    && matches!(
                        issue_now(http, api, slug, number),
                        Ok(Some(issue)) if issue["state"] == "closed"
                    );
                (!closed).then(|| "the list of open issues does not show it".to_string())
            }
        };
        if !told.open() {
            issues.retain(|i| i.number != number);
        }
        out.push(Looked {
            slug: slug.to_string(),
            number,
            told,
            lag: lag.map(|why| format!("a delivery said {told:?}, and {why}")),
        });
    }
    out
}

/// GitHub's issue `number` as it is now, or none when it is no longer under that number.
fn issue_now(
    http: &dyn gh_intake::ports::Http,
    api: &str,
    slug: &str,
    number: u64,
) -> Result<Option<serde_json::Value>, String> {
    let (status, body) = http.get(
        &format!("{api}/repos/{slug}/issues/{number}"),
        CALL_TIMEOUT_S,
    )?;
    match status {
        200 => {}
        404 | 410 => return Ok(None),
        _ => return Err(format!("issue: HTTP {status}")),
    }
    let issue: serde_json::Value =
        serde_json::from_slice(&body).map_err(|e| format!("issue: not JSON: {e}"))?;
    // A transfer can answer as a redirect the client follows to the issue's new number.
    Ok((!issue["number"].as_u64().is_some_and(|n| n != number)).then_some(issue))
}

/// What GitHub says of each number in `carried` that `issues` lacks, as far as `lookups` goes,
/// and why each other one is not settled.
fn closed_answers(
    http: &dyn gh_intake::ports::Http,
    api: &str,
    slug: &str,
    carried: &[u64],
    issues: &[gh_intake::model::GhIssue],
    now: u64,
    lookups: &mut Lookups,
) -> (Vec<Closed>, Vec<Unsettled>) {
    let mut left: Vec<u64> = carried
        .iter()
        .copied()
        .filter(|n| !issues.iter().any(|i| i.number == *n))
        .collect();
    // The start moves with the clock, so numbers that never answer cannot hold every lookup.
    let start = (now / 60) as usize % left.len().max(1);
    left.rotate_left(start);
    let (mut out, mut unsettled) = (vec![], vec![]);
    for number in left {
        let why = match lookups.take() {
            Err(spent) => format!("not asked: {spent}"),
            Ok(()) => match closed_answer(http, api, slug, number) {
                Ok(Some(closed)) => {
                    out.push(closed);
                    continue;
                }
                Ok(None) => "GitHub says it is open, and no page of open issues lists it".into(),
                Err(e) => e,
            },
        };
        eprintln!("{NAME}: {slug}#{number} is left for a later tick: {why}");
        unsettled.push(Unsettled {
            slug: slug.to_string(),
            number,
            why,
        });
    }
    (out, unsettled)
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
    let Some(issue) = issue_now(http, api, slug, number)? else {
        return Ok(Some(Closed {
            gone: true,
            ..answer
        }));
    };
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

#[allow(clippy::too_many_arguments)]
fn read_slug(
    http: &dyn gh_intake::ports::Http,
    api: &str,
    slug: &str,
    issues: Vec<gh_intake::model::GhIssue>,
    input: &ObserveIn,
    settled: &[Settled],
    whole: bool,
    store: Vec<KnownRef>,
) -> Result<SlugRead, String> {
    let (seen, untrusted) = (input.seen.get(slug), input.untrusted.get(slug));
    let reopens = reopen_answers(http, api, slug, &issues, settled)?;
    let (accept, contributor_hidden) = if !whole {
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

/// The reopened issues whose work beads, among `store`, the lifecycle `rows` show all terminal.
fn settled_reopens(
    slug: &str,
    issues: &[gh_intake::model::GhIssue],
    store: &[KnownRef],
    rows: &[BeadFact],
) -> Vec<Settled> {
    issues
        .iter()
        .filter(|i| i.reopened)
        .filter_map(|i| {
            let ext_ref = format!("github:{slug}#{}", i.number);
            let facts: Vec<BeadFact> = store
                .iter()
                .filter(|k| k.ext_ref == ext_ref)
                .map(|k| {
                    let row = rows.iter().find(|(id, ..)| *id == k.id);
                    row.cloned().unwrap_or((k.id.clone(), String::new(), 0))
                })
                .collect();
            (!facts.is_empty() && in_flight(&facts).is_none()).then(|| Settled {
                slug: slug.to_string(),
                number: i.number,
                last_write: facts.iter().map(|b| b.2).max().unwrap_or(0),
            })
        })
        .collect()
}

/// For each reopened issue with every work bead settled: answers its last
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
        let Some(settled) = settled
            .iter()
            .find(|s| s.slug == slug && s.number == i.number)
        else {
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

fn file(
    lc_socket: &Path,
    input: &str,
    labels: impl Fn(&BTreeMap<String, String>, &Filing) -> (String, String),
    body: impl Fn(&Filing) -> Result<String, String>,
) -> Result<String, String> {
    use gh_intake::real::Filed;
    let p: Pinned<Filing> = parse(input)?;
    let known = gh_intake::real::by_ref_on(
        &spira_store::lc_call::LcClient::socket(lc_socket),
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
        lc: Some(spira_store::lc_call::LcClient::socket(lc_socket)),
    };
    match store.create_or_refused(
        &p.act.title,
        &p.act.ext_ref,
        &labels,
        &priority,
        body(&p.act)
            .map_err(|why| not_created(&p.act.ext_ref, &why))?
            .as_bytes(),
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
        Some(r) => gh::reopen_body(
            &f.ext_ref,
            &f.text,
            &f.reopen_of,
            &r.actor,
            &r.at_text,
            &r.comments,
        ),
        None => gh::work_body(&f.ext_ref, &f.author, &f.text),
    }
}

/// `intake.gh.file_work`: a work bead for a trusted issue, an error when its ref is already filed.
pub fn run_file_work(lc_socket: &Path, input: &str) -> Result<String, String> {
    file(
        lc_socket,
        input,
        |cfg, f| {
            (
                gh::work_labels(
                    get(cfg, "SPIRA_SCOPE_LABEL"),
                    get(cfg, "SPIRA_SKULD_LABEL"),
                    &f.bead_repo,
                ),
                get(cfg, "SPIRA_GH_INTAKE_PRIORITY").to_string(),
            )
        },
        |f| Ok(work_body(f)),
    )
}

/// `intake.gh.file_untrusted`: the untrusted record, refused when it already exists.
pub fn run_file_untrusted(lc_socket: &Path, input: &str) -> Result<String, String> {
    file(
        lc_socket,
        input,
        |_, _| (gh::UNTRUSTED_LABEL.to_string(), "4".to_string()),
        |f| Ok(gh::untrusted_body(&f.ext_ref, &f.author, &f.text)),
    )
}

/// `intake.gh.digest`: one operator note per slug listing its new untrusted issues.
pub fn run_digest(input: &str) -> Result<String, String> {
    use gh_intake::ports::Mail;
    let p: Pinned<Digest> = parse(input)?;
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
pub fn run_unverifiable(input: &str) -> Result<String, String> {
    use gh_intake::ports::Mail;
    let p: Pinned<Unverifiable> = parse(input)?;
    let (subject, body) = gh::unverifiable_note(&p.act.login, &p.act.slug);
    mail(&p.cfg)
        .send_operator_note(&subject, body.as_bytes())
        .then(|| subject.clone())
        .ok_or_else(|| format!("could not send: {subject}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Recording(std::cell::RefCell<Vec<String>>);

    impl gh_intake::ports::Http for Recording {
        fn get(&self, url: &str, _timeout_secs: u64) -> Result<(u16, Vec<u8>), String> {
            self.0.borrow_mut().push(url.to_string());
            Ok((200, b"[]".to_vec()))
        }
    }

    fn reopened(number: u64) -> gh_intake::model::GhIssue {
        gh_intake::model::GhIssue {
            number,
            title: String::new(),
            body: String::new(),
            login: String::new(),
            user_type: String::new(),
            labels: vec![],
            association: String::new(),
            reopened: true,
        }
    }

    #[test_id(tq3m9vh)]
    #[test]
    fn a_reopen_is_settled_only_when_the_rows_show_every_bead_of_it_terminal() {
        let bead = |id: &str| KnownRef {
            id: id.into(),
            ext_ref: "github:o/r#7".into(),
            labels: vec![],
            state: String::new(),
            updated_at: 0,
        };
        let row = |id: &str, state: &str, at: u64| (id.to_string(), state.to_string(), at);
        let store = [bead("b-9"), bead("b-8")];
        let settled = |rows: &[BeadFact]| settled_reopens("o/r", &[reopened(7)], &store, rows);
        let whole = Settled {
            slug: "o/r".into(),
            number: 7,
            last_write: 200,
        };
        assert_eq!(
            settled(&[row("b-9", "LANDED", 200), row("b-8", "DONE", 100)]),
            [whole]
        );
        assert!(settled(&[row("b-9", "LANDED", 200), row("b-8", "WORKING", 100)]).is_empty());
        assert!(settled(&[row("b-9", "LANDED", 200)]).is_empty());
        assert!(settled_reopens("o/r", &[reopened(7)], &[], &[]).is_empty());
    }

    #[test_id(tn2f6hy)]
    #[test]
    fn a_reopen_is_read_only_for_an_issue_of_this_repository_the_decider_names_settled() {
        let http = Recording(Default::default());
        let issue = reopened(7);
        assert_eq!(
            reopen_answers(&http, "api", "o/r", std::slice::from_ref(&issue), &[]),
            Ok(vec![])
        );
        let elsewhere = Settled {
            slug: "o/other".into(),
            number: 7,
            last_write: 0,
        };
        reopen_answers(
            &http,
            "api",
            "o/r",
            std::slice::from_ref(&issue),
            &[elsewhere],
        )
        .unwrap();
        assert!(
            http.0.borrow().is_empty(),
            "an unsettled or foreign reopen costs no call"
        );
        let named = Settled {
            slug: "o/r".into(),
            number: 7,
            last_write: 0,
        };
        reopen_answers(&http, "api", "o/r", std::slice::from_ref(&issue), &[named]).unwrap();
        assert_eq!(http.0.borrow().len(), 1);
        assert!(http.0.borrow()[0].contains("issues/7/events"));
    }

    #[test_id(tw8p1cj)]
    #[test]
    fn an_empty_digest_is_refused_and_a_filing_whose_input_is_unreadable_is_refused_by_name() {
        let input =
            serde_json::json!({ "cfg": {}, "act": { "slug": "o/r", "items": [] } }).to_string();
        assert!(run_digest(&input).unwrap_err().contains("empty digest"));
        let socket = std::path::Path::new("no-store.sock");
        assert!(run_file_work(socket, "nope").unwrap_err().contains(NAME));
    }
}
