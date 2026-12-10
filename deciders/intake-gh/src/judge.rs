//! The pure core of the decision: one snapshot of what the observe read, judged against the carry.

use std::collections::BTreeMap;

use conditions::{Standing, Watching};

use super::text;
use super::{
    Act, Carry, Close, Digest, ExistingIssues, Filing, GhIssue, KnownRef, Note,
    Pages, Refusal, ReopenNote, Snapshot, Target, Unverifiable, CLOSE_PROMOTED, DIGEST, FILE_UNTRUSTED,
    FILE_WORK, HOUR_S, NAME, NOTE_DEADLINE_MS, NOTE_SEEN, PUBLISH, RETRY_MS, STORE_DEADLINE_MS,
    UNVERIFIABLE,
};

fn act<T: serde::Serialize>(name: &'static str, key: String, body: &T, deadline_ms: u64) -> Act {
    Act {
        name,
        key,
        input: serde_json::to_string(body).unwrap_or_default(),
        deadline_ms,
    }
}

fn refusal(msg: &str) -> String {
    format!("gh-intake: {msg}")
}

fn find<'a>(store: &'a [KnownRef], ext_ref: &str) -> Option<&'a KnownRef> {
    store.iter().find(|k| k.ext_ref == ext_ref)
}

/// The pure decision over one snapshot: the next carry and the acts.
///
/// `logic::ingest_repo`'s rules, in its order, over answers the probe already has. Two
/// differences, both forced by the seen file becoming carried state: the first read of a slug
/// is the read with no carried set (the old file's absence), so it baselines even when the
/// store already holds refs for it; and a settled number joins the set, so a tracked ref is
/// noted once, not every tick. An effect's outcome settles nothing: only the store's ref does.
pub fn judge(carry: &Carry, snap: &Snapshot) -> (Carry, Vec<Act>, Option<String>) {
    let mut next = carry.clone();
    let mut acts = vec![];
    let mut refused = None;
    if snap.halted || snap.targets.is_empty() {
        return (next, acts, refused);
    }
    if let Some(t) = snap.targets.iter().find(|t| !t.root_ok) {
        let msg = if t.bead_repo.is_empty() {
            text::empty_bead_repo(&t.slug)
        } else {
            format!("repo:{r} does not resolve to a checkout through $SPIRA_REPO_MAP — every ingested bead would be parked on first claim; add {r} to that map, or set SPIRA_GH_INTAKE_BEAD_REPO to a name that resolves", r = t.bead_repo)
        };
        return (next, vec![], Some(refusal(&msg)));
    }
    let work: Vec<KnownRef> = snap
        .store
        .iter()
        .filter(|k| k.ext_ref.starts_with("github:"))
        .cloned()
        .collect();
    let untrusted: Vec<KnownRef> = snap
        .store
        .iter()
        .filter(|k| k.ext_ref.starts_with("github-untrusted:"))
        .cloned()
        .collect();
    next.refused
        .retain(|r, _| snap.targets.iter().any(|t| is_ref_of(r, &t.slug)));
    let mut changed = Topics::new();
    for t in &snap.targets {
        let issues = match snap.pages.get(&t.slug) {
            Some(Pages::Issues(list)) => list,
            Some(Pages::RateLimited { reset }) => {
                let last = carry.last_ok_hour.map(|h| h * HOUR_S);
                match last {
                    None => next.last_ok_hour = Some(snap.now / HOUR_S),
                    Some(last)
                        if snap.now.saturating_sub(last) > text::RATE_LIMIT_ALARM_SECS as u64 =>
                    {
                        let reset = if *reset == 0 {
                            "unknown".to_string()
                        } else {
                            format!("{reset} (epoch seconds)")
                        };
                        refused = Some(refusal(&format!("GitHub's API rate limit has refused every poll since the last success at {last} (epoch seconds), {}s ago — reset {reset}", snap.now - last)));
                    }
                    Some(_) => {}
                }
                break;
            }
            Some(Pages::Error(_)) | None => continue,
        };
        if !snap.offline {
            next.last_ok_hour = Some(snap.now / HOUR_S);
        }
        let mut open: Vec<&GhIssue> = issues.iter().filter(|i| !i.is_pr).collect();
        open.sort_by_key(|i| i.number);
        let carried_seen = next.seen.get(&t.slug).cloned();
        // Held for the operator's choice (`standing` says so): nothing of the slug is carried.
        if carried_seen.is_none() && (t.existing_issues.is_none() || snap.offline) {
            continue;
        }
        if !snap.offline {
            follow_open(t, &open, snap, &mut next.open, &mut changed);
        }
        let skip = match (carried_seen, t.existing_issues) {
            (Some(skip), _) => skip,
            (None, Some(ExistingIssues::File)) => vec![],
            (None, _) => {
                next.seen
                    .insert(t.slug.clone(), open.iter().map(|i| i.number).collect());
                next.untrusted.insert(t.slug.clone(), vec![]);
                continue;
            }
        };
        let carried_records = next.untrusted.remove(&t.slug);
        let backfill = carried_records.is_none();
        let mut recorded = carried_records.unwrap_or_default();
        if backfill {
            let holds = |store: &[KnownRef], prefix: &str, n: u64| {
                find(store, &format!("{prefix}:{}#{n}", t.slug)).is_some()
            };
            recorded.extend(open.iter().map(|i| i.number).filter(|n| {
                skip.contains(n)
                    && holds(&untrusted, "github-untrusted", *n)
                    && !holds(&work, "github", *n)
            }));
        }
        let mut warned = next.warned.remove(&t.slug).unwrap_or_default();
        let mut handled = skip.clone();
        // Both rebuilt from this page, so a number no longer open drops out.
        let asked = next.filing.remove(&t.slug).unwrap_or_default();
        let told = next.digested.remove(&t.slug).unwrap_or_default();
        let mut filing = vec![];
        let mut digested = vec![];
        let mut unfiled = vec![];
        let mut new_untrusted = vec![];
        let mut unverifiable: Vec<String> = vec![];
        let mut note_unverifiable = |login: &str, acts: &mut Vec<Act>| {
            if !unverifiable.iter().any(|l| l == login) {
                unverifiable.push(login.to_string());
                acts.push(act(
                    UNVERIFIABLE,
                    format!("{}/{login}", t.slug),
                    &Unverifiable {
                        slug: t.slug.clone(),
                        login: login.into(),
                    },
                    NOTE_DEADLINE_MS,
                ));
            }
        };
        // The probe answers for a recorded number only while it carries the accept label. A set
        // built this pass is not yet answered for.
        let reconsider = |n: u64| {
            !backfill
                && recorded.contains(&n)
                && snap
                    .accept
                    .iter()
                    .any(|a| a.slug == t.slug && a.number == n)
        };
        let again: Vec<u64> = open
            .iter()
            .map(|i| i.number)
            .filter(|n| reconsider(*n))
            .collect();
        for issue in open
            .into_iter()
            .filter(|i| i.reopened || !skip.contains(&i.number) || again.contains(&i.number))
        {
            let baseline = skip.contains(&issue.number) && !again.contains(&issue.number);
            let retry = asked.contains(&issue.number);
            let ext_ref = format!("github:{}#{}", t.slug, issue.number);
            let uref = format!("github-untrusted:{}#{}", t.slug, issue.number);
            let beads: Vec<&KnownRef> = work.iter().filter(|k| k.ext_ref == ext_ref).collect();
            let mut refile = None;
            let tracked = if issue.reopened && !beads.is_empty() {
                let reopen = snap
                    .reopens
                    .iter()
                    .find(|r| r.slug == t.slug && r.number == issue.number);
                let facts: Vec<text::BeadFact> = beads
                    .iter()
                    .map(|k| (k.id.clone(), k.state.clone(), k.updated_at))
                    .collect();
                if reopen.is_none() && text::in_flight(&facts).is_none() {
                    // GitHub did not answer for this reopen: its carry stands until it does.
                    if retry {
                        filing.push(issue.number);
                    }
                    if told.contains(&issue.number) {
                        digested.push(issue.number);
                    }
                    unfiled.extend([ext_ref, uref]);
                    continue;
                }
                match text::reopen_verdict(&facts, reopen.map(|r| r.at)) {
                    text::Reopen::Tracked { id } => Some(id),
                    text::Reopen::Refile { earlier } => {
                        refile = reopen.map(|r| (r, earlier));
                        None
                    }
                }
            } else if baseline {
                // A record closed through the backfill is first met again here.
                if beads.is_empty()
                    && find(&untrusted, &uref).is_some()
                    && !recorded.contains(&issue.number)
                {
                    recorded.push(issue.number);
                }
                continue;
            } else {
                beads.first().map(|k| k.id.clone())
            };
            if let Some(id) = tracked {
                if !retry && !baseline {
                    acts.push(act(
                        NOTE_SEEN,
                        format!("{id}/{ext_ref}"),
                        &Note {
                            id,
                            text: text::seen_again_note(&ext_ref, issue.number),
                        },
                        NOTE_DEADLINE_MS,
                    ));
                }
                handled.push(issue.number);
                recorded.retain(|n| *n != issue.number);
                continue;
            }
            unfiled.push(ext_ref.clone());
            let accept = snap
                .accept
                .iter()
                .find(|a| a.slug == t.slug && a.number == issue.number);
            let (becomes_work, actor, hidden, author) = match &refile {
                Some((r, _)) => (r.has_access, r.actor.clone(), r.hidden, r.actor.clone()),
                None => (
                    accept.is_some_and(|a| a.has_access),
                    accept.and_then(|a| a.actor.clone()).unwrap_or_default(),
                    accept.is_some_and(|a| a.hidden),
                    issue.author.clone(),
                ),
            };
            if becomes_work {
                if let Some(u) = find(&untrusted, &uref) {
                    let reason = if refile.is_some() {
                        text::reopened_reason(&actor)
                    } else {
                        text::promoted_reason(&actor)
                    };
                    acts.push(act(
                        CLOSE_PROMOTED,
                        u.id.clone(),
                        &Close {
                            id: u.id.clone(),
                            reason,
                        },
                        NOTE_DEADLINE_MS,
                    ));
                }
                let (key, author, reopen_of, reopen) = match refile {
                    Some((r, earlier)) => {
                        let key =
                            format!("{ext_ref}@{}", earlier.last().map_or("", String::as_str));
                        let note = ReopenNote {
                            actor: r.actor.clone(),
                            at_text: r.at_text.clone(),
                            comments: r.comments.clone(),
                        };
                        (key, r.actor.clone(), earlier, Some(note))
                    }
                    None => (ext_ref.clone(), issue.author.clone(), vec![], None),
                };
                acts.push(act(
                    FILE_WORK,
                    key,
                    &Filing {
                        title: issue.title.clone(),
                        ext_ref,
                        bead_repo: t.bead_repo.clone(),
                        author,
                        text: issue.body.clone(),
                        reopen_of,
                        reopen,
                    },
                    STORE_DEADLINE_MS,
                ));
                filing.push(issue.number);
                if told.contains(&issue.number) {
                    digested.push(issue.number);
                }
                // Unseen until the store shows the work, so a lost filing is asked for again.
                handled.retain(|n| *n != issue.number);
                recorded.retain(|n| *n != issue.number);
                continue;
            }
            // A settled reopen is decided again every tick, so it is told only when first recorded.
            let heard = (issue.number, actor.clone());
            let tell = match refile {
                None => !warned.contains(&heard),
                Some(_) => find(&untrusted, &uref).is_none() && !told.contains(&issue.number),
            };
            if tell && hidden && !actor.is_empty() {
                note_unverifiable(&actor, &mut acts);
                if refile.is_none() {
                    warned.push(heard);
                }
            }
            if find(&untrusted, &uref).is_some() {
                handled.push(issue.number);
                if refile.is_none() {
                    recorded.push(issue.number);
                }
                continue;
            }
            if refile.is_none()
                && snap
                    .contributor_hidden
                    .iter()
                    .any(|(s, l, hidden)| *hidden && s == &t.slug && l == &issue.author)
            {
                note_unverifiable(&issue.author, &mut acts);
            }
            if snap.offline && refile.is_none() {
                // Trust is GitHub's to answer: the carry stands until a read that asks.
                if retry {
                    filing.push(issue.number);
                }
                if told.contains(&issue.number) {
                    digested.push(issue.number);
                }
                unfiled.push(uref);
                continue;
            }
            unfiled.push(uref.clone());
            acts.push(act(
                FILE_UNTRUSTED,
                uref.clone(),
                &Filing {
                    title: issue.title.clone(),
                    ext_ref: uref,
                    bead_repo: t.bead_repo.clone(),
                    author: author.clone(),
                    text: issue.body.clone(),
                    reopen_of: vec![],
                    reopen: None,
                },
                STORE_DEADLINE_MS,
            ));
            filing.push(issue.number);
            digested.push(issue.number);
            if !told.contains(&issue.number) {
                new_untrusted.push((
                    issue.number,
                    author,
                    issue.title.clone(),
                    issue.body.clone(),
                ));
            }
        }
        if !new_untrusted.is_empty() {
            acts.push(act(
                DIGEST,
                format!(
                    "{}/{}",
                    t.slug,
                    new_untrusted
                        .iter()
                        .map(|n| n.0.to_string())
                        .collect::<Vec<_>>()
                        .join(",")
                ),
                &Digest {
                    slug: t.slug.clone(),
                    items: new_untrusted,
                },
                NOTE_DEADLINE_MS,
            ));
        }
        next.refused
            .retain(|r, _| !is_ref_of(r, &t.slug) || unfiled.contains(r));
        handled.sort_unstable();
        handled.dedup();
        next.seen.insert(t.slug.clone(), handled);
        recorded.sort_unstable();
        recorded.dedup();
        next.untrusted.insert(t.slug.clone(), recorded);
        if !warned.is_empty() {
            next.warned.insert(t.slug.clone(), warned);
        }
        if !filing.is_empty() {
            next.filing.insert(t.slug.clone(), filing);
        }
        if !digested.is_empty() {
            next.digested.insert(t.slug.clone(), digested);
        }
    }
    let whole = conditions::Change {
        prefix: String::new(),
        set: changed,
        clear: vec![],
        seq: 0,
        event: None,
    };
    acts.extend(
        conditions::split(whole)
            .iter()
            .filter_map(|part| publication(&part.set, snap.now)),
    );
    (next, acts, refused)
}

