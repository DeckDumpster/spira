//! What the sentinel's content-reading detectors share: the content rows `content list --brief
//! --json` prints, the lifecycle predicates they ask of a state, the plan's open and working beads,
//! and the plan's ready count read off the claim view. It decides nothing.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use serde_json::Value;

use crate::sentinel_rows::LcRow;

/// Carried by a child that waits for its parent to land; it does not make the parent's open child count.
pub const SPLIT_LABEL: &str = "split-child";

/// How many open plan beads a judgement is shown.
pub const REFLECT_IDS: usize = 25;

/// No outgoing transition, for any actor.
pub fn is_terminal(state: &str) -> bool {
    matches!(state, "LANDED" | "SUPERSEDED" | "DROPPED" | "DONE")
}

pub fn is_working(state: &str) -> bool {
    state == "WORKING"
}

/// Nobody holds it and it waits for a builder.
pub fn is_claimable(state: &str) -> bool {
    matches!(state, "READY" | "REWORK")
}

const CLOSED: &str = "closed";

pub fn is_closed(status: &str) -> bool {
    status == CLOSED
}

/// Whether a bead of this issue type carries a lifecycle row: containers, asks and events do not.
pub fn is_work_type(issue_type: &str) -> bool {
    !matches!(
        issue_type,
        "epic" | "decision" | "event" | "molecule" | "gate" | "proposal"
    )
}

/// One bead's content row: what the detectors read of it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Bead {
    pub id: String,
    pub title: String,
    pub status: String,
    pub kind: String,
    pub labels: Vec<String>,
    /// Its `blocks` dependencies' targets.
    pub blocks: Vec<String>,
    /// Every dependency's target, whatever its type.
    pub depends: Vec<String>,
    /// Its parents: the row's `parent` and its `parent-child` dependencies' targets.
    pub parents: Vec<String>,
}

impl Bead {
    pub fn has(&self, label: &str) -> bool {
        self.labels.iter().any(|l| l == label)
    }
}

fn text(v: Option<&Value>) -> String {
    v.and_then(Value::as_str).unwrap_or_default().to_string()
}

/// The JSON a content verb printed, after any warning lines before it.
fn json_only(printed: &str) -> &str {
    let mut at = 0;
    for line in printed.split_inclusive('\n') {
        if line.starts_with('[') || line.starts_with('{') {
            return &printed[at..];
        }
        at += line.len();
    }
    ""
}

/// The beads a `content list` printed; an answer that is not JSON is refused.
pub fn parse_beads(printed: &str) -> Result<Vec<Bead>, String> {
    let v: Value = serde_json::from_str(json_only(printed))
        .map_err(|e| format!("content list: not JSON: {e}"))?;
    let rows = match v {
        Value::Array(rows) => rows,
        Value::Null => vec![],
        one => vec![one],
    };
    Ok(rows
        .iter()
        .filter_map(|r| {
            let id = text(r.get("id"));
            let deps = |kind: Option<&str>| -> Vec<String> {
                r.get("dependencies")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter(|d| {
                        kind.is_none_or(|k| {
                            d.get("type").or(d.get("dependency_type")).and_then(Value::as_str)
                                == Some(k)
                        })
                    })
                    .filter_map(|d| {
                        d.get("depends_on_id").or(d.get("id")).and_then(Value::as_str)
                    })
                    .map(str::to_string)
                    .collect()
            };
            let mut parents: Vec<String> = Some(text(r.get("parent")))
                .filter(|p| !p.is_empty())
                .into_iter()
                .collect();
            parents.extend(deps(Some("parent-child")));
            (!id.is_empty()).then(|| Bead {
                id,
                title: text(r.get("title")),
                status: text(r.get("status")),
                kind: text(r.get("issue_type")),
                labels: r
                    .get("labels")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|l| l.as_str().map(str::to_string))
                    .collect(),
                blocks: deps(Some("blocks")),
                depends: deps(None),
                parents,
            })
        })
        .collect())
}

/// The beads and the lifecycle rows of one turn, indexed.
pub struct View<'a> {
    pub beads: &'a [Bead],
    pub rows: &'a [LcRow],
    by_id: HashMap<&'a str, &'a Bead>,
    state: HashMap<&'a str, &'a str>,
    own_work: HashSet<String>,
}

