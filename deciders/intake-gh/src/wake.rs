//! A turn of the decision: what wakes it, what an answer to a request makes of the carry, and the
//! effects asked for from a judged snapshot.

use std::collections::{BTreeMap, BTreeSet};

use conditions::resend;
use decider::{
    retry_at_ms, Asked, Decision, Effect, Input, Outcome, Request, LOOK_DELIVERY,
};

use super::judge::{
    given_up, keeping_the_end, limit_after_ms, publication, standing, unclaimable, Topics, UNREAD,
};
use super::text::BeadFact;
use super::{
    not_created, Act, Awaiting, Carry, Close, Config, DoorRefused, Failing, Filing, GhIssue, Note, ObserveIn,
    Pages, Pinned, Refusal, Snapshot, Told, CLOSE_PROMOTED, FILE_WORK, LIFECYCLE, NAME, NOTE_SEEN, NO_IDS,
    OBSERVE, OBSERVE_DEADLINE_MS, OBSERVE_FAILING, PUBLISH,
};

type In<'a> = Input<'a, Carry, Config>;

/// The key prefix of a forge change a wake carries.
const FORGE_KEY_PREFIX: &str = "forge:";

pub fn unchanged(input: &In) -> Decision<Carry> {
    Decision {
        effects: vec![],
        carry: input.carried.clone(),
        next_wake_ms: None,
    }
}

/// The lifecycle rows the declared read printed: (id, state, last write in epoch seconds). A row
/// whose stamp does not read is never older than a reopen.
fn rows_of(printed: &str) -> Result<Vec<BeadFact>, String> {
    let v: serde_json::Value =
        serde_json::from_str(printed).map_err(|e| format!("{LIFECYCLE} is not JSON: {e}"))?;
    let rows = v.as_array().ok_or_else(|| format!("{LIFECYCLE} is no list"))?;
    Ok(rows
        .iter()
        .filter_map(|r| {
            let stamp = &r["updated_at"];
            let at = stamp
                .as_u64()
                .or_else(|| stamp.as_str().and_then(|t| t.parse().ok()))
                .unwrap_or(u64::MAX);
            Some((r["bead_id"].as_str()?.to_string(), r["state"].as_str()?.to_string(), at))
        })
        .collect())
}

/// The lifecycle rows this turn was given, or `None` when the read did not answer.
fn rows_given(input: &In) -> Option<Vec<BeadFact>> {
    input.facts.ok()?.read(LIFECYCLE).and_then(rows_of).ok()
}

/// The issue a work ref names.
fn issue_of(ext_ref: &str) -> Option<(String, u64)> {
    let (slug, number) = ext_ref.strip_prefix("github:")?.rsplit_once('#')?;
    Some((slug.to_string(), number.parse().ok()?))
}

/// The deadline of the read still out: past it, an unanswered ask holds nothing back.
fn read_out(carry: &Carry, now_ms: u64) -> Option<u64> {
    let deadline = carry.reading?.saturating_add(OBSERVE_DEADLINE_MS);
    (now_ms < deadline).then_some(deadline)
}

/// The earliest due to arm: one still ahead, or, for one reached that a read still out holds
/// back, that read's deadline.
fn armed(carry: &Carry, now_ms: u64) -> Option<u64> {
    let out = read_out(carry, now_ms);
    [carry.look_at, carry.owed_at]
        .into_iter()
        .flatten()
        .filter_map(|due| if due > now_ms { Some(due) } else { out })
        .min()
}

/// Nothing asked: `carry`, and the due still ahead.
fn waiting(input: &In, carry: Carry) -> Decision<Carry> {
    Decision {
        effects: vec![],
        next_wake_ms: armed(&carry, input.now_ms),
        carry,
    }
}

/// Counts a failed try of the read `key`, and gives it its retry's due while one is left.
fn record_failure(
    failing: &mut BTreeMap<String, Failing>,
    key: &str,
    bead_repo: &str,
    why: &str,
    now_ms: u64,
) {
    let held = failing.entry(key.to_string()).or_insert_with(|| Failing {
        bead_repo: bead_repo.to_string(),
        since: now_ms / 1_000,
        why: why.to_string(),
        ..Failing::default()
    });
    held.count = held.count.saturating_add(1);
    held.due = retry_at_ms(held.count, now_ms);
}

/// The repository a failing read's key is of: a slug, or an issue of one.
fn repository_of(key: &str) -> &str {
    key.split_once('#').map_or(key, |(slug, _)| slug)
}