/// Whether `ext_ref` names an issue of `slug`, as work or as an untrusted record.
fn is_ref_of(ext_ref: &str, slug: &str) -> bool {
    ["github", "github-untrusted"].iter().any(|p| {
        ext_ref
            .strip_prefix(p)
            .and_then(|r| r.strip_prefix(':'))
            .and_then(|r| r.strip_prefix(slug))
            .is_some_and(|r| r.starts_with('#'))
    })
}

/// Moves a slug's carried open set to this page's, adding to `changed` each issue that entered
/// or left it. A number that left stays until `snap.closed` answers for it.
fn follow_open(
    t: &Target,
    page: &[&GhIssue],
    snap: &Snapshot,
    carried: &mut BTreeMap<String, Vec<u64>>,
    changed: &mut Topics,
) {
    let mut open: Vec<u64> = page.iter().map(|i| i.number).collect();
    if let Some(before) = carried.get(&t.slug) {
        let mut say = |number: u64,
                       state: &str,
                       reason: &str,
                       commit: &str,
                       pr: Option<u64>,
                       at: u64| {
            changed.insert(format!("issue/{}/{number}", t.bead_repo), serde_json::json!({ "state": state, "reason": reason, "commit": commit, "pr": pr, "at": at }));
        };
        for issue in page.iter().filter(|i| !before.contains(&i.number)) {
            let (state, reason) = if issue.reopened {
                ("REOPENED", "reopened")
            } else {
                ("OPEN", "")
            };
            say(issue.number, state, reason, "", None, snap.now);
        }
        for &number in before
            .iter()
            .filter(|n| !page.iter().any(|i| i.number == **n))
        {
            match snap
                .closed
                .iter()
                .find(|c| c.slug == t.slug && c.number == number)
            {
                None => open.push(number),
                Some(c) if c.gone => {}
                Some(c) => say(number, "CLOSED", &c.reason, &c.commit, c.pr, c.at),
            }
        }
        open.sort_unstable();
    }
    carried.insert(t.slug.clone(), open);
}

