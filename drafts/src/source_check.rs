//! The source-check verdict on a request's drafts: what is recorded on the request, what a pass
//! is called for, and which drafts and amendments no recorded verdict yet lists. A verdict lists
//! each draft it judged by title and digest, so filing or declining one draft moves none of them.

use sha2::{Digest, Sha256};

use crate::{draft_dispositions, last_note, listing, Disposition, Kind, Session};

pub const RUNE: &str = "source-check";

/// The request line naming the approved design it is drafted from.
pub const DESIGN_LINE: &str = "Source: design ";

/// How many `Redraft of:` steps lead back to a request's origin.
pub const ORIGIN_DEPTH: usize = 4;

/// Whether `path` stays under the wiki checkout it is joined to.
pub fn design_path_ok(path: &str) -> bool {
    !path.is_empty()
        && !path.starts_with('/')
        && !path.split('/').any(|part| part == ".." || part.is_empty())
}

/// The ledger rows the verdict accepts, one a line: its refusals and the pass's prompt list these.
pub const LEDGER_FORMS: &[&str] = &[
    "requirement: \"<the source's words>\" | delivered | \"<the draft line>\"",
    "requirement: \"<the source's words>\" | missing",
    "requirement: \"<the source's words>\" | weakened | \"<the draft line>\"",
    "requirement: \"<the source's words>\" | contradicted | \"<the draft line>\"",
    "requirement: \"<the source's words>\" | deferred | \"<the draft line>\"",
    "adds: <what the drafts add that the source does not ask for>",
    "identity: <the thing drafted> | name: holds|differs | place: holds|differs | authority: holds|differs",
    "premise: \"<the claim>\" | true | <path at the landing ref>",
    "premise: \"<the claim>\" | false",
    "premise: \"<the claim>\" | could-not-check",
    "observation: \"<the draft line>\" | <why it is stale and harmless>",
    "acceptance: <step> | passes|fails",
    "default: \"<the question>\" | <the default taken>",
    "artifact: <url> | named | \"<the draft line naming it>\"",
    "artifact: <url> | unnamed",
    "start: \"<a draft line naming a starting point other than a file the issue links>\"",
    "finding: <text>",
    "uncarried: \"<the plan's words no draft carries>\"",
    "withholds: \"<a draft line that withholds the plan>\"",
];

/// Which row a draft's line about another item takes; the reviewer decides, never the check.
pub const OBSERVATION_RULE: &str = "A draft's statement about another item's state or branch is a dated observation. Record it as an `observation` row, which is not counted, when it would not change what the builder builds. Record it as a `false` premise when it would mislead the builder about what to build (a file that has moved, a test that does not exist, a branch the Acceptance relies on). An Acceptance step that depends on another item's unlanded branch is a failed `acceptance` row. The work a draft's `Depends:` line names (a bead id, `draft N`, a request or an issue) is ordered before the item: a step resting on that work is not failed because the work is unfiled, unlanded or has no ids. A step resting on another issue's or item's unlanded work that the line does not name still fails.";

/// Opens the reason of the hold a held review places; only a hold so reasoned is lifted on apply.
pub const HOLD_WHY: &str = "its Skuld review";
/// The reason of the hold `request`'s review places on a follow-up.
pub fn hold_why(request: &str) -> String {
    format!("{HOLD_WHY} {request} is applied when the source check matches it; if it does not, the line on `watch/skuld-drafts/{request}` says who decides")
}

/// [`hold_why`] for a review that also waits for a step owed before filing, owed by `who`.
pub fn owed_hold_why(request: &str, who: &str) -> String {
    format!("{HOLD_WHY} {request} is applied once the step {who} owes before filing is recorded done and, where the source check is in force for it, the check matches it; the line on `watch/skuld-drafts/{request}` names the step and the command")
}

/// The request a review hold's reason names; `None` for a hold of any other reason.
pub fn held_for(reason: &str) -> Option<&str> {
    reason
        .strip_prefix(HOLD_WHY)?
        .strip_prefix(' ')?
        .split_whitespace()
        .next()
}

/// Whether a draft or replacement is neither filed nor declined, or a review is still held: what
/// a hold naming the request still waits for.
pub fn outstanding(
    session: &Session,
    metadata: &serde_json::Map<String, serde_json::Value>,
) -> bool {
    let unfiled: Vec<String> = draft_dispositions(session, metadata)
        .into_iter()
        .filter(|(_, d)| *d == Disposition::Unfiled)
        .map(|(t, _)| t)
        .collect();
    listing(session).iter().any(|l| unfiled.contains(&l.title))
        || !crate::held(session, metadata).is_empty()
}

