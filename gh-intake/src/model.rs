//! One GitHub issue as gh-intake cares about it, and the parse from the REST API's JSON.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GhIssue {
    pub number: u64,
    pub title: String,
    pub body: String,
    pub login: String,
    pub user_type: String,
    pub labels: Vec<String>,
    pub association: String,
    /// An open issue GitHub says was reopened (`state_reason`).
    pub reopened: bool,
}

/// Parses one page's body as the `GET /repos/:r/issues` array. Mirrors gh-intake.sh's
/// python exactly for the two cases it distinguishes: a body that parses as a JSON
/// *object* is GitHub's own error shape (`{"message": "..."}`, e.g. a 404 for a typo'd
/// repo), returned as `Err` carrying that message; a body that does not parse as JSON at
/// all is `Err` with a fixed refusal, same as the bash `ERR` case.
///
/// A JSON *array* is the only success case; pull requests are dropped inline (GitHub's
/// Issues API returns PRs too, flagged by a `pull_request` key) and issues missing a
/// `number` are skipped — one intended difference from the bash, named in DESIGN.md
/// ("Parity — named differences"): the python there would raise an uncaught KeyError and
/// the whole page would silently contribute nothing, which is worse than skipping just the
/// one malformed entry.
pub fn parse_issues_page(body: &[u8]) -> Result<Vec<GhIssue>, String> {
    let v: serde_json::Value = serde_json::from_slice(body).map_err(|_| {
        "the API returned something that is not JSON — refusing to guess at it".to_string()
    })?;
    match v {
        serde_json::Value::Object(ref o) => {
            let msg = o
                .get("message")
                .and_then(|m| m.as_str())
                .unwrap_or("")
                .to_string();
            Err(format!("the API refused: {msg}"))
        }
        serde_json::Value::Array(items) => {
            let mut out = Vec::new();
            for i in items {
                if i.get("pull_request").is_some() {
                    continue;
                }
                let Some(number) = i.get("number").and_then(|n| n.as_u64()) else {
                    continue;
                };
                let title = i
                    .get("title")
                    .and_then(|t| t.as_str())
                    .unwrap_or("")
                    .to_string();
                let body = i
                    .get("body")
                    .and_then(|b| b.as_str())
                    .unwrap_or("")
                    .to_string();
                let login = i
                    .get("user")
                    .and_then(|u| u.get("login"))
                    .and_then(|l| l.as_str())
                    .unwrap_or("")
                    .to_string();
                let user_type = i
                    .get("user")
                    .and_then(|u| u.get("type"))
                    .and_then(|t| t.as_str())
                    .unwrap_or("")
                    .to_string();
                let labels = i
                    .get("labels")
                    .and_then(|l| l.as_array())
                    .map(|a| {
                        a.iter()
                            .filter_map(|l| {
                                l.get("name").and_then(|n| n.as_str()).map(String::from)
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let association = i
                    .get("author_association")
                    .and_then(|a| a.as_str())
                    .unwrap_or("NONE")
                    .to_string();
                let reopened = i.get("state_reason").and_then(|r| r.as_str()) == Some("reopened");
                out.push(GhIssue {
                    number,
                    title,
                    body,
                    login,
                    user_type,
                    labels,
                    association,
                    reopened,
                });
            }
            Ok(out)
        }
        _ => {
            Err("the API returned something that is not JSON — refusing to guess at it".to_string())
        }
    }
}

/// `len` as gh-intake.sh's pager reads it: the array length that decides whether to keep
/// paging (`n >= 100`). Kept separate from `parse_issues_page` because the pager must
/// decide this from ONE page at a time, before pull requests are dropped and before pages
/// are combined — dropping PRs first would undercount a full page and stop paging early.
pub fn page_len(body: &[u8]) -> Result<usize, String> {
    let v: serde_json::Value = serde_json::from_slice(body).map_err(|_| {
        "the API returned something that is not JSON — refusing to guess at it".to_string()
    })?;
    match v {
        serde_json::Value::Object(ref o) => {
            let msg = o
                .get("message")
                .and_then(|m| m.as_str())
                .unwrap_or("")
                .to_string();
            Err(format!("the API refused: {msg}"))
        }
        serde_json::Value::Array(items) => Ok(items.len()),
        _ => {
            Err("the API returned something that is not JSON — refusing to guess at it".to_string())
        }
    }
}

/// Trust by GitHub's own access control (law-work-enters-only-from-the-operator):
/// OWNER, MEMBER or COLLABORATOR is trusted outright.
pub fn association_trusted(assoc: &str) -> bool {
    matches!(assoc, "OWNER" | "MEMBER" | "COLLABORATOR")
}

/// `spira:accept` as a whole label, not a substring — the bash matched
/// `case " $gh_labels " in *" spira:accept "*)`, which is exact-token matching over a
/// space-joined list; this is the same test over the parsed label vector.
pub fn has_accept_label(labels: &[String]) -> bool {
    labels.iter().any(|l| l == "spira:accept")
}

/// `permission` field of the collaborators/permission endpoint: admin, maintain or write
/// grants access; anything else, or a body that doesn't parse, does not
/// (law-a-pattern-match-is-not-an-identity-check — the label alone is never enough).
pub fn permission_grants_access(body: &[u8]) -> bool {
    let Ok(v) = serde_json::from_slice::<serde_json::Value>(body) else {
        return false;
    };
    matches!(
        v.get("permission").and_then(|p| p.as_str()),
        Some("admin") | Some("maintain") | Some("write")
    )
}

/// The `actor.login` of the LAST `labeled` event applying `spira:accept`, from the issue's
/// events timeline. Mirrors the bash's fold-and-overwrite loop: if the label was applied,
/// removed and reapplied by different people, the most recent applier is the one checked.
pub fn last_accept_actor(events_body: &[u8]) -> String {
    let Ok(serde_json::Value::Array(events)) =
        serde_json::from_slice::<serde_json::Value>(events_body)
    else {
        return String::new();
    };
    let mut actor = String::new();
    for ev in events {
        if ev.get("event").and_then(|e| e.as_str()) != Some("labeled") {
            continue;
        }
        let label = ev
            .get("label")
            .and_then(|l| l.get("name"))
            .and_then(|n| n.as_str())
            .unwrap_or("");
        if label != "spira:accept" {
            continue;
        }
        actor = ev
            .get("actor")
            .and_then(|a| a.get("login"))
            .and_then(|l| l.as_str())
            .unwrap_or("")
            .to_string();
    }
    actor
}

/// Epoch seconds of GitHub's `YYYY-MM-DDTHH:MM:SSZ`; `None` for any other shape.
pub fn epoch(t: &str) -> Option<u64> {
    let b = t.as_bytes();
    if b.len() != 20
        || [
            (4, b'-'),
            (7, b'-'),
            (10, b'T'),
            (13, b':'),
            (16, b':'),
            (19, b'Z'),
        ]
        .iter()
        .any(|(i, c)| b[*i] != *c)
    {
        return None;
    }
    let n = |from: usize, to: usize| {
        t.get(from..to)
            .filter(|d| d.bytes().all(|c| c.is_ascii_digit()))?
            .parse::<u64>()
            .ok()
    };
    let (year, month, day) = (n(0, 4)?, n(5, 7)?, n(8, 10)?);
    let (hour, minute, second) = (n(11, 13)?, n(14, 16)?, n(17, 19)?);
    if year < 1970
        || !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }
    // Days since 1970-01-01, counting years from March so the leap day falls last.
    let y = if month <= 2 { year - 1 } else { year };
    let from_march = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let days = y * 365 + y / 4 - y / 100 + y / 400 + from_march - 719_468;
    Some(days * 86_400 + hour * 3_600 + minute * 60 + second)
}

/// The last `reopened` event of an issue and the `closed` event it undid.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReopenEvent {
    pub at: u64,
    /// `at` as GitHub wrote it.
    pub at_text: String,
    pub actor: String,
    /// The last `closed` event before the reopen.
    pub closed_at: Option<u64>,
}

fn list(body: &[u8]) -> Result<Vec<serde_json::Value>, String> {
    match serde_json::from_slice(body) {
        Ok(serde_json::Value::Array(rows)) => Ok(rows),
        _ => Err("the API returned something that is not a list".to_string()),
    }
}

fn text_at<'a>(v: &'a serde_json::Value, keys: &[&str]) -> &'a str {
    keys.iter()
        .try_fold(v, |v, k| v.get(k))
        .and_then(|t| t.as_str())
        .unwrap_or("")
}

