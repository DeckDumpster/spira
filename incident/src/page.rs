//! The page rule: a condition declared page-on-raise pages once per raise. A page's identity is
//! its section, its condition types, the decision it asks and the raise; the steps tried are
//! evidence, never identity. State is kept in `incident alarm`'s file shape: one `<ref>\t<epoch>` row each.

use sha2::{Digest, Sha256};

/// Rows older than this are dropped: past any raise worth remembering.
pub const KEEP_S: i64 = 7 * 86_400;

/// One decision a page asks, with the default taken if nobody answers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Decision {
    pub question: String,
    pub default: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Candidate {
    pub section: String,
    /// When the condition was raised.
    pub raised_since: String,
    /// Sorted and deduplicated.
    pub conditions: Vec<String>,
    pub decision: Decision,
    /// The escalation class the section's kind asks under; `None` goes to the Concierge.
    pub class: Option<String>,
    /// What the body shows: each condition with its reason and age, the distance.
    pub facts: Vec<String>,
    /// Each step tried and its result.
    pub steps: Vec<String>,
    /// What a raised condition is about, when its type can stand for several things at once.
    pub key: String,
    /// The runbook entry the raised condition names, in place of the type's default.
    pub runbook: Option<String>,
}

impl Candidate {
    pub fn new(
        section: &str,
        raised_since: String,
        conditions: Vec<String>,
        decision: Decision,
    ) -> Candidate {
        let mut conditions = conditions;
        conditions.sort();
        conditions.dedup();
        Candidate {
            section: section.into(),
            raised_since,
            conditions,
            decision,
            class: None,
            facts: Vec::new(),
            steps: Vec::new(),
            key: String::new(),
            runbook: None,
        }
    }

    pub fn identity(&self) -> String {
        hash(&[
            &self.section,
            &self.conditions.join(","),
            &self.decision.question,
            &self.raised_since,
            &self.key,
        ])
    }

    fn owns(&self, r: &Row) -> bool {
        r.section == self.section && self.conditions.iter().any(|c| c == r.condition_type())
    }

    /// The reference an attempt to send this page is recorded under.
    pub fn reference(&self) -> String {
        format!("page:{}:{}", self.section, self.conditions.join(","))
    }

    pub fn subject(&self) -> String {
        format!("alarm: {} — {}", self.section, self.conditions.join(", "))
    }

    /// The condition, its distance and age, each step tried with its result, one decision with its
    /// default, and the runbook entry for each condition.
    pub fn body(&self) -> String {
        let mut b = format!(
            "## Question\n{}\n\n## Default\n{}\n\n## Evidence\nsection: {}\n",
            self.decision.question, self.decision.default, self.section
        );
        for f in &self.facts {
            b.push_str(&format!("{f}\n"));
        }
        b.push_str("\n## Steps tried\n");
        if self.steps.is_empty() {
            b.push_str("none\n");
        }
        for s in &self.steps {
            b.push_str(&format!("- {s}\n"));
        }
        b.push_str("\n## Runbook\n");
        for c in &self.conditions {
            b.push_str(&format!(
                "- {c}: {}\n",
                self.runbook.clone().unwrap_or_else(|| runbook(c))
            ));
        }
        if let Some(class) = &self.class {
            b.push_str(&format!(
                "\n## What was read\nlaw-escalate-decisions-not-problems and the runbook entries above: the steps tried did not clear the condition, and neither says which answer this one takes.\n\n## Class basis\nThe {} section's kind escalates its pages as {class}.\n",
                self.section
            ));
        }
        b
    }
}

/// The runbook entry for a condition type.
pub fn runbook(condition: &str) -> String {
    format!(
        "docs/runbooks/reconciler.md#{}",
        condition.to_ascii_lowercase()
    )
}

fn hash(parts: &[&str]) -> String {
    let mut h = Sha256::new();
    for p in parts {
        h.update(p.as_bytes());
        h.update([0u8]);
    }
    h.finalize()
        .iter()
        .take(8)
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// One row: what was paged, under which identity, and when it was sent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub section: String,
    pub condition: String,
    pub identity: String,
    pub sent: i64,
}

impl Row {
    /// A kept row may still carry the `raised:` its condition was once written under.
    fn condition_type(&self) -> &str {
        self.condition
            .strip_prefix("raised:")
            .unwrap_or(&self.condition)
    }

    fn reference(&self) -> String {
        [&self.section, &self.condition, &self.identity]
            .map(|s| s.replace(['|', '\t', '\n'], " "))
            .join("|")
    }
}

pub fn parse(state: &str) -> Vec<Row> {
    state
        .lines()
        .filter_map(|l| {
            let (r, t) = l.rsplit_once('\t')?;
            // Fields past the identity are ignored: a kept row may carry two more.
            let mut p = r.split('|');
            let (section, condition, identity) = (p.next()?, p.next()?, p.next()?);
            Some(Row {
                section: section.into(),
                condition: condition.into(),
                identity: identity.into(),
                sent: t.parse().ok()?,
            })
        })
        .collect()
}