/// The actor the decider files a pass as.
pub const DISPATCHER: &str = "source-check-dispatch";
/// The request-metadata prefix of a verdict; the rest names the set of drafts it judged.
pub const VERDICT_PREFIX: &str = "source_check.";

/// The command that prints every verdict recorded on `request`.
pub fn ledger_command(request: &str) -> String {
    format!("work source-verdict show {request}")
}

/// The request whose verdicts `work source-verdict <args>` asks for: `None` for a pass's own
/// `show` and for a verdict, which only the source-check persona may run.
pub fn ledger_read(args: &[String]) -> Option<&str> {
    match args {
        [show, request] if show == "show" => Some(request),
        _ => None,
    }
}

/// A draft or amendment as a verdict lists it.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Judged {
    pub title: String,
    pub digest: String,
}

/// The drafts and replacements neither filed nor declined, and the amendments, of a request, by
/// title and digest.
pub fn judgeable(
    session: &Session,
    metadata: &serde_json::Map<String, serde_json::Value>,
) -> Vec<Judged> {
    judgeable_texts(session, metadata)
        .into_iter()
        .map(|(j, _)| j)
        .collect()
}

/// [`judgeable`], each with the text its digest is of.
pub fn judgeable_texts(
    session: &Session,
    metadata: &serde_json::Map<String, serde_json::Value>,
) -> Vec<(Judged, String)> {
    let unfiled: Vec<String> = draft_dispositions(session, metadata)
        .into_iter()
        .filter(|(_, d)| *d == Disposition::Unfiled)
        .map(|(t, _)| t)
        .collect();
    listing(session)
        .into_iter()
        .filter(|l| matches!(l.kind, Kind::Amend(_)) || unfiled.contains(&l.title))
        .filter_map(|l| {
            let (.., note) = last_note(session, &l.title)?;
            let judged = Judged {
                title: l.title,
                digest: l.digest,
            };
            Some((judged, note.body))
        })
        .collect()
}

/// Every draft, replacement and amendment not declined, filed ones included, by title and text.
pub fn standing_texts(
    session: &Session,
    metadata: &serde_json::Map<String, serde_json::Value>,
) -> Vec<(String, String)> {
    let declined: Vec<String> = draft_dispositions(session, metadata)
        .into_iter()
        .filter(|(_, d)| matches!(d, Disposition::Declined(_)))
        .map(|(t, _)| t)
        .collect();
    listing(session)
        .into_iter()
        .filter(|l| !declined.contains(&l.title))
        .filter_map(|l| Some((l.title.clone(), body_of(session, &l.title)?)))
        .collect()
}

/// The text a draft or amendment of `title` stands as, the one its digest is of.
pub fn body_of(session: &Session, title: &str) -> Option<String> {
    last_note(session, title).map(|(_, _, d)| d.body)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Call {
    Match,
    Gaps(u32),
}

impl Call {
    pub fn text(self) -> String {
        match self {
            Call::Match => "match".into(),
            Call::Gaps(n) => format!("gaps {n}"),
        }
    }

    fn parse(s: &str) -> Option<Call> {
        match s.split_once(' ') {
            None if s == "match" => Some(Call::Match),
            Some(("gaps", n)) => n.parse().ok().map(Call::Gaps),
            _ => None,
        }
    }
}

/// One recorded verdict: the call, the drafts it judged and the ledger behind it.
#[derive(Clone, Debug, PartialEq)]
pub struct Record {
    pub call: Call,
    pub judged: Vec<Judged>,
    pub ledger: serde_json::Value,
}

/// The identity of a set of drafts: what a pass is called for, and what a verdict judged.
pub fn fingerprint(items: &[Judged]) -> String {
    let mut each: Vec<String> = items
        .iter()
        .map(|j| format!("{}\n{}", j.title, j.digest))
        .collect();
    each.sort();
    Sha256::digest(each.join("\n").as_bytes())
        .iter()
        .take(16)
        .map(|b| format!("{b:02x}"))
        .collect()
}

impl Record {
    /// The metadata key this verdict is kept under: one per set of drafts judged.
    pub fn key(&self) -> String {
        format!("{VERDICT_PREFIX}{}", fingerprint(&self.judged))
    }

    pub fn encode(&self) -> String {
        let judged: Vec<_> = self
            .judged
            .iter()
            .map(|j| serde_json::json!({ "title": j.title, "digest": j.digest }))
            .collect();
        serde_json::json!({ "verdict": self.call.text(), "judged": judged, "ledger": self.ledger })
            .to_string()
    }

    pub fn decode(s: &str) -> Option<Record> {
        let v: serde_json::Value = serde_json::from_str(s).ok()?;
        let judged = v["judged"]
            .as_array()?
            .iter()
            .map(|j| {
                Some(Judged {
                    title: j["title"].as_str()?.to_string(),
                    digest: j["digest"].as_str()?.to_string(),
                })
            })
            .collect::<Option<Vec<_>>>()?;
        Some(Record {
            call: Call::parse(v["verdict"].as_str()?)?,
            judged,
            ledger: v["ledger"].clone(),
        })
    }
}

/// Every verdict recorded on a request.
pub fn records(metadata: &serde_json::Map<String, serde_json::Value>) -> Vec<Record> {
    metadata
        .iter()
        .filter(|(k, _)| k.starts_with(VERDICT_PREFIX))
        .filter_map(|(_, v)| Record::decode(v.as_str()?))
        .collect()
}

/// What the verdict over `title` at `digest` says, whatever became of its drafts since.
pub fn call_over(
    metadata: &serde_json::Map<String, serde_json::Value>,
    title: &str,
    digest: &str,
) -> Option<Call> {
    let over: Vec<Call> = records(metadata)
        .into_iter()
        .filter(|r| {
            r.judged
                .iter()
                .any(|j| j.title == title && j.digest == digest)
        })
        .map(|r| r.call)
        .collect();
    over.iter()
        .find(|c| **c == Call::Match)
        .or(over.first())
        .copied()
}

/// The request-metadata prefix of the operator's overrule of drafts the check did not match.
pub const OVERRULE_PREFIX: &str = "source_check_overrule.";

/// The operator's overrule of the drafts and amendments `judged` lists, as they stood.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Overruled {
    pub judged: Vec<Judged>,
    pub why: String,
    pub by: String,
    pub authority: String,
}