/// The repositories a retry still holds: by their page's, or, where no page is failing, by an
/// issue's still ahead.
fn retrying(failing: &BTreeMap<String, Failing>, now_ms: u64) -> BTreeSet<String> {
    failing
        .iter()
        .filter(|(k, f)| match k.split_once('#') {
            None => k.contains('/') && f.due.is_some(),
            Some((slug, _)) => !failing.contains_key(slug) && f.due.is_some_and(|d| d > now_ms),
        })
        .map(|(k, _)| repository_of(k).to_string())
        .collect()
}

/// The keys of the reads whose retries are spent.
fn spent(failing: &BTreeMap<String, Failing>) -> impl Iterator<Item = &str> {
    failing.iter().filter(|(_, f)| f.due.is_none()).map(|(k, _)| k.as_str())
}

/// The earliest due still ahead that the rate limit or a failed read waits on.
fn due_of(carry: &Carry, now_ms: u64) -> Option<u64> {
    carry
        .failing
        .values()
        .filter_map(|f| f.due)
        .chain(carry.limit_at)
        .filter(|at| *at > now_ms)
        .min()
}

/// A read that got no answer. `tried` is whether a delivery or a due asked for it: any other turn
/// finds it failing still and spends no retry.
fn failed(input: &In, mut carry: Carry, key: &str, why: &str, tried: bool) -> Decision<Carry> {
    if !tried && carry.failing.contains_key(key) {
        return waiting(input, carry);
    }
    record_failure(&mut carry.failing, key, "", why, input.now_ms);
    carry.look_at = due_of(&carry, input.now_ms);
    let mut held = carry.watch.held.clone();
    held.retain(|h| !h.id.starts_with(UNREAD));
    held.extend(given_up(&carry.watch, &carry.failing));
    let published = carry.watch.pass(NAME, held, input.now_ms);
    Decision {
        effects: published.map(Effect::Publish).into_iter().collect(),
        next_wake_ms: armed(&carry, input.now_ms),
        carry,
    }
}

pub fn woke(input: &In) -> Decision<Carry> {
    let mut carry = input.carried.clone();
    // A due is taken once: the wakes heard while its read is out ask offline.
    let reading = read_out(&carry, input.now_ms).is_some();
    let reached = |due: Option<u64>| !reading && due.is_some_and(|due| due <= input.now_ms);
    // A look reads what no due will: each read whose retries are spent.
    let looked = input.delivered.iter().any(|d| d == LOOK_DELIVERY);
    let whole = reached(carry.look_at)
        || (looked && spent(&carry.failing).any(|k| k == OBSERVE_FAILING));
    let mut delivered: BTreeSet<String> = BTreeSet::new();
    for key in input.delivered {
        let Some((_, rest)) = key.strip_prefix(FORGE_KEY_PREFIX).and_then(|k| k.split_once(':'))
        else {
            continue;
        };
        match rest.split_once('#') {
            None => {
                delivered.insert(rest.to_string());
            }
            Some((repository, issue)) => await_issue(&mut carry, repository, issue),
        }
    }
    if looked {
        delivered.extend(
            spent(&carry.failing)
                .filter(|k| k.contains('/'))
                .map(|k| repository_of(k).to_string()),
        );
    }
    let catch_up = !whole && reached(carry.owed_at);
    let cause = whole || catch_up || !delivered.is_empty();
    if cause {
        carry.owed_at = None;
    }
    let ask = ObserveIn {
        cfg: input.config.0.clone(),
        seen: carry.seen.clone(),
        untrusted: carry.untrusted.clone(),
        open: carry.open.clone(),
        offline: !whole,
        catch_up,
        delivered,
        owed: retrying(&carry.failing, input.now_ms),
        spent: spent(&carry.failing)
            .filter(|k| k.contains('/') && !k.contains('#'))
            .map(str::to_string)
            .collect(),
        no_start: carry.failing.get(OBSERVE_FAILING).is_some_and(|f| f.due.is_some()),
        given_up: spent(&carry.failing).any(|k| k == OBSERVE_FAILING),
        rows: rows_given(input).unwrap_or_default(),
        awaiting: carry.awaiting.clone(),
    };
    let body = conditions::asked_with(
        serde_json::to_value(&ask).unwrap_or_default(),
        NAME,
        &carry.watch.published,
    );
    // Armed before this ask is marked: the due it takes is not one it holds back.
    let next_wake_ms = armed(&carry, input.now_ms);
    if cause {
        carry.reading = Some(input.now_ms);
    }
    Decision {
        next_wake_ms,
        effects: vec![Effect::Probe(Request {
            name: OBSERVE.into(),
            key: OBSERVE.into(),
            input: body,
            deadline_ms: OBSERVE_DEADLINE_MS,
        })],
        carry,
    }
}