pub fn render(rows: &[Row]) -> String {
    rows.iter()
        .map(|r| format!("{}\t{}\n", r.reference(), r.sent))
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    Send,
    Quiet,
}

/// What `c` does given the rows already kept.
pub fn decide(rows: &[Row], c: &Candidate) -> Verdict {
    let identity = c.identity();
    let seen = rows.iter().any(|r| c.owns(r) && r.identity == identity);
    if seen {
        Verdict::Quiet
    } else {
        Verdict::Send
    }
}

/// The rows after `c` was sent at `now`.
pub fn sent(rows: &[Row], c: &Candidate, now: i64) -> Vec<Row> {
    let mut out: Vec<Row> = rows
        .iter()
        .filter(|r| now - r.sent < KEEP_S)
        .cloned()
        .collect();
    for cond in &c.conditions {
        out.push(Row {
            section: c.section.clone(),
            condition: cond.clone(),
            identity: c.identity(),
            sent: now,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(conds: &[&str], steps: &[&str]) -> Candidate {
        let mut c = Candidate::new(
            "DwarfFleet/repo-b",
            "t0".into(),
            conds.iter().map(|s| s.to_string()).collect(),
            Decision {
                question: "q".into(),
                default: "d".into(),
            },
        );
        c.steps = steps.iter().map(|s| s.to_string()).collect();
        c
    }

    #[test_id(tk2lxoa)]
    #[test]
    fn identity_is_section_conditions_and_decision_never_the_steps() {
        let a = page(&["B", "A"], &["hold-member: refused"]);
        let b = page(&["A", "B", "A"], &["concurrency: failed"]);
        assert_eq!(a.conditions, ["A", "B"]);
        assert_eq!(a.identity(), b.identity());
        assert_ne!(a.steps, b.steps);
        let mut c = a.clone();
        c.decision.question = "other".into();
        assert_ne!(a.identity(), c.identity());
    }

    #[test_id(tk1ug0x)]
    #[test]
    fn rows_round_trip_and_a_malformed_row_is_dropped() {
        let c = page(&["A"], &[]);
        let rows = sent(&[], &c, 1000);
        assert_eq!(parse(&render(&rows)), rows);
        assert!(parse("junk\nx|y\t5\na|b|c|d|e\tnot-a-number\n").is_empty());
    }

    #[test_id(t99d9vs)]
    #[test]
    fn a_raise_pages_once_whatever_the_cap_and_a_new_raise_pages_again() {
        let raise = |since: &str| {
            Candidate::new(
                "DwarfFleet/r",
                since.into(),
                vec!["LaneBlocked".into()],
                Decision {
                    question: "q".into(),
                    default: "d".into(),
                },
            )
        };
        let rows = sent(&[], &raise("t1"), 1000);
        assert_eq!(decide(&rows, &raise("t1")), Verdict::Quiet);
        assert_eq!(
            decide(&rows, &raise("t2")),
            Verdict::Send,
            "a new raise is not quieted by an earlier one"
        );
        let rows = sent(&rows, &raise("t2"), 1120);
        assert_eq!(rows.len(), 2, "a raise keeps the earlier raise's row");
        assert!(
            sent(&rows, &raise("t3"), 1000 + KEEP_S).len() == 2,
            "rows past KEEP_S are dropped"
        );
    }

    #[test_id(t4zmhiq)]
    #[test]
    fn a_row_is_keyed_by_its_condition_and_one_kept_under_the_raised_prefix_still_quiets_its_raise()
    {
        let raise = Candidate::new(
            "DwarfFleet/r",
            "t1".into(),
            vec!["A".into()],
            Decision {
                question: "q".into(),
                default: "d".into(),
            },
        );
        let rows = sent(&[], &raise, 1000);
        assert_eq!(rows[0].condition, "A");
        let kept = parse(&format!(
            "DwarfFleet/r|raised:A|{}|0123abcd|sp-ask\t1000\n",
            raise.identity()
        ));
        assert_eq!(
            decide(&kept, &raise),
            Verdict::Quiet,
            "a page already sent is not sent again after an upgrade"
        );
    }

    #[test_id(tr9l08g)]
    #[test]
    fn the_body_carries_the_evidence_one_decision_and_the_runbook() {
        let mut c = page(
            &["StackedOnUndrivenParent"],
            &["hold-member: refused (no-hold-target)"],
        );
        c.facts.push("distance: 3.0".into());
        let b = c.body();
        for want in [
            "## Question\nq",
            "## Default\nd",
            "distance: 3.0",
            "- hold-member: refused",
            "docs/runbooks/reconciler.md#stackedonundrivenparent",
        ] {
            assert!(b.contains(want), "{want} missing from {b}");
        }
        assert!(!b.contains("## Class basis") && !b.contains("## What was read"));
        c.class = Some("policy".into());
        c.steps.clear();
        let b = c.body();
        assert!(b.contains("## Class basis") && b.contains("none\n"), "{b}");
        assert!(b.contains("## What was read\n"), "{b}");
        assert_eq!(
            c.reference(),
            "page:DwarfFleet/repo-b:StackedOnUndrivenParent"
        );
        assert!(c.subject().contains("DwarfFleet/repo-b"));
    }
}
