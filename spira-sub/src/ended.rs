//! What a recorded family's publishers declare becomes of its retained values when the thing
//! they describe ends.

use std::collections::BTreeMap;

use spira_pub::topics;
pub use spira_pub::Ended;

use crate::core::TopicRow;

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Kind {
    Clears,
    Keeps,
    Undeclared,
    /// Publishers declaring different kinds, each with what it declared.
    Conflict(BTreeMap<String, Ended>),
}

impl Kind {
    pub(crate) fn say(&self) -> String {
        match self {
            Kind::Clears => "ended values: cleared".to_string(),
            Kind::Keeps => "ended values: kept".to_string(),
            Kind::Undeclared => "ended values: undeclared".to_string(),
            Kind::Conflict(by) => {
                let named: Vec<String> = by
                    .iter()
                    .map(|(publisher, kind)| {
                        let word = match kind {
                            Ended::Clears => "clears",
                            Ended::Keeps => "keeps",
                        };
                        format!("{publisher} {word}")
                    })
                    .collect();
                format!("ended values: conflicting, {}", named.join(", "))
            }
        }
    }
}

fn of_rows<'a>(rows: impl Iterator<Item = &'a TopicRow>) -> Kind {
    let declared: BTreeMap<String, Ended> = rows.flat_map(|r| r.ended.clone()).collect();
    let mut kinds = declared.values();
    match kinds.next() {
        None => Kind::Undeclared,
        Some(first) if kinds.all(|k| k == first) => match first {
            Ended::Clears => Kind::Clears,
            Ended::Keeps => Kind::Keeps,
        },
        Some(_) => Kind::Conflict(declared),
    }
}

/// The kind of the families the concrete `topic` is recorded under.
pub(crate) fn of_topic(record: &[TopicRow], topic: &str) -> Kind {
    of_rows(
        record
            .iter()
            .filter(|row| topics::filter_selects(&row.family, topic)),
    )
}

/// The kind of the families a subscription's `filter` can select.
pub(crate) fn of_filter(record: &[TopicRow], filter: &str) -> Kind {
    of_rows(
        record
            .iter()
            .filter(|row| topics::filter_meets_family(filter, &row.family)),
    )
}