/// Awaits what `issue`, a key's `<number>:<action>`, says of `repository`. A new saying has its
/// retries to spend afresh.
fn await_issue(carry: &mut Carry, repository: &str, issue: &str) {
    let Some((number, told)) = issue.split_once(':').and_then(|(n, action)| {
        let told = serde_json::from_value::<Told>(action.into()).ok()?;
        Some((n.parse::<u64>().ok()?, told))
    }) else {
        return;
    };
    let issues = carry.awaiting.entry(repository.to_string()).or_default();
    if issues.insert(number, told) != Some(told) {
        let key = format!("{repository}#{number}");
        carry.failing.retain(|k, _| !k.eq_ignore_ascii_case(&key));
    }
}

/// What is awaited of issue `number` of `slug`.
fn awaited(awaiting: &Awaiting, slug: &str, number: u64) -> Option<Told> {
    awaiting
        .iter()
        .filter(|(repository, _)| repository.eq_ignore_ascii_case(slug))
        .find_map(|(_, issues)| issues.get(&number).copied())
}

/// Ends the wait for each issue the read agrees on, and counts a try of each it does not: once
/// when first seen to disagree, then once for each due reached.
fn await_agreement(next: &mut Carry, snap: &Snapshot, now_ms: u64) {
    let count = |next: &mut Carry, key: String, bead_repo: &str, why: &str| {
        if next.failing.get(&key).is_none_or(|f| f.due.is_some_and(|due| due <= now_ms)) {
            record_failure(&mut next.failing, &key, bead_repo, why, now_ms);
        }
    };
    next.awaiting
        .retain(|r, _| snap.targets.iter().any(|t| t.slug.eq_ignore_ascii_case(r)));
    for t in snap.targets.iter().filter(|t| t.root_ok && snap.was_read(&t.slug)) {
        if !matches!(snap.pages.get(&t.slug), Some(Pages::Issues(_))) {
            continue;
        }
        let waited: Vec<(u64, Told)> = next
            .awaiting
            .iter()
            .filter(|(r, _)| r.eq_ignore_ascii_case(&t.slug))
            .flat_map(|(_, issues)| issues.iter().map(|(n, told)| (*n, *told)))
            .collect();
        for (number, told) in waited {
            let key = format!("{}#{number}", t.slug);
            let looked = snap
                .looked
                .iter()
                .find(|l| l.slug == t.slug && l.number == number && l.told == told);
            match looked.map(|l| l.lag.as_deref()) {
                Some(None) => {
                    for (r, issues) in next.awaiting.iter_mut() {
                        if r.eq_ignore_ascii_case(&t.slug) {
                            issues.remove(&number);
                        }
                    }
                    // A departed issue not yet settled keeps its own count.
                    if !snap.unsettled.iter().any(|u| u.slug == t.slug && u.number == number) {
                        next.failing.remove(&key);
                    }
                }
                Some(Some(why)) => {
                    // A retry armed before any read looked holds a placeholder reason.
                    if let Some(failing) = next.failing.get_mut(&key) {
                        failing.why = why.to_string();
                    }
                    count(next, key, &t.bead_repo, why);
                }
                // Told while this read was out: its own read may never come.
                None => {
                    if !next.failing.contains_key(&key) {
                        count(next, key, &t.bead_repo, "told of it, and no read has looked");
                    }
                }
            }
        }
    }
    next.awaiting.retain(|_, issues| !issues.is_empty());
}

/// Whether the observe asked with `input` had a cause to read GitHub.
fn asked_to_read(input: &str) -> bool {
    !serde_json::from_str::<ObserveIn>(input)
        .is_ok_and(|ask| ask.offline && !ask.catch_up && ask.delivered.is_empty())
}

