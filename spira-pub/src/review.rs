//! The retained `review/<id>` topic: one review put in front of the operator, from opened to its
//! verdict, whichever surface they read it on. Every payload names its `kind`, surface and link,
//! because the retained value is the latest event only.

use serde_json::{json, Value};

use crate::report::{Bus, Reporter};
use crate::segment;
use crate::topics::Ended;

pub const OPENED: &str = "opened";
pub const COMMENT: &str = "comment";
/// The operator finished a pass in the reader; the verdict is still to be executed.
pub const PUBLISHED: &str = "published";
pub const APPROVED: &str = "approved";
pub const CLOSED: &str = "closed";

pub const DOC: &str = "doc";
pub const MARGIN: &str = "margin";

/// The most characters of one free-text field, so a long comment is cut rather than refused
/// for the payload's size.
const TEXT_CHARS: usize = 16 * 1024;

/// Retains one review's latest event on its topic; `Err` is an event the broker did not take.
pub type Say = Box<dyn Fn(&str, &Value) -> Result<(), String>>;

/// `Say` on `bus`, as the publisher `name`.
pub fn say_on(bus: Bus, name: &str) -> Say {
    let reporter = Reporter {
        bus,
        name: name.to_string(),
    };
    Box::new(move |topic, value| {
        reporter
            .publisher_ended(Ended::Clears, crate::topics::REVIEWS)
            .and_then(|p| crate::report::retain_on(&p, topic, Some(value)))
            .map_err(|e| e.to_string())
    })
}

pub fn topic(id: &str) -> String {
    format!("review/{}", segment(id))
}

fn text(s: &str) -> String {
    s.chars().take(TEXT_CHARS).collect()
}

fn head(kind: &str, surface: &str, link: &str) -> Value {
    json!({"kind": kind, "surface": surface, "link": link})
}

fn with(mut value: Value, fields: &[(&str, &str)]) -> Value {
    for (k, v) in fields {
        value[*k] = json!(text(v));
    }
    value
}

pub fn opened(surface: &str, link: &str, ask: &str) -> Value {
    with(head(OPENED, surface, link), &[("ask", ask.trim())])
}

/// One comment: its id, who wrote it, the text it anchors to and what they said.
pub struct Comment<'a> {
    pub id: &'a str,
    pub author: &'a str,
    pub anchor: &'a str,
    pub comment: &'a str,
}

/// `more` is what a surface can add: where the anchor is, and how to answer.
pub fn comment(surface: &str, link: &str, c: &Comment, more: &[(&str, &str)]) -> Value {
    let value = with(
        head(COMMENT, surface, link),
        &[
            ("id", c.id),
            ("author", c.author),
            ("anchor", c.anchor),
            ("comment", c.comment.trim_end()),
        ],
    );
    with(value, more)
}

/// `published`, `approved` or `closed`, with whatever that act has to say.
pub fn verdict(kind: &str, surface: &str, link: &str, more: &[(&str, &str)]) -> Value {
    with(head(kind, surface, link), more)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(t5t3ndw)]
    #[test]
    fn a_review_id_is_one_topic_level() {
        assert_eq!(topic("wiki/a+b#"), "review/wiki-a-b-");
    }

    #[test_id(tfo1t8z)]
    #[test]
    fn a_long_comment_is_cut_rather_than_made_too_large_to_publish() {
        let long = "x".repeat(TEXT_CHARS + 1);
        let c = Comment {
            id: "c",
            author: "a",
            anchor: "",
            comment: &long,
        };
        let v = comment(DOC, "l", &c, &[]);
        assert_eq!(v["comment"].as_str().unwrap().len(), TEXT_CHARS);
    }
}