impl Overruled {
    pub fn key(&self) -> String {
        format!("{OVERRULE_PREFIX}{}", fingerprint(&self.judged))
    }

    pub fn encode(&self) -> String {
        let judged: Vec<_> = self
            .judged
            .iter()
            .map(|j| serde_json::json!({ "title": j.title, "digest": j.digest }))
            .collect();
        serde_json::json!({ "judged": judged, "why": self.why, "by": self.by, "authority": self.authority })
            .to_string()
    }

    pub fn decode(s: &str) -> Option<Overruled> {
        let v: serde_json::Value = serde_json::from_str(s).ok()?;
        let judged = v["judged"]
            .as_array()?
            .iter()
            .map(|j| {
                Some(Judged {
                    title: j["title"].as_str()?.to_string(),
                    digest: j["digest"].as_str()?.to_string(),
                })
            })
            .collect::<Option<Vec<_>>>()?;
        Some(Overruled {
            judged,
            why: v["why"].as_str()?.to_string(),
            by: v["by"].as_str()?.to_string(),
            authority: v["authority"].as_str()?.to_string(),
        })
    }
}

/// Whether the operator overruled the draft `title` as it stands at `digest`.
pub fn overruled(
    metadata: &serde_json::Map<String, serde_json::Value>,
    title: &str,
    digest: &str,
) -> bool {
    metadata
        .iter()
        .filter(|(k, _)| k.starts_with(OVERRULE_PREFIX))
        .filter_map(|(_, v)| Overruled::decode(v.as_str()?))
        .any(|o| {
            o.judged
                .iter()
                .any(|j| j.title == title && j.digest == digest)
        })
}

/// The drafts and amendments with no match over them and no overrule: what the operator can admit.
pub fn lacking_a_match(
    session: &Session,
    metadata: &serde_json::Map<String, serde_json::Value>,
) -> Vec<Judged> {
    judgeable(session, metadata)
        .into_iter()
        .filter(|j| {
            call_over(metadata, &j.title, &j.digest) != Some(Call::Match)
                && !overruled(metadata, &j.title, &j.digest)
        })
        .collect()
}

/// The items no recorded verdict lists, each by its own title and digest.
pub fn uncovered(
    items: Vec<Judged>,
    metadata: &serde_json::Map<String, serde_json::Value>,
) -> Vec<Judged> {
    let recorded = records(metadata);
    items
        .into_iter()
        .filter(|i| !recorded.iter().any(|r| r.judged.contains(i)))
        .collect()
}

/// A `gaps` verdict over drafts that still lack a match: the count and the ledger behind it.
#[derive(Clone, Debug, PartialEq)]
pub struct Gaps {
    pub n: u32,
    pub ledger: serde_json::Value,
}