impl<'a> View<'a> {
    pub fn new(beads: &'a [Bead], rows: &'a [LcRow]) -> View<'a> {
        let own_work = rows
            .iter()
            .flat_map(|r| {
                let own = r.tip.iter().map(|_| r.bead_id.clone());
                let prereqs = (!is_terminal(&r.state)).then(|| r.stack_tips.keys().cloned());
                own.chain(prereqs.into_iter().flatten()).collect::<Vec<_>>()
            })
            .collect();
        View {
            beads,
            rows,
            by_id: beads.iter().map(|b| (b.id.as_str(), b)).collect(),
            state: rows
                .iter()
                .map(|r| (r.bead_id.as_str(), r.state.as_str()))
                .collect(),
            own_work,
        }
    }

    pub fn get(&self, id: &str) -> Option<&'a Bead> {
        self.by_id.get(id).copied()
    }

    /// The bead's lifecycle state; `None` when the machine has no row for it.
    pub fn state(&self, id: &str) -> Option<&'a str> {
        self.state.get(id).copied()
    }

    /// A bead with a recorded tip, or one a live row's stack names.
    pub fn has_own_work(&self, id: &str) -> bool {
        self.own_work.contains(id)
    }
}

/// The plan's labels: the scope's, then `plan`.
pub fn plan_labels(scope: &str) -> Vec<String> {
    let mut labels: Vec<String> = scope
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    labels.push("plan".into());
    labels
}

fn has_all(b: &Bead, labels: &[String]) -> bool {
    labels.iter().all(|l| b.has(l))
}

/// Every bead carrying all of `plan` whose row still owes builder work and is work.
pub fn plan_open(v: &View, plan: &[String]) -> Vec<String> {
    v.beads
        .iter()
        .filter(|b| {
            v.state(&b.id)
                .is_some_and(|s| matches!(s, "READY" | "WORKING" | "REWORK"))
                && !matches!(b.kind.as_str(), "epic" | "event")
                && has_all(b, plan)
        })
        .map(|b| b.id.clone())
        .collect()
}

/// The plan beads whose row is being worked.
pub fn plan_inprog(v: &View, plan: &[String]) -> usize {
    v.beads
        .iter()
        .filter(|b| v.state(&b.id).is_some_and(is_working) && has_all(b, plan))
        .count()
}

/// How many beads the claim view calls claimable among those carrying every label of `plan`, less
/// those deferred past `now_s`, as `ready-count` counts them; the claim view has already put the
/// no-loop and epic beads out of scope. A claimable bead whose content could not be read leaves the
/// count unknown.
pub fn plan_ready(claimable: &str, plan: &[String], now_s: i64) -> Result<usize, String> {
    Ok(claimable_in_plan(claimable, plan)?
        .into_iter()
        .filter(|(labelled, until)| *labelled && until.is_none_or(|until| until <= now_s))
        .count())
}

/// When the next deferral of a claimable bead of `plan` ends, in epoch milliseconds.
pub fn next_deferral_end_ms(claimable: &str, plan: &[String], now_s: i64) -> Option<u64> {
    claimable_in_plan(claimable, plan)
        .ok()?
        .into_iter()
        .filter(|(labelled, _)| *labelled)
        .filter_map(|(_, until)| until.filter(|until| *until > now_s))
        .min()
        .and_then(|until| u64::try_from(until.saturating_mul(1000)).ok())
}