pub fn answered(input: &In, asked: &Asked, outcome: &Outcome) -> Decision<Carry> {
    let read_ended = asked.name == OBSERVE && asked_to_read(&asked.input);
    let mut carry = input.carried.clone();
    if read_ended {
        carry.reading = None;
        // An owed due standing now waited on this read; its answer says afresh what is owed.
        carry.owed_at = None;
    }
    let input = &Input {
        carried: &carry,
        ..*input
    };
    let carry = input.carried;
    if let Some((ext_ref, refusal)) = refusal_of(asked, outcome, input.now_ms) {
        let mut next = carry.clone();
        record(&mut next.refused, ext_ref, refusal);
        // A newly held refusal is said by the next pass, which nothing else may bring.
        let fresh = next.refused != carry.refused;
        let mut decided = waiting(input, next);
        if fresh {
            decided.next_wake_ms = Some(input.now_ms);
        }
        return decided;
    }
    let lost = matches!(outcome, Outcome::TimedOut { lost_at_restart: true });
    match (asked.name.as_str(), outcome) {
        (PUBLISH, _) if lost => serde_json::from_str::<Topics>(&asked.input)
            .ok()
            .and_then(|topics| publication(&topics, input.now_ms))
            .map(|act| Decision {
                effects: vec![request(&act)],
                carry: carry.clone(),
                next_wake_ms: None,
            })
            .unwrap_or_else(|| unchanged(input)),
        (decider::PUBLISH, _) if lost => Decision {
            effects: serde_json::from_str(&asked.input)
                .ok()
                .and_then(|lost| resend(&lost, &carry.watch.published))
                .map(Effect::Publish)
                .into_iter()
                .collect(),
            carry: carry.clone(),
            next_wake_ms: None,
        },
        // The restart reset what the observe has read, so only a retry's due needs arming again.
        (OBSERVE, _) if lost => {
            let mut next = carry.clone();
            if read_ended && next.look_at.is_some_and(|due| due <= input.now_ms) {
                next.look_at = Some(input.now_ms + 1);
            }
            waiting(input, next)
        }
        (OBSERVE, Outcome::Succeeded(body)) => match serde_json::from_str::<Snapshot>(body) {
            Ok(snap) => judged(input, &snap),
            Err(_) => unchanged(input),
        },
        (OBSERVE, Outcome::Failed(why)) => {
            let why = format!("{OBSERVE} failed: {why}");
            failed(input, carry.clone(), OBSERVE_FAILING, &why, asked_to_read(&asked.input))
        }
        (OBSERVE, Outcome::TimedOut { lost_at_restart: false }) => {
            let why = format!("{OBSERVE} gave no answer within {OBSERVE_DEADLINE_MS} ms");
            failed(input, carry.clone(), OBSERVE_FAILING, &why, asked_to_read(&asked.input))
        }
        (_, Outcome::Failed(_) | Outcome::TimedOut { lost_at_restart: false }) => {
            waiting(input, carry.clone())
        }
        _ => unchanged(input),
    }
}

/// Moves `next`'s failing reads and rate-limit due on by what a pass that asked GitHub read.
fn retries(next: &mut Carry, snap: &Snapshot, alarmed: bool, now_ms: u64) {
    next.failing
        .retain(|k, _| k == LIFECYCLE || snap.targets.iter().any(|t| t.slug == repository_of(k)));
    next.failing.remove(OBSERVE_FAILING);
    let reset_ahead = snap
        .pages
        .values()
        .any(|p| matches!(p, Pages::RateLimited { reset } if *reset > snap.now));
    for t in snap.targets.iter().filter(|t| snap.was_read(&t.slug)) {
        let why = match snap.pages.get(&t.slug) {
            Some(Pages::Issues(page)) => {
                next.failing.remove(&t.slug);
                // A refused target's carry is not followed, so none of its issues departed.
                if t.root_ok {
                    unsettled_issues(next, snap, &t.slug, &t.bead_repo, page, now_ms);
                }
                continue;
            }
            Some(Pages::Error(why)) => why.clone(),
            Some(Pages::RateLimited { reset }) if *reset <= snap.now => {
                "rate limited, naming no reset still ahead".to_string()
            }
            // The read stopped before a slug whose due is spent: without a new one it has none.
            None if !reset_ahead
                && next.failing.get(&t.slug).is_some_and(|f| f.due.is_some_and(|d| d <= now_ms)) =>
            {
                "not reached: the read stopped at another repository's rate limit".to_string()
            }
            _ => continue,
        };
        record_failure(&mut next.failing, &t.slug, &t.bead_repo, &why, now_ms);
    }
    next.limit_at = limit_after_ms(next, snap, alarmed)
        .map(|ms| now_ms + ms)
        .or(next.limit_at.filter(|_| snap.offline));
}