/// The `gaps` verdict standing over the drafts and amendments no match or overrule covers.
pub fn open_gaps(
    session: &Session,
    metadata: &serde_json::Map<String, serde_json::Value>,
) -> Option<Gaps> {
    let lacking = lacking_a_match(session, metadata);
    records(metadata).into_iter().find_map(|r| match r.call {
        Call::Gaps(n) if r.judged.iter().any(|j| lacking.contains(j)) => Some(Gaps {
            n,
            ledger: r.ledger,
        }),
        _ => None,
    })
}

/// Whether a row of a recorded ledger's `key` list is one a gaps verdict counts.
pub fn row_fails(key: &str, row: &serde_json::Value) -> bool {
    let mark = row["mark"].as_str().unwrap_or_default();
    match key {
        "requirements" => matches!(mark, "missing" | "weakened" | "contradicted"),
        "premises" => mark == "false",
        "acceptance" => row["passes"] == serde_json::Value::Bool(false),
        "artifacts" => mark == "unnamed",
        "starts" | "findings" | "uncarried" | "withholds" => true,
        _ => false,
    }
}

/// The ledger's failing rows, one line each, in the order a verdict counts them.
pub fn failing_rows(ledger: &serde_json::Value) -> Vec<String> {
    let each = |key: &str| {
        ledger[key]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|row| row_fails(key, row))
            .cloned()
            .collect::<Vec<_>>()
    };
    let text = |v: &serde_json::Value, k: &str| v[k].as_str().unwrap_or("").to_string();
    let mut rows = vec![];
    for r in each("requirements") {
        let (mark, quote) = (text(&r, "mark"), text(&r, "quote"));
        rows.push(format!("requirement {mark}: \"{quote}\""));
    }
    for p in each("premises") {
        rows.push(format!("premise false: {}", text(&p, "claim")));
    }
    for a in each("acceptance") {
        rows.push(format!("acceptance fails: {}", text(&a, "step")));
    }
    for a in each("artifacts") {
        rows.push(format!("artifact unnamed: {}", text(&a, "url")));
    }
    rows.extend(
        ledger["starts"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|f| f.as_str())
            .map(|f| format!("another starting point: {f}")),
    );
    for (key, said) in [
        ("uncarried", "specification no draft carries"),
        ("withholds", "draft line withholding the plan"),
    ] {
        rows.extend(
            ledger[key]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|f| f.as_str())
                .map(|f| format!("{said}: {f}")),
        );
    }
    rows.extend(
        ledger["findings"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|f| f.as_str())
            .map(|f| format!("finding: {f}")),
    );
    rows
}

/// The body of a pass bead: the request it reads and the drafts it is called for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pass {
    pub request: String,
    pub repo: String,
    pub ready: i64,
    pub drafts: String,
}

impl Pass {
    pub fn body(&self) -> String {
        format!(
            "Request: {}\nRepo: {}\nReady: {}\nDrafts: {}\n\nRead it with `work source-verdict show`, record one verdict with `work source-verdict match|gaps <n>`, then `work done`.\n",
            self.request,
            self.repo,
            self.ready,
            self.drafts
        )
    }

    pub fn parse(description: &str) -> Option<Pass> {
        let field = |name: &str| {
            description
                .lines()
                .find_map(|l| l.strip_prefix(name)?.strip_prefix(": "))
                .map(str::trim)
                .map(str::to_string)
        };
        Some(Pass {
            request: field("Request")?,
            repo: field("Repo")?,
            ready: field("Ready")?.parse().ok()?,
            drafts: field("Drafts")?,
        })
    }
}

const REDRAFT_OF: &str = "Redraft of: ";

pub fn redraft_line(origin: &str) -> String {
    format!("{REDRAFT_OF}{origin}")
}

/// The request a redraft request descends from, as the operator filed it: its own body is the
/// steward's return, so everything that means "the request" reads the origin.
pub fn redraft_of(description: &str) -> Option<&str> {
    description
        .lines()
        .find_map(|l| l.strip_prefix(REDRAFT_OF))
        .map(str::trim)
}

/// Where `id` stands among the requests that descend from its origin: the members, the origin
/// first and its redrafts oldest first, and `id`'s round counted from 1. Each request is
/// `(id, the origin it names, when it was made)`. A member past `id`'s round is its redraft.
pub fn redraft_chain<'a>(
    requests: &[(&'a str, Option<&'a str>, &'a str)],
    id: &str,
) -> Option<(Vec<&'a str>, usize)> {
    let me = requests.iter().find(|r| r.0 == id)?;
    let root = me.1.unwrap_or(me.0);
    let mut members: Vec<_> = requests
        .iter()
        .filter(|r| r.0 == root || r.1 == Some(root))
        .collect();
    members.sort_by_key(|r| (r.0 != root, r.2, r.0));
    let round = members.iter().position(|r| r.0 == id)? + 1;
    Some((members.into_iter().map(|r| r.0).collect(), round))
}

const REDRAFTED_FROM: &str = "Redrafted from: ";
pub const REDRAFTED_BY: &str = "Redrafted by: ";

/// Who filed a redraft request. The filing declares it; a redraft filed before it did records none.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Filer {
    Concierge,
    Spira,
}

