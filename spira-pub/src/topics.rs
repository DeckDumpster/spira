//! Topic names: the class a publisher gives a message, the family a topic is recorded under,
//! and MQTT filter matching.

use serde::Deserialize;

/// A state topic is retained, so whoever connects gets the current value; chatter is best
/// effort. There is no third class.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Class {
    State,
    Chatter,
}

impl Class {
    pub fn name(self) -> &'static str {
        match self {
            Class::State => "state",
            Class::Chatter => "chatter",
        }
    }
}

impl std::str::FromStr for Class {
    type Err = String;
    fn from_str(s: &str) -> Result<Class, String> {
        match s {
            "state" => Ok(Class::State),
            "chatter" => Ok(Class::Chatter),
            other => Err(format!(
                "{other:?} is not a topic class: it is state or chatter"
            )),
        }
    }
}

/// What becomes of a family's retained value when the thing it describes ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Ended {
    /// The value is cleared: what is retained is what is still open.
    Clears,
    /// The value stays retained as the last state of the finished thing.
    Keeps,
}

/// The families the Concierge's session holds as what is open: each is cleared when the thing it
/// describes ends.
pub const ALARMS: &str = "alarm/#";
pub const ASKS: &str = "ask/#";
pub const WATCH_ROWS: &str = "watch/#";
pub const MAIL: &str = "mail/#";
pub const DUTIES: &str = "duty/concierge/#";
pub const SESSION_AGES: &str = "session/+/age/#";
pub const RED_TESTS: &str = "test/+/red";
pub const REVIEWS: &str = "review/#";
/// Each entry into REWORK, chatter on `rework/<repo>/<item>`: `{from, event, reason, actor, tip, at}`.
pub const REWORKS: &str = "rework/#";
/// The families that keep a finished thing's last state retained.
pub const PRS: &str = "pr/+/+";
pub const ISSUES: &str = "issue/+/+";
/// Each workflow's latest finished `workflow_dispatch` run, on `run/<repo>/<workflow>`, retained:
/// `{run, workflow, conclusion, url, branch, sha, actor, at}`.
pub const RUNS: &str = "run/+/+";

/// The test registry's deny list, retained: `{digest, at}`, published by the write that changed it.
pub const DENY_LIST: &str = "registry/denylist";

/// The store server has bound its socket, retained: `{release, at}`.
pub const SERVE_LC: &str = "serve/spira-lc";

/// The store server took its writer-grant verdict again, retained: `{at}`.
pub const WRITER_GRANTS: &str = "serve/writer-grants";

/// Whether the world is running, draining or halted, retained: `{state, by, why, at, halted_planes}`.
pub const WORLD_STATE: &str = "world/state";

/// Every scoped stop, reservation, overload hold and capacity pause that stands, retained and
/// cleared when lifted.
pub const STOPS: &str = "stop/#";

/// The topic of the stop keyed `scope`.
pub fn stop(scope: &str) -> String {
    format!("stop/{}", crate::segment(scope))
}

/// What the gate last recorded of a repository's reds, retained: `{branch, bead, tree, reason,
/// outcome, verdict, at}`. Four levels, so [`GATE_JOBS`] does not read it as a job.
pub const GATE_YIELDS: &str = "gate/+/yield/record";

/// A standing no-verdict streak, retained and cleared with its counters, keyed by the bead or, for
/// a host-wide reason, by the reason: `{branch, reason,
/// outcome, count, at}`.
pub const NOVERDICTS: &str = "gate/+/+/noverdict";

pub fn noverdict(repo: &str, key: &str) -> String {
    format!(
        "gate/{}/{}/noverdict",
        crate::segment(repo),
        crate::segment(key)
    )
}

/// The test code review of a bead's tip once it has ended, retained: `{verdict, ended_by, at}`.
pub const TEST_REVIEW_ENDS: &str = "test-review/+/+";

pub fn test_review_end(bead: &str, tip: &str) -> String {
    format!(
        "test-review/{}/{}",
        crate::segment(bead),
        crate::segment(&tip[..tip.len().min(12)])
    )
}

/// The queue's admission throttle, retained while engaged and cleared when lifted:
/// `{since, depth, since_land_m}`.
pub const QUEUE_THROTTLE: &str = "throttle/queue";