/// Counts a failed try of each departed issue of `slug` the carry still holds open, under the
/// issue's own key: the page was read, so the repository is not failing.
fn unsettled_issues(
    next: &mut Carry,
    snap: &Snapshot,
    slug: &str,
    bead_repo: &str,
    page: &[GhIssue],
    now_ms: u64,
) {
    let left: BTreeMap<String, u64> = next
        .open
        .get(slug)
        .into_iter()
        .flatten()
        .filter(|n| !page.iter().any(|i| i.number == **n))
        .map(|n| (format!("{slug}#{n}"), *n))
        .collect();
    next.failing.retain(|k, _| {
        k.split_once('#').is_none_or(|(of, n)| {
            of != slug
                || left.contains_key(k)
                || n.parse().is_ok_and(|n| awaited(&next.awaiting, of, n).is_some())
        })
    });
    for (key, number) in left {
        let unasked = format!("not asked: the probe was not handed #{number} as open");
        record_failure(&mut next.failing, &key, bead_repo, &unasked, now_ms);
        // One the probe was not handed keeps the last reason heard.
        let heard = snap
            .unsettled
            .iter()
            .find(|u| u.slug == slug && u.number == number);
        if let (Some(held), Some(u)) = (next.failing.get_mut(&key), heard) {
            held.why = u.why.clone();
        }
    }
}

fn request(act: &Act) -> Effect {
    Effect::Request(Request {
        name: act.name.into(),
        key: act.key.clone(),
        input: act.input.clone(),
        deadline_ms: act.deadline_ms,
    })
}

/// The decision over what the observe read.
fn judged(input: &In, snap: &Snapshot) -> Decision<Carry> {
    let carry = input.carried;
    let rows = rows_given(input);
    let snap = &with_rows(snap, rows.as_deref());
    let (mut next, acts, refused) = super::judge(carry, snap);
    let idle = snap.halted || snap.targets.is_empty();
    let asked_github = !idle && (!snap.offline || !snap.read.is_empty());
    if asked_github {
        retries(&mut next, snap, refused.is_some(), input.now_ms);
        await_agreement(&mut next, snap, input.now_ms);
    }
    let (asking, uncovered) = asking_of(snap, &carry.asking);
    next.asking = asking;
    let out = read_out(&next, input.now_ms);
    let mut moved = asked_github;
    if rows.is_some() || next.asking == NO_IDS {
        moved |= next.failing.remove(LIFECYCLE).is_some();
    } else if !snap.offline || !next.failing.contains_key(LIFECYCLE) {
        let why = "the lifecycle rows of a reopened issue's beads were not read";
        record_failure(&mut next.failing, LIFECYCLE, "", why, input.now_ms);
        moved = true;
    }
    if moved {
        next.look_at = due_of(&next, input.now_ms);
        // A retry that fell due while a catch-up was out has not been tried.
        let passed = carry.look_at.is_some_and(|due| due <= input.now_ms);
        if snap.offline && passed {
            next.look_at = if out.is_some() { carry.look_at } else { Some(input.now_ms + 1) };
        }
    }
    // The read the observe owes is made by the run of its own due, never by the run that asked.
    if snap.owes && next.owed_at.is_none() {
        next.owed_at = Some(out.unwrap_or(input.now_ms + 1));
    }
    let scope = input
        .config
        .0
        .get("SPIRA_SCOPE_LABEL")
        .map(String::as_str)
        .unwrap_or("");
    let left = if scope.is_empty() || snap.halted {
        vec![]
    } else {
        unclaimable(snap, scope)
    };
    let unclaimed = (!left.is_empty()).then(|| {
        format!(
            "gh-intake: {} work bead(s) carry no {scope} label and no rune can claim them: {}",
            left.len(),
            left.join(", ")
        )
    });
    let held = standing(
        &carry.watch,
        snap,
        refused.as_deref(),
        unclaimed.as_deref().map(|line| (left.as_slice(), line)),
        &next,
    );
    let published = next.watch.pass(NAME, held, input.now_ms);
    let mut effects: Vec<Effect> = acts
        .iter()
        .map(|a| match a.name {
            PUBLISH => request(a),
            NOTE_SEEN => serde_json::from_str::<Note>(&a.input).map_or_else(
                |_| request(a),
                |n| {
                    Effect::Request(Request::store_call_with_body(
                        &a.key,
                        &["content", "note", &n.id, "--stdin", "--writer", "intake-gh"],
                        &n.text,
                        a.deadline_ms,
                    ))
                },
            ),
            CLOSE_PROMOTED => serde_json::from_str::<Close>(&a.input).map_or_else(
                |_| request(a),
                |c| {
                    Effect::Request(Request::store_call_with_body(
                        &a.key,
                        &["close", &c.id, "--reason-file", "-", "--actor", "gh-intake"],
                        &c.reason,
                        a.deadline_ms,
                    ))
                },
            ),
            _ => request(&Act {
                input: serde_json::json!({ "cfg": input.config.0, "act": serde_json::from_str::<serde_json::Value>(&a.input).unwrap_or_default() }).to_string(),
                ..a.clone()
            }),
        })
        .collect();
    effects.extend(published.map(Effect::Publish));
    let only_asking = Carry { asking: carry.asking.clone(), ..next.clone() } == *carry;
    if only_asking && next.asking != carry.asking {
        effects.push(Effect::CarryUnjournaled);
    }
    Decision {
        effects,
        // A row not yet read is asked at once, offline: no due of `look_at` is reached by it.
        next_wake_ms: if uncovered {
            Some(input.now_ms)
        } else {
            // A due passed while a read is out waits for its answer, or else its deadline.
            let look = next.look_at.and_then(|at| match out {
                _ if at > input.now_ms => Some(at),
                Some(deadline) => Some(deadline),
                None => (!idle).then_some(at),
            });
            [look, next.owed_at].into_iter().flatten().min()
        },
        carry: next,
    }
}