impl Filer {
    fn word(self) -> &'static str {
        match self {
            Filer::Concierge => "concierge",
            Filer::Spira => "spira",
        }
    }
}

pub fn by_line(filer: Filer) -> String {
    format!("{REDRAFTED_BY}{}", filer.word())
}

pub fn redrafted_by(description: &str) -> Option<Filer> {
    let said = description
        .lines()
        .find_map(|l| l.strip_prefix(REDRAFTED_BY))?
        .trim();
    [Filer::Concierge, Filer::Spira]
        .into_iter()
        .find(|f| f.word() == said)
}
const DRAFTS_HEADING: &str = "## Drafts to redraft";

/// The line naming the request a redraft was made from, which may itself be a redraft.
pub fn from_line(parent: &str) -> String {
    format!("{REDRAFTED_FROM}{parent}")
}

pub fn redrafted_from(description: &str) -> Option<&str> {
    description
        .lines()
        .find_map(|l| l.strip_prefix(REDRAFTED_FROM))
        .map(str::trim)
}

/// The section of a redraft's body naming the drafts it redrafts.
pub fn drafts_section<S: AsRef<str>>(titles: &[S]) -> String {
    let rows: String = titles
        .iter()
        .map(|t| format!("- {}\n", t.as_ref().trim()))
        .collect();
    format!("{DRAFTS_HEADING}\n\n{rows}")
}

/// The drafts the last [`drafts_section`] of `description` names.
pub fn drafts_named(description: &str) -> Vec<String> {
    let mut named = vec![];
    let mut inside = false;
    for line in description.lines() {
        if line.trim_end() == DRAFTS_HEADING {
            named.clear();
            inside = true;
        } else if line.starts_with("## ") {
            inside = false;
        } else if inside {
            if let Some(title) = line.strip_prefix("- ") {
                named.push(title.trim().to_string());
            }
        }
    }
    named
}

pub fn without_drafts_section(body: &str) -> String {
    let mut inside = false;
    body.split_inclusive('\n')
        .filter(|l| {
            if l.trim_end() == DRAFTS_HEADING {
                inside = true;
            } else if l.starts_with("## ") {
                inside = false;
            }
            !inside
        })
        .collect()
}

/// The round of `id` in its chain, ignoring who filed each request: see [`redraft_count`].
pub fn redraft_round(
    requests: &[(&str, Option<&str>, Option<&str>, &str)],
    id: &str,
) -> Option<usize> {
    let counted: Vec<_> = requests
        .iter()
        .map(|r| (r.0, r.1, r.2, r.3, None))
        .collect();
    redraft_count(&counted, id).map(|c| c.0)
}

/// A request as the count of rounds sees it: `(id, origin, made from, when made, who filed it)`.
pub type Counted<'a> = (
    &'a str,
    Option<&'a str>,
    Option<&'a str>,
    &'a str,
    Option<Filer>,
);

/// The round of `id` in its count, and the request the count starts at. The origin starts the
/// first count and a redraft the Concierge filed starts its own, each round 1. Otherwise a redraft is
/// one past the request it was made from, so two redrafts of one request share a round; one that
/// records no such request is one past the member made before it.
pub fn redraft_count<'a>(requests: &[Counted<'a>], id: &str) -> Option<(usize, &'a str)> {
    let ordered: Vec<_> = requests.iter().map(|r| (r.0, r.1, r.3)).collect();
    let (members, at) = redraft_chain(&ordered, id)?;
    let mut at = at - 1;
    let mut round = 1;
    for _ in 0..members.len() {
        let me = requests.iter().find(|r| r.0 == members[at])?;
        if at == 0 || me.4 == Some(Filer::Concierge) {
            break;
        }
        at =
            me.2.and_then(|p| members.iter().position(|m| *m == p))
                .unwrap_or(at - 1);
        round += 1;
    }
    Some((round, members[at]))
}