pub(crate) fn publication(changed: &Topics, now: u64) -> Option<Act> {
    let input = serde_json::to_string(changed).unwrap_or_default();
    (!changed.is_empty()).then(|| {
        Act {
            name: PUBLISH,
            key: format!("{NAME}:publish:{now}:{:016x}", conditions::fnv1a(&input)),
            input,
            deadline_ms: NOTE_DEADLINE_MS,
        }
    })
}

/// The post-check `logic::ingest_repo` ran after filing, run on the next tick's snapshot: every
/// work bead that carries no `scope` label, which no rune can claim. A settled bead needs no
/// claim.
pub fn unclaimable(snap: &Snapshot, scope: &str) -> Vec<String> {
    snap.store
        .iter()
        .filter(|k| {
            k.ext_ref.starts_with("github:")
                && text::in_flight(&[(k.id.clone(), k.state.clone(), k.updated_at)]).is_some()
                && !k.labels.iter().any(|l| l == scope)
        })
        .map(|k| format!("{} {}", k.id, k.ext_ref))
        .collect()
}

/// What the topics hold after a pass over `snap` whose decision `refused`, with `left` the
/// unclaimable beads and the line that names them; `next` is the carry that decision left. A halted
/// pass judges nothing, so it ends nothing.
pub(crate) fn standing(
    watch: &Watching,
    snap: &Snapshot,
    refused: Option<&str>,
    left: Option<(&[String], &str)>,
    next: &Carry,
) -> Vec<Standing> {
    if snap.halted {
        return watch.held.clone();
    }
    let bad_root = snap.targets.iter().find(|t| !t.root_ok);
    let mut held: Vec<Standing> = refused
        .iter()
        .map(|line| match bad_root {
            Some(t) => {
                let subject = if t.bead_repo.is_empty() {
                    &t.slug
                } else {
                    &t.bead_repo
                };
                watch.kept(&format!("root/{subject}"), subject, || line.to_string())
            }
            None => watch.kept("rate-limit", "all", || line.to_string()),
        })
        .collect();
    let fetched = bad_root.is_none()
        && !snap.offline
        && snap.pages.values().any(|p| matches!(p, Pages::Issues(_)));
    if !fetched && !held.iter().any(|h| h.id == "rate-limit") {
        held.extend(watch.find("rate-limit", "all").cloned());
    }
    held.extend(held_backlogs(watch, snap, &next.seen));
    held.extend(refused_filings(&next.refused));
    held.extend(left.map(|(beads, line)| {
        watch.kept(
            &conditions::digest_id("unclaimable/", &beads.join(",")),
            "all",
            || line.to_string(),
        )
    }));
    held
}