/// The snapshot with each work bead's state and last write put on it from the declared read; a
/// bead the read holds no row for has none. Unchanged when the read did not answer.
fn with_rows(snap: &Snapshot, rows: Option<&[BeadFact]>) -> Snapshot {
    let mut snap = snap.clone();
    let Some(rows) = rows else { return snap };
    for k in snap.store.iter_mut().filter(|k| k.ext_ref.starts_with("github:")) {
        let (state, at) = rows
            .iter()
            .find(|(id, ..)| *id == k.id)
            .map_or((String::new(), 0), |(_, state, at)| (state.clone(), *at));
        (k.state, k.updated_at) = (state, at);
    }
    snap
}

/// The ids the next turn's read asks for: every work bead of an issue the pages show reopened;
/// and whether any is one the turn's own read did not ask for.
fn asking_of(snap: &Snapshot, asked: &str) -> (String, bool) {
    let reopened: BTreeSet<(&str, u64)> = snap
        .pages
        .iter()
        .filter_map(|(slug, pages)| match pages {
            Pages::Issues(issues) => Some((slug.as_str(), issues)),
            _ => None,
        })
        .flat_map(|(slug, issues)| issues.iter().filter(|i| i.reopened).map(move |i| (slug, i.number)))
        .collect();
    let want: BTreeSet<&str> = snap
        .store
        .iter()
        .filter(|k| issue_of(&k.ext_ref).is_some_and(|(slug, n)| reopened.contains(&(slug.as_str(), n))))
        .map(|k| k.id.as_str())
        .collect();
    let held: BTreeSet<&str> = asked.split(',').filter(|i| *i != NO_IDS).collect();
    let uncovered = !want.is_subset(&held);
    let ids = want.into_iter().collect::<Vec<_>>().join(",");
    (if ids.is_empty() { NO_IDS.to_string() } else { ids }, uncovered)
}

/// The ref and refusal an answer to a filing brings: a filing the door refused, or a `file_work`
/// that failed.
fn refusal_of(asked: &Asked, outcome: &Outcome, at: u64) -> Option<(String, Refusal)> {
    let (door, body) = match outcome {
        Outcome::Succeeded(body) => (true, body),
        Outcome::Failed(body) if asked.name == FILE_WORK => (false, body),
        _ => return None,
    };
    let filing = serde_json::from_str::<Pinned<Filing>>(&asked.input).ok()?.act;
    let why = if door {
        not_created(
            &filing.ext_ref,
            &serde_json::from_str::<DoorRefused>(body).ok()?.refused,
        )
    } else {
        body.clone()
    };
    Some((
        filing.ext_ref,
        Refusal {
            bead_repo: filing.bead_repo,
            why: keeping_the_end(why),
            at,
            door,
        },
    ))
}

/// The first text heard stands, so one that varies between ticks publishes nothing; only a door
/// refusal replaces an error that was none, since the refusal names the exit.
fn record(refused: &mut BTreeMap<String, Refusal>, ext_ref: String, new: Refusal) {
    let held = refused.entry(ext_ref).or_insert_with(|| new.clone());
    held.bead_repo = new.bead_repo;
    if new.door && !held.door {
        held.why = new.why;
        held.door = true;
    }
}