/// [`redraft_chain`] of `request` over the Skuld requests `listed` as `content list
/// --descriptions --json` prints them.
pub fn listed_chain(listed: &str, request: &str) -> Result<Option<(Vec<String>, usize)>, String> {
    let at = listed.find('[').ok_or("no JSON list of requests")?;
    let rows: Vec<serde_json::Value> =
        serde_json::from_str(&listed[at..]).map_err(|e| e.to_string())?;
    let requests: Vec<_> = rows
        .iter()
        .filter_map(|r| {
            Some((
                r["id"].as_str()?,
                redraft_of(r["description"].as_str().unwrap_or("")),
                r["created_at"].as_str().unwrap_or(""),
            ))
        })
        .collect();
    Ok(redraft_chain(&requests, request)
        .map(|(m, round)| (m.into_iter().map(str::to_string).collect(), round)))
}

/// The redrafts that may carry on from `request` among the Skuld requests `listed`, oldest first:
/// those made from it, those made beside it from the same request, and any later member of its
/// chain that records no request it was made from.
pub fn listed_successors(listed: &str, request: &str) -> Result<Vec<String>, String> {
    let at = listed.find('[').ok_or("no JSON list of requests")?;
    let rows: Vec<serde_json::Value> =
        serde_json::from_str(&listed[at..]).map_err(|e| e.to_string())?;
    let requests: Vec<_> = rows
        .iter()
        .filter_map(|r| {
            let description = r["description"].as_str().unwrap_or("");
            Some((
                r["id"].as_str()?,
                redraft_of(description),
                redrafted_from(description),
                r["created_at"].as_str().unwrap_or(""),
            ))
        })
        .collect();
    let ordered: Vec<_> = requests.iter().map(|r| (r.0, r.1, r.3)).collect();
    let Some((members, round)) = redraft_chain(&ordered, request) else {
        return Ok(vec![]);
    };
    let parent = |id: &str| requests.iter().find(|r| r.0 == id).and_then(|r| r.2);
    let beside = parent(request);
    Ok(members
        .iter()
        .enumerate()
        .filter(|(n, id)| {
            **id != request
                && match parent(id) {
                    Some(from) => from == request || Some(from) == beside,
                    None => *n >= round,
                }
        })
        .map(|(_, id)| id.to_string())
        .collect())
}

/// The redrafts made from `request` among the Skuld requests `listed` as `content list
/// --descriptions --json` prints them, oldest first, each with the drafts it names.
pub fn listed_redrafts(listed: &str, request: &str) -> Result<Vec<(String, Vec<String>)>, String> {
    let at = listed.find('[').ok_or("no JSON list of requests")?;
    let rows: Vec<serde_json::Value> =
        serde_json::from_str(&listed[at..]).map_err(|e| e.to_string())?;
    let mut made: Vec<_> = rows
        .iter()
        .filter_map(|r| {
            let description = r["description"].as_str().unwrap_or("");
            let id = r["id"].as_str()?;
            (redrafted_from(description) == Some(request)).then(|| {
                let created = r["created_at"].as_str().unwrap_or("");
                (created, id.to_string(), drafts_named(description))
            })
        })
        .collect();
    made.sort();
    Ok(made.into_iter().map(|(_, id, names)| (id, names)).collect())
}

/// The request-metadata key naming the pass called for a request ([`Called`]).
pub const PASS_KEY: &str = "source_check_pass";

/// What [`PASS_KEY`] records: the pass, when it was filed and the drafts it was called for.
/// Anything after a further `@` is not read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Called {
    pub pass: String,
    pub ready: i64,
    pub drafts: String,
}

impl Called {
    pub fn encode(&self) -> String {
        format!("{}@{}@{}", self.pass, self.ready, self.drafts)
    }

    pub fn recorded(metadata: &serde_json::Map<String, serde_json::Value>) -> Option<Called> {
        let mut parts = metadata.get(PASS_KEY)?.as_str()?.split('@');
        Some(Called {
            pass: parts.next()?.to_string(),
            ready: parts.next()?.parse().ok()?,
            drafts: parts.next()?.to_string(),
        })
    }
}

pub fn pass_title(request: &str) -> String {
    format!("Source-check pass: {request}")
}

#[cfg(test)]
mod tests {
    #[test_id(ty90yzy)]
    #[test]
    fn redrafts_made_from_one_request_share_its_next_round() {
        let requests = [
            ("sp-z", None, None, "t1"),
            ("sp-a", Some("sp-z"), Some("sp-z"), "t2"),
            ("sp-b", Some("sp-z"), Some("sp-z"), "t3"),
            ("sp-c", Some("sp-z"), Some("sp-b"), "t4"),
        ];
        let round = |id| super::redraft_round(&requests, id);
        assert_eq!(
            [round("sp-z"), round("sp-a"), round("sp-b"), round("sp-c")],
            [Some(1), Some(2), Some(2), Some(3)]
        );
    }