fn created_at(v: &serde_json::Value) -> Result<u64, String> {
    let t = text_at(v, &["created_at"]);
    epoch(t).ok_or_else(|| format!("unreadable created_at {t:?}"))
}

/// From an issue's events, oldest first. `Ok(None)` when none is a `reopened`.
pub fn last_reopen(events_body: &[u8]) -> Result<Option<ReopenEvent>, String> {
    let (mut closed, mut reopen) = (None, None);
    for ev in list(events_body)? {
        match text_at(&ev, &["event"]) {
            "closed" => closed = Some(created_at(&ev)?),
            "reopened" => {
                reopen = Some(ReopenEvent {
                    at: created_at(&ev)?,
                    at_text: text_at(&ev, &["created_at"]).to_string(),
                    actor: text_at(&ev, &["actor", "login"]).to_string(),
                    closed_at: closed,
                })
            }
            _ => {}
        }
    }
    Ok(reopen)
}

/// From an issue's events, oldest first: the `commit_id` of the last `closed` one, empty when it
/// names none or there is no such event.
pub fn last_close_commit(events_body: &[u8]) -> Result<String, String> {
    let events = list(events_body)?;
    let last = events
        .iter()
        .rev()
        .find(|ev| text_at(ev, &["event"]) == "closed");
    Ok(last
        .map_or("", |ev| text_at(ev, &["commit_id"]))
        .to_string())
}

/// One issue comment: (login, time as GitHub wrote it, text).
pub type Comment = (String, String, String);

/// The comments of an `/issues/{n}/comments` body created after `since` (epoch seconds).
pub fn comments_after(body: &[u8], since: u64) -> Result<Vec<Comment>, String> {
    let mut out = Vec::new();
    for c in list(body)? {
        if created_at(&c)? > since {
            out.push((
                text_at(&c, &["user", "login"]).to_string(),
                text_at(&c, &["created_at"]).to_string(),
                text_at(&c, &["body"]).to_string(),
            ));
        }
    }
    Ok(out)
}

pub use spira_config::git_refs::github_slug;