/// One condition per unread slug whose bead repo has no `existing-issues` choice. A pass that
/// got no page for it leaves the held one standing.
fn held_backlogs(
    watch: &Watching,
    snap: &Snapshot,
    seen: &BTreeMap<String, Vec<u64>>,
) -> Vec<Standing> {
    let waiting = snap
        .targets
        .iter()
        .filter(|t| t.root_ok && t.existing_issues.is_none() && !seen.contains_key(&t.slug));
    waiting.filter_map(|t| {
        let id = format!("backlog/{}", t.slug);
        let Some(Pages::Issues(issues)) = snap.pages.get(&t.slug) else {
            return watch.find(&id, &t.bead_repo).cloned();
        };
        let open = issues.iter().filter(|i| !i.is_pr).count();
        let line = keeping_the_end(refusal(&format!("{open} open issue(s) of {} wait on a choice, none read or recorded — set it with {}", t.slug, text::set_choice_command(&t.bead_repo))));
        Some(Standing { id, subject: t.bead_repo.clone(), line })
    }).collect()
}

/// One condition per bead repo with refused filings. Built from carried facts alone, so it moves
/// only when the set of refs does; `watch.kept` would go on naming the old set.
fn refused_filings(unfiled: &BTreeMap<String, Refusal>) -> Vec<Standing> {
    let mut by_repo: BTreeMap<&str, Vec<(&str, &Refusal)>> = BTreeMap::new();
    for (ext_ref, r) in unfiled {
        by_repo.entry(&r.bead_repo).or_default().push((ext_ref, r));
    }
    by_repo
        .into_iter()
        .filter_map(|(repo, filings)| {
            let (_, first) = filings.iter().min_by_key(|(ext_ref, r)| (r.at, *ext_ref))?;
            let refs = filings.iter().map(|f| f.0).collect::<Vec<_>>().join(", ");
            let line = keeping_the_end(refusal(&format!("cannot file {refs}: {}", first.why)));
            Some(Standing {
                id: format!("refused/{repo}"),
                subject: repo.to_string(),
                line,
            })
        })
        .collect()
}