    #[test_id(t551hc1)]
    #[test]
    fn a_redraft_the_concierge_files_starts_a_count_at_round_one_whatever_it_was_made_from() {
        use super::Filer::{Concierge, Spira};
        let requests = [
            ("sp-o", None, None, "1", None),
            ("sp-b", Some("sp-o"), Some("sp-o"), "2", Some(Spira)),
            ("sp-c", Some("sp-o"), Some("sp-b"), "3", Some(Spira)),
            ("sp-fix", Some("sp-o"), Some("sp-c"), "4", Some(Concierge)),
            ("sp-fix2", Some("sp-o"), Some("sp-c"), "5", Some(Concierge)),
            ("sp-d", Some("sp-o"), Some("sp-fix"), "6", Some(Spira)),
        ];
        let at = |id| super::redraft_count(&requests, id);
        assert_eq!(at("sp-c"), Some((3, "sp-o")));
        assert_eq!(at("sp-fix"), Some((1, "sp-fix")));
        assert_eq!(at("sp-fix2"), Some((1, "sp-fix2")));
        assert_eq!(at("sp-d"), Some((2, "sp-fix")));
    }

    #[test_id(tkri3jv)]
    #[test]
    fn a_redraft_recording_no_parent_is_one_round_past_the_member_before_it() {
        let requests = [
            ("sp-z", None, None, "t1"),
            ("sp-a", Some("sp-z"), None, "t2"),
            ("sp-b", Some("sp-z"), None, "t3"),
        ];
        assert_eq!(super::redraft_round(&requests, "sp-b"), Some(3));
    }

    #[test_id(t8ouv1y)]
    #[test]
    fn only_the_last_drafts_section_names_the_drafts_and_stripping_removes_it() {
        let body = format!(
            "## Drafts to redraft\n\n- Old\n\n## Build\n- not one\n\n{}",
            super::drafts_section(&["One", "Two"])
        );
        assert_eq!(super::drafts_named(&body), ["One", "Two"]);
        assert_eq!(
            super::without_drafts_section(&body),
            "## Build\n- not one\n\n"
        );
    }

    #[test_id(tlq5z69)]
    #[test]
    fn a_chain_puts_the_origin_first_even_when_a_redraft_was_made_in_the_same_second() {
        let requests = [
            ("sp-a", Some("sp-z"), "t1"),
            ("sp-z", None, "t1"),
            ("sp-b", Some("sp-z"), "t2"),
        ];
        assert_eq!(
            super::redraft_chain(&requests, "sp-z"),
            Some((vec!["sp-z", "sp-a", "sp-b"], 1))
        );
        assert_eq!(
            super::redraft_chain(&requests, "sp-b").map(|c| c.1),
            Some(3)
        );
        assert_eq!(super::redraft_chain(&requests, "sp-none"), None);
    }

    use super::*;

    const NOTES: &str =
        "### Draft: A\n\nfirst\n\n### Draft: B\n\nsecond\n\n### Amend sp-q: C\n\nevidence\n";

    /// The session's notes: one note for the text it wrote.
    fn of(text: &str) -> Session {
        crate::notes::Notebook::session(&[text]).read()
    }

    fn meta(pairs: &[(String, String)]) -> serde_json::Map<String, serde_json::Value> {
        pairs
            .iter()
            .map(|(k, v)| (k.clone(), v.clone().into()))
            .collect()
    }

    fn verdict_over(items: &[Judged], call: Call) -> (String, String) {
        let r = Record {
            call,
            judged: items.to_vec(),
            ledger: serde_json::json!({}),
        };
        (r.key(), r.encode())
    }

    #[test_id(thtfstq)]
    #[test]
    fn judgeable_lists_each_unfiled_draft_and_each_amendment_by_title_and_digest() {
        let mut filed = serde_json::Map::new();
        filed.insert(
            crate::draft_key(crate::DraftMark::Filed, "A"),
            "sp-1".into(),
        );
        let titles = |m: &serde_json::Map<String, serde_json::Value>| {
            judgeable(&of(NOTES), m)
                .into_iter()
                .map(|j| j.title)
                .collect::<Vec<_>>()
        };
        let none = serde_json::Map::new();
        assert_eq!(titles(&none), ["A", "B", "C"]);
        assert_eq!(titles(&filed), ["B", "C"]);
    }

    #[test_id(t7a3dfa)]
    #[test]
    fn a_verdict_still_covers_a_draft_after_a_sibling_is_filed_or_declined() {
        let all = judgeable(&of(NOTES), &serde_json::Map::new());
        let (key, text) = verdict_over(&all, Call::Match);
        let mut md = meta(&[(key, text)]);
        md.insert(
            crate::draft_key(crate::DraftMark::Filed, "A"),
            "sp-1".into(),
        );
        md.insert(
            crate::draft_key(crate::DraftMark::Declined, "B"),
            "no".into(),
        );
        let a = all.iter().find(|j| j.title == "A").unwrap();
        assert_eq!(call_over(&md, &a.title, &a.digest), Some(Call::Match));
        assert!(uncovered(judgeable(&of(NOTES), &md), &md).is_empty());
    }

