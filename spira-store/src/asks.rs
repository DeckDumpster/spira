//! The open asks, as `spira-lc list-asks` prints them: the one record every count of them reads.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// What a title says after the rulings found for its question; the repeat checks read past it.
pub const FOUND_MARK: &str = " — rulings found: ";

const RULING_LABEL: &str = "ruling:";
const NONE_LABEL: &str = "ruling-lookup:none";
const FAILED_LABEL: &str = "ruling-lookup:failed";

pub fn without_rulings(title: &str) -> &str {
    title.split(FOUND_MARK).next().unwrap_or(title)
}

/// How the ruling lookup for a question ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Lookup {
    /// Best match first, never empty.
    Found(Vec<String>),
    NoneFound,
    Failed,
}

impl Lookup {
    /// The ask bead's labels. The rank keeps the best match first in a store that sorts them.
    pub fn labels(&self) -> Vec<String> {
        match self {
            Lookup::Found(slugs) => (slugs.iter().enumerate())
                .map(|(rank, slug)| format!("{RULING_LABEL}{rank:02}:{slug}"))
                .collect(),
            Lookup::NoneFound => vec![NONE_LABEL.into()],
            Lookup::Failed => vec![FAILED_LABEL.into()],
        }
    }

    /// `None` when the question records no lookup, which is neither "none found" nor "failed".
    pub fn read(labels: &[String], title: &str) -> Option<Lookup> {
        let mut ranked: Vec<&str> = (labels.iter())
            .filter_map(|l| l.strip_prefix(RULING_LABEL))
            .collect();
        ranked.sort_unstable();
        let mut slugs: Vec<String> = (ranked.iter())
            .filter_map(|r| r.split_once(':'))
            .map(|(_, slug)| slug.to_string())
            .collect();
        if slugs.is_empty() {
            if let Some((_, named)) = title.split_once(FOUND_MARK) {
                slugs = named.split(", ").map(str::to_string).collect();
            }
        }
        let has = |label: &str| labels.iter().any(|l| l == label);
        if !slugs.is_empty() {
            Some(Lookup::Found(slugs))
        } else if has(NONE_LABEL) {
            Some(Lookup::NoneFound)
        } else {
            has(FAILED_LABEL).then_some(Lookup::Failed)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct OpenAsk {
    pub ask_id: String,
    /// `None` when the row records no readable open time.
    pub opened_at: Option<i64>,
    pub title: String,
    pub class: String,
    pub work_bead: String,
}

/// A non-array, or a row without an `ask_id`, is an error: an unreadable list is not an empty one.
pub fn parse(out: &str) -> Result<Vec<OpenAsk>, String> {
    let v: Value = serde_json::from_str(out).map_err(|e| format!("list-asks: {e}"))?;
    let rows = v.as_array().ok_or("list-asks: not an array")?;
    rows.iter()
        .map(|r| {
            let text = |k: &str| r[k].as_str().unwrap_or_default().to_string();
            let ask_id = text("ask_id");
            if ask_id.is_empty() {
                return Err(format!("list-asks: row without ask_id: {r}"));
            }
            Ok(OpenAsk {
                ask_id,
                opened_at: epoch_secs(&r["opened_at"]),
                title: text("title"),
                class: text("class"),
                work_bead: text("work_bead"),
            })
        })
        .collect()
}

/// `list-asks` prints its numbers as strings of digits.
fn epoch_secs(v: &Value) -> Option<i64> {
    v.as_i64().or_else(|| {
        v.as_str()
            .filter(|s| s.bytes().all(|b| b.is_ascii_digit()))?
            .parse()
            .ok()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lc_call::fake;

    #[test_id(tx9u5up)]
    #[test]
    fn the_shared_fixture_parses_to_its_three_asks() {
        let ids: Vec<_> = parse(&fake::open_asks_json())
            .unwrap()
            .into_iter()
            .map(|a| a.ask_id)
            .collect();
        assert_eq!(ids, fake::OPEN_ASK_IDS);
    }

    #[test_id(tmcwwtq)]
    #[test]
    fn the_open_time_is_read_as_list_asks_prints_it() {
        let at = |row: &str| parse(row).unwrap()[0].opened_at;
        assert_eq!(
            at(r#"[{"ask_id":"a","opened_at":"1796607953"}]"#),
            Some(1796607953)
        );
        assert_eq!(
            at(r#"[{"ask_id":"a","opened_at":1796607953}]"#),
            Some(1796607953)
        );
        for unreadable in [
            "",
            r#","opened_at":null"#,
            r#","opened_at":"""#,
            r#","opened_at":"soon""#,
            r#","opened_at":"+5""#,
            r#","opened_at":1.5"#,
        ] {
            assert_eq!(
                at(&format!(r#"[{{"ask_id":"a"{unreadable}}}]"#)),
                None,
                "{unreadable}"
            );
        }
    }

    #[test_id(tb07udw)]
    #[test]
    fn a_non_array_or_a_row_without_an_ask_id_is_an_error_and_an_empty_array_is_none() {
        assert!(parse("{}").is_err());
        assert!(parse("").is_err());
        assert!(parse(r#"[{"title":"x"}]"#).is_err());
        assert_eq!(parse("[]").unwrap(), vec![]);
    }
}
