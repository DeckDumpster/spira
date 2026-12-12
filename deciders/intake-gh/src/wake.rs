//! A turn of the decision: what wakes it, what an answer to a request makes of the carry, and the
//! effects asked for from a judged snapshot.

use std::collections::{BTreeMap, BTreeSet};

use conditions::resend;
use decider::{Asked, Decision, Effect, Input, Outcome, Request};

use super::judge::{keeping_the_end, publication, retry_by, standing, unclaimable, Topics};
use super::text::{in_flight, BeadFact};
use super::{
    not_created, Act, Carry, Close, Config, DoorRefused, Filing, Note, ObserveIn, Pages, Pinned, Ref, Refusal, Settled, Snapshot, CLOSE_PROMOTED, FILE_WORK, LIFECYCLE, NAME, NO_IDS, NOTE_SEEN, OBSERVE,
    OBSERVE_DEADLINE_MS, PUBLISH, REFS,
};

type In<'a> = Input<'a, Carry, Config>;

/// The key prefix of a store change a wake carries.
const STORE_KEY_PREFIX: &str = "store:";
/// The key of more store changes than a wake names.
const STORE_KEYS_OVERFLOW: &str = "store:*";

pub fn unchanged(input: &In) -> Decision<Carry> {
    Decision {
        effects: vec![],
        carry: input.carried.clone(),
        next_wake_ms: None,
    }
}

/// Whether the run was woken by a change in the store and by nothing else: no delivery, due or
/// restart came with it.
fn store_only(delivered: &[String]) -> bool {
    !delivered.is_empty()
        && delivered
            .iter()
            .all(|k| k.starts_with(STORE_KEY_PREFIX) && k != STORE_KEYS_OVERFLOW)
}

/// The store's GitHub refs, from what the declared read printed: a bare list, or the `items` of
/// a `plan items` answer.
fn refs_of(printed: &str) -> Result<Vec<Ref>, String> {
    let v: serde_json::Value =
        serde_json::from_str(printed).map_err(|e| format!("{REFS} is not JSON: {e}"))?;
    let rows = match &v {
        serde_json::Value::Array(rows) => rows,
        other => match other.get("items") {
            Some(serde_json::Value::Array(rows)) => rows,
            _ => return Err(format!("{REFS} is no item list")),
        },
    };
    let text = |r: &serde_json::Value, k: &str| r[k].as_str().unwrap_or_default().to_string();
    Ok(rows
        .iter()
        .map(|r| Ref {
            id: text(r, "id"),
            ext_ref: text(r, "external_ref"),
            labels: r["labels"]
                .as_array()
                .map(|a| a.iter().filter_map(|l| l.as_str().map(String::from)).collect())
                .unwrap_or_default(),
        })
        .filter(|r| r.ext_ref.starts_with("github:") || r.ext_ref.starts_with("github-untrusted:"))
        .collect())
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

/// The issues whose work beads the rows show all terminal.
fn settled(refs: &[Ref], rows: &[BeadFact]) -> Vec<Settled> {
    let mut beads: BTreeMap<(String, u64), Vec<BeadFact>> = BTreeMap::new();
    for r in refs {
        let Some(issue) = issue_of(&r.ext_ref) else { continue };
        let row = rows.iter().find(|(id, ..)| *id == r.id);
        beads.entry(issue).or_default().push(row.cloned().unwrap_or((r.id.clone(), String::new(), 0)));
    }
    beads
        .into_iter()
        .filter(|(_, facts)| in_flight(facts).is_none())
        .map(|((slug, number), facts)| Settled {
            slug,
            number,
            last_write: facts.iter().map(|b| b.2).max().unwrap_or(0),
        })
        .collect()
}

/// The carry marked as owing a read, so that the next cause reads GitHub and not only the store;
/// it arms nothing but a due still ahead.
fn retrying(input: &In, carry: Carry) -> Decision<Carry> {
    let next = Carry {
        look_at: retry_by(input.carried, input.now_ms, input.now_ms),
        ..carry
    };
    Decision {
        effects: vec![],
        next_wake_ms: input.carried.look_at.filter(|due| *due > input.now_ms),
        carry: next,
    }
}

pub fn woke(input: &In) -> Decision<Carry> {
    let carry = input.carried;
    let refs = input
        .facts
        .map_err(str::to_string)
        .and_then(|f| f.read(REFS).and_then(refs_of));
    let Ok(refs) = refs else {
        return retrying(input, carry.clone());
    };
    let offline = store_only(input.delivered) && !carry.look_at.is_some_and(|due| due <= input.now_ms);
    let ask = ObserveIn {
        cfg: input.config.0.clone(),
        seen: carry.seen.clone(),
        untrusted: carry.untrusted.clone(),
        open: carry.open.clone(),
        offline,
        settled: rows_given(input).map_or(vec![], |rows| settled(&refs, &rows)),
        refs,
    };
    let body = conditions::asked_with(
        serde_json::to_value(&ask).unwrap_or_default(),
        NAME,
        &carry.watch.published,
    );
    Decision {
        effects: vec![Effect::Probe(Request {
            name: OBSERVE.into(),
            key: OBSERVE.into(),
            input: body,
            deadline_ms: OBSERVE_DEADLINE_MS,
        })],
        carry: carry.clone(),
        next_wake_ms: None,
    }
}

pub fn answered(input: &In, asked: &Asked, outcome: &Outcome) -> Decision<Carry> {
    let carry = input.carried;
    if let Some((ext_ref, refusal)) = refusal_of(asked, outcome, input.now_ms) {
        let mut next = carry.clone();
        record(&mut next.refused, ext_ref, refusal);
        return retrying(input, next);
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
        (OBSERVE, Outcome::Succeeded(body)) => match serde_json::from_str::<Snapshot>(body) {
            Ok(snap) => judged(input, &snap),
            Err(_) => unchanged(input),
        },
        (_, Outcome::Failed(_) | Outcome::TimedOut { lost_at_restart: false }) => {
            retrying(input, carry.clone())
        }
        _ => unchanged(input),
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
    let wait = (!snap.offline)
        .then(|| super::judge::look_after_ms(&next, snap, refused.is_some()))
        .flatten()
        .map(|ms| input.now_ms + ms);
    // A repo left unread is owed to the next cause, whatever deadline is armed meanwhile.
    next.look_at = if snap.offline {
        carry.look_at
    } else if super::judge::unread(snap) {
        Some(input.now_ms)
    } else {
        wait
    };
    let (asking, uncovered) = asking_of(snap, &carry.asking);
    next.asking = asking;
    if uncovered || (rows.is_none() && next.asking != NO_IDS) {
        next.look_at = retry_by(&next, input.now_ms, input.now_ms);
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
        // A look owed but due now waits for its next cause; a row not yet read is asked at once.
        next_wake_ms: if uncovered {
            next.look_at
        } else {
            wait.or(next.look_at).filter(|at| *at > input.now_ms)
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