    #[test_id(tbvxmyz)]
    #[test]
    fn an_overrule_covers_only_the_drafts_it_listed_as_they_stood() {
        let all = judgeable(&of(NOTES), &serde_json::Map::new());
        let a = all.iter().find(|j| j.title == "A").unwrap().clone();
        let o = Overruled {
            judged: vec![a.clone()],
            why: "w".into(),
            by: "op".into(),
            authority: "own-act".into(),
        };
        assert_eq!(Overruled::decode(&o.encode()), Some(o.clone()));
        let md = meta(&[(o.key(), o.encode())]);
        assert!(overruled(&md, &a.title, &a.digest));
        assert!(!overruled(&md, &a.title, "other"));
        let left: Vec<String> = lacking_a_match(&of(NOTES), &md)
            .into_iter()
            .map(|j| j.title)
            .collect();
        assert!(
            !left.contains(&"A".to_string()) && left.contains(&"B".to_string()),
            "{left:?}"
        );
    }

    #[test_id(tpp1pwi)]
    #[test]
    fn a_redrafted_draft_is_not_covered_by_the_verdict_over_its_earlier_text() {
        let all = judgeable(&of(NOTES), &serde_json::Map::new());
        let (key, text) = verdict_over(&all, Call::Gaps(2));
        let md = meta(&[(key, text)]);
        let redrafted = format!("{NOTES}\n### Draft: A\n\nsecond try\n");
        let left: Vec<String> = uncovered(judgeable(&of(&redrafted), &md), &md)
            .into_iter()
            .map(|j| j.title)
            .collect();
        assert_eq!(left, ["A"]);
    }

    #[test_id(t7lkix3)]
    #[test]
    fn a_pass_body_reads_back_and_a_record_round_trips() {
        let pass = Pass {
            request: "sp-r".into(),
            repo: "spira".into(),
            ready: 7,
            drafts: "ff".into(),
        };
        assert_eq!(Pass::parse(&pass.body()), Some(pass.clone()));
        let flagged = pass
            .body()
            .replace("Drafts:", concat!("Catch", "-up: yes\nDrafts:"));
        assert_eq!(Pass::parse(&flagged), Some(pass));
        let called = Called {
            pass: "sp-p".into(),
            ready: 7,
            drafts: "ff".into(),
        };
        assert_eq!(
            Called::recorded(&meta(&[(PASS_KEY.into(), called.encode())])),
            Some(called.clone())
        );
        assert_eq!(
            Called::recorded(&meta(&[(PASS_KEY.into(), "sp-p@7@ff@yes".into())])),
            Some(called)
        );
        let items = judgeable(&of(NOTES), &serde_json::Map::new());
        let r = Record {
            call: Call::Gaps(3),
            judged: items,
            ledger: serde_json::json!({"k": 1}),
        };
        assert_eq!(Record::decode(&r.encode()), Some(r));
    }

    #[test_id(tsuyuuh)]
    #[test]
    fn the_failing_rows_of_a_ledger_are_the_ones_a_gaps_count_is_made_of() {
        let ledger = serde_json::json!({
            "requirements": [{"quote": "q1", "mark": "delivered"}, {"quote": "q2", "mark": "missing"}],
            "premises": [{"claim": "c1", "mark": "false"}, {"claim": "c2", "mark": "true"}],
            "acceptance": [{"step": "s1", "passes": false}, {"step": "s2", "passes": true}],
            "findings": ["f1"],
        });
        assert_eq!(
            failing_rows(&ledger),
            [
                "requirement missing: \"q2\"",
                "premise false: c1",
                "acceptance fails: s1",
                "finding: f1"
            ]
        );
        let all = judgeable(&of(NOTES), &serde_json::Map::new());
        let (key, text) = verdict_over(&all, Call::Gaps(4));
        let mut md = meta(&[(key, text)]);
        assert_eq!(open_gaps(&of(NOTES), &md).map(|g| g.n), Some(4));
        let o = Overruled {
            judged: all,
            why: "w".into(),
            by: "op".into(),
            authority: "own-act".into(),
        };
        md.insert(o.key(), o.encode().into());
        assert_eq!(
            open_gaps(&of(NOTES), &md),
            None,
            "an overruled set holds no gaps"
        );
    }
}