/// Whether each claimable bead carries every label of `plan`, and until when it is deferred.
fn claimable_in_plan(claimable: &str, plan: &[String]) -> Result<Vec<(bool, Option<i64>)>, String> {
    let view: Value = serde_json::from_str(claimable.trim())
        .map_err(|e| format!("claimable: not JSON: {e}"))?;
    if let Some(why) = view.get("content_error").filter(|e| !e.is_null()) {
        return Err(format!("claimable: its content could not be read: {why}"));
    }
    let mut beads = vec![];
    for bead in view["beads"].as_array().into_iter().flatten() {
        if bead["verdict"].as_str() != Some("claimable") {
            continue;
        }
        let content = &bead["content"];
        if content.is_null() {
            return Err(format!(
                "claimable: {} carried no content",
                bead["bead_id"].as_str().unwrap_or("a bead")
            ));
        }
        let labels: BTreeSet<&str> = content["labels"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let until = content["defer_until"].as_str().and_then(rfc3339_secs);
        beads.push((plan.iter().all(|l| labels.contains(l.as_str())), until));
    }
    Ok(beads)
}

/// `YYYY-MM-DDTHH:MM:SS[.f][Z|±hh:mm]` as epoch seconds.
fn rfc3339_secs(s: &str) -> Option<i64> {
    let t = crate::sentinel_wire::parse_iso_utc(s.get(..19)?)?;
    let rest = s[19..].trim_start_matches(|c: char| c == '.' || c.is_ascii_digit());
    let sign = match rest.chars().next() {
        Some('+') => 1,
        Some('-') => -1,
        _ => return Some(t),
    };
    let off = rest.get(1..3)?.parse::<i64>().ok()? * 3600 + rest.get(4..6)?.parse::<i64>().ok()? * 60;
    Some(t - sign * off)
}

/// The ids and parents each bead names, for a reader that wants the child sets.
pub fn children(beads: &[Bead]) -> BTreeMap<&str, BTreeSet<&str>> {
    let mut kids: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for b in beads {
        for p in b.parents.iter().filter(|p| **p != b.id) {
            kids.entry(p.as_str()).or_default().insert(b.id.as_str());
        }
    }
    kids
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(toi6hzs)]
    #[test]
    fn a_content_row_reads_its_labels_its_blocks_and_its_parents_from_the_row_and_its_dependencies() {
        let beads = parse_beads(
            "warning: stale\n[{\"id\":\"sp-a\",\"title\":\"A\",\"status\":\"open\",\"issue_type\":\"task\",\"labels\":[\"plan\"],\"parent\":\"sp-e\",\"dependencies\":[{\"depends_on_id\":\"sp-b\",\"type\":\"blocks\"},{\"id\":\"sp-f\",\"dependency_type\":\"parent-child\"}]}]",
        )
        .unwrap();
        assert_eq!(beads.len(), 1);
        assert_eq!(beads[0].blocks, ["sp-b"]);
        assert_eq!(beads[0].parents, ["sp-e", "sp-f"]);
        assert!(beads[0].has("plan"));
        assert!(parse_beads("no").is_err());
    }

    fn view_of(beads: &str, rows: &str) -> (Vec<Bead>, Vec<LcRow>) {
        (
            parse_beads(beads).unwrap(),
            crate::sentinel_rows::parse_rows(rows).unwrap(),
        )
    }

    #[test_id(tnnzp9c)]
    #[test]
    fn the_plans_open_beads_are_its_work_with_a_row_owing_builder_work_and_the_working_ones_are_counted() {
        let (beads, rows) = view_of(
            r#"[{"id":"sp-a","labels":["plan"]},{"id":"sp-b","labels":["plan"]},
                {"id":"sp-c","labels":["plan"],"issue_type":"epic"},{"id":"sp-d","labels":["other"]}]"#,
            r#"[{"bead_id":"sp-a","state":"WORKING"},{"bead_id":"sp-b","state":"SUBMITTED"},
                {"bead_id":"sp-c","state":"READY"},{"bead_id":"sp-d","state":"READY"}]"#,
        );
        let v = View::new(&beads, &rows);
        let plan = plan_labels("");
        assert_eq!(plan_open(&v, &plan), ["sp-a"]);
        assert_eq!(plan_inprog(&v, &plan), 1);
    }

    #[test_id(t2h0roe)]
    #[test]
    fn the_ready_count_is_the_claimable_beads_in_the_plan_less_a_deferred_one_and_an_unread_one_is_no_count() {
        let view = |content: &str| {
            format!(
                r#"{{"content_error":null,"beads":[
                {{"bead_id":"sp-a","verdict":"claimable","content":{{"labels":["s","plan"],"defer_until":"2020-01-01T00:00:00Z"}}}},
                {{"bead_id":"sp-b","verdict":"claimable","content":{{"labels":["s","plan","skip-plan"]}}}},
                {{"bead_id":"sp-e","verdict":"claimable","content":{{"labels":["s","plan"],"defer_until":"2099-01-01T00:00:00.5+01:00"}}}},
                {{"bead_id":"sp-c","verdict":"blocked","content":{{"labels":["s","plan"]}}}},
                {{"bead_id":"sp-d","verdict":"claimable","content":{content}}}]}}"#
            )
        };
        let plan = plan_labels("s");
        let now_s = 1_800_000_000;
        assert_eq!(plan_ready(&view(r#"{"labels":["s"]}"#), &plan, now_s), Ok(2));
        assert!(plan_ready(&view("null"), &plan, now_s).is_err());
        assert!(plan_ready(r#"{"content_error":"down","beads":[]}"#, &plan, now_s).is_err());
    }

    #[test_id(tedvc8m)]
    #[test]
    fn a_deferral_reads_its_fraction_and_its_offset() {
        assert_eq!(rfc3339_secs("1970-01-01T01:00:00Z"), Some(3600));
        assert_eq!(rfc3339_secs("1970-01-01T01:00:00.25+01:00"), Some(0));
        assert_eq!(rfc3339_secs("1970-01-01T01:00:00-00:30"), Some(5400));
        assert_eq!(rfc3339_secs("tomorrow"), None);
    }
}