/// Each bead's latest lapsed claim, retained until its branch is destroyed: `{quiet, last, tip, at}`.
pub const LAPSES: &str = "claim/+/lapsed";

pub fn lapsed(bead: &str) -> String {
    format!("claim/{}/lapsed", crate::segment(bead))
}

/// The cockpit collector's merged snapshot, retained: its `KEY='VALUE'` lines as one JSON string.
pub const COCKPIT_SNAPSHOT: &str = "cockpit/snapshot";

/// What the units that ended in the last hour used, retained: [`crate::costs::Costs`].
pub const UNIT_COSTS: &str = "cost/units";

/// Every bead's lifecycle state, retained: `{state, from, actor, at}`.
pub const BEAD_STATES: &str = "bead/+/state";

pub fn bead_state(id: &str) -> String {
    format!("bead/{id}/state")
}

/// The bead a [`bead_state`] topic is of.
pub fn bead_of_state(topic: &str) -> Option<&str> {
    topic
        .strip_prefix("bead/")?
        .strip_suffix("/state")
        .filter(|id| !id.is_empty() && !id.contains('/'))
}

/// Each content bead closed or reopened, as it is committed (chatter, not retained): `{status}`.
pub const BEAD_CONTENTS: &str = "bead/+/content";

pub fn bead_content(id: &str) -> String {
    format!("bead/{id}/content")
}

/// Each bead the content store files, as it is committed (chatter, not retained):
/// `{id, title, issue_type, created_at, labels, metadata}`, the row a listing would show.
pub const BEAD_FILINGS: &str = "bead/+/filed";

pub fn bead_filed(id: &str) -> String {
    format!("bead/{id}/filed")
}

pub enum Segment<'a> {
    Literal(&'a str),
    Any,
}

impl Segment<'_> {
    fn admits(&self, word: &str) -> bool {
        match self {
            Segment::Literal(l) => *l == word,
            Segment::Any => !word.is_empty(),
        }
    }
}

/// The family `topic` is recorded under: the first level kept, and each later level that holds
/// anything outside `a-z` (ids, ages, numbers) replaced by `+`. It is itself an MQTT filter
/// selecting `topic`.
pub fn family(topic: &str) -> String {
    let levels = topic.split('/').enumerate();
    let levels = levels.map(|(i, level)| {
        if i == 0 || level.bytes().all(|b| b.is_ascii_lowercase()) {
            level
        } else {
            "+"
        }
    });
    levels.collect::<Vec<_>>().join("/")
}

/// Whether `filter` is one a broker takes: `+` and `#` each a whole level, `#` only the last.
pub fn filter_is_well_formed(filter: &str) -> bool {
    let words: Vec<&str> = filter.split('/').collect();
    !filter.is_empty()
        && !filter.contains('\0')
        && words.iter().enumerate().all(|(i, w)| match *w {
            "+" => true,
            "#" => i + 1 == words.len(),
            w => !w.contains(['+', '#']),
        })
}

/// Whether the well-formed filter could select a topic of the recorded `family`, whose `+`
/// levels each stand for any one level.
pub fn filter_meets_family(filter: &str, family: &str) -> bool {
    let filter: Vec<&str> = filter.split('/').collect();
    let pattern = family.split('/').map(|l| {
        if l == "+" {
            Segment::Any
        } else {
            Segment::Literal(l)
        }
    });
    filter_meets(&filter, &pattern.collect::<Vec<_>>())
}

fn filter_meets(filter: &[&str], pattern: &[Segment]) -> bool {
    match filter.split_first() {
        None => pattern.is_empty(),
        Some((&"#", _)) => true,
        Some((word, rest)) => pattern
            .split_first()
            .is_some_and(|(p, more)| (*word == "+" || p.admits(word)) && filter_meets(rest, more)),
    }
}

/// Whether the well-formed subscription filter selects the concrete `topic`.
pub fn filter_selects(filter: &str, topic: &str) -> bool {
    let filter: Vec<&str> = filter.split('/').collect();
    filter_meets(
        &filter,
        &topic.split('/').map(Segment::Literal).collect::<Vec<_>>(),
    )
}