/// `line` inside the topics' line bound, losing its middle: a refusal names its exit last.
pub(crate) fn keeping_the_end(line: String) -> String {
    const END: usize = 400;
    const GAP: &str = " … ";
    if line.len() <= conditions::LINE_BYTES {
        return line;
    }
    let head = line.floor_char_boundary(conditions::LINE_BYTES - END - GAP.len());
    let tail = line.ceil_char_boundary(line.len() - END);
    format!("{}{GAP}{}", &line[..head], &line[tail..])
}

/// How long after this pass the next must run for something it left undone, or none: the reset a
/// rate-limited answer names (a retry spacing when it names none or one already past), the alarm
/// 3 h after the last good read until it has been raised, a failed read, and a carried-open
/// number the page lacks and no answer settled.
pub(crate) fn look_after_ms(next: &Carry, snap: &Snapshot, alarmed: bool) -> Option<u64> {
    let mut waits = vec![];
    for t in &snap.targets {
        match snap.pages.get(&t.slug) {
            Some(Pages::RateLimited { reset }) => {
                waits.push(if *reset > snap.now {
                    (reset - snap.now) * 1_000
                } else {
                    RETRY_MS
                });
                let last = next.last_ok_hour.map(|h| h * HOUR_S);
                if let Some(last) = last.filter(|_| !alarmed) {
                    waits.push(
                        (last + text::RATE_LIMIT_ALARM_SECS as u64 + 1)
                            .saturating_sub(snap.now)
                            .max(1)
                            * 1_000,
                    );
                }
            }
            Some(Pages::Error(_)) => waits.push(RETRY_MS),
            Some(Pages::Issues(page))
                if next.open.get(&t.slug).is_some_and(|open| {
                    open.iter().any(|n| !page.iter().any(|i| i.number == *n))
                }) =>
            {
                waits.push(RETRY_MS)
            }
            Some(Pages::Issues(_)) => {}
            None => {}
        }
    }
    waits.into_iter().min()
}

/// `look_at` once a retry is asked for at `at`: the earlier of it and a due still ahead.
pub(crate) fn retry_by(carry: &Carry, now: u64, at: u64) -> Option<u64> {
    Some(
        carry
            .look_at
            .filter(|due| *due > now)
            .map_or(at, |due| due.min(at)),
    )
}

/// Topic to payload.
pub(crate) type Topics = BTreeMap<String, serde_json::Value>;