/// Every gate job's topic: each of its moves is retained there.
pub const GATE_JOBS: &str = "gate/+/+";

/// The fields that make two state values of `topic` the same value; none means all of it. A
/// restarted bridge says a bead's state again without who moved it or from where, and a round's
/// event stands while its pass's progress moves beside it.
pub fn identity(topic: &str) -> &'static [&'static str] {
    if filter_selects("bead/+/state", topic) {
        &["state", "at"]
    } else if filter_selects(crate::round::FILTER, topic) {
        &["kind", "by", "at", "fields"]
    } else {
        &[]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(t1b3e9l)]
    #[test]
    fn a_review_ends_on_a_topic_of_its_bead_and_tip_prefix_that_its_filter_selects() {
        let t = test_review_end("sp-a", "0123456789abcdef0123");
        assert_eq!(t, "test-review/sp-a/0123456789ab");
        assert!(filter_selects(TEST_REVIEW_ENDS, &t));
    }

    #[test_id(tpedv1y)]
    #[test]
    fn a_topics_family_keeps_the_first_level_and_wildcards_every_level_not_of_lowercase_letters() {
        for (topic, want) in [
            ("bead/sp-8wkgbs/state", "bead/+/state"),
            ("bead/sp-a/sessions", "bead/+/sessions"),
            ("session/sp-a/state", "session/+/state"),
            ("session/sp-a/age/15m", "session/+/age/+"),
            ("test/t274ltk/red", "test/+/red"),
            ("gate/spira/sp-a", "gate/spira/+"),
            ("round/spira/r-1", "round/spira/+"),
            ("pr/spira/7", "pr/spira/+"),
            ("progress/sp-a", "progress/+"),
            ("publisher/lc-serve", "publisher/+"),
            ("release/active", "release/active"),
            ("host/pressure", "host/pressure"),
            ("publisher/queue", "publisher/queue"),
            ("subscriber/concierge", "subscriber/concierge"),
            ("sp-a", "sp-a"),
            ("a/B/c", "a/+/c"),
            ("a/b_c/d", "a/+/d"),
        ] {
            assert_eq!(family(topic), want, "{topic}");
        }
    }

    #[test_id(tn8c8yg)]
    #[test]
    fn a_filter_is_well_formed_when_its_wildcards_are_whole_levels_and_hash_is_last() {
        for yes in ["bead/+/state", "nosuch/#", "#", "+", "a//b"] {
            assert!(filter_is_well_formed(yes), "{yes}");
        }
        for no in ["bead/#/state", "bead/a+/state", "a/#/b", "a/b#", "a\0", ""] {
            assert!(!filter_is_well_formed(no), "{no:?}");
        }
    }

    #[test_id(tkf58bj)]
    #[test]
    fn a_filter_meets_a_recorded_family_whose_plus_stands_for_any_one_level() {
        for (filter, family) in [
            ("bead/sp-a/state", "bead/+/state"),
            ("bead/+/state", "bead/+/state"),
            ("bead/#", "bead/+/state"),
            ("session/+/age/45m", "session/+/age/+"),
        ] {
            assert!(filter_meets_family(filter, family), "{filter} {family}");
        }
        for (filter, family) in [
            ("bead/+/nosuch", "bead/+/state"),
            ("bead/+", "bead/+/state"),
            ("nosuch/#", "bead/+/state"),
        ] {
            assert!(!filter_meets_family(filter, family), "{filter} {family}");
        }
    }

    #[test_id(t0c0ich)]
    #[test]
    fn a_filter_selects_a_topic_by_mqtt_wildcards() {
        for (filter, topic) in [
            ("a/+/c", "a/b/c"),
            ("a/#", "a"),
            ("a/#", "a/b/c"),
            ("#", "a/b"),
            ("a/b", "a/b"),
        ] {
            assert!(filter_selects(filter, topic), "{filter} {topic}");
        }
        for (filter, topic) in [
            ("a/+", "a/b/c"),
            ("a/b", "a"),
            ("a/c", "a/b"),
            ("a/b/c", "a/b"),
        ] {
            assert!(!filter_selects(filter, topic), "{filter} {topic}");
        }
    }
}
