//! What the Margin source says on `review/<id>`: each comment of the operator's. `<id>` is the
//! number of the code review that posted the collection.

use std::path::Path;

use margin_client::Margin;
use serde_json::Value;
use spira_pub::{review, topics, Class, Ended, PubError, Publisher};

use deciders::margin_comments::Deliver;

/// Retains one event of a review; an `Err` leaves the act to be tried again.
pub type SayReview<'a> = &'a dyn Fn(&str, &Value) -> Result<(), String>;

fn declare(publisher: &Publisher) {
    publisher.ended_values(Ended::Clears, &[topics::REVIEWS]);
}

pub fn say(
    dial: &dyn Fn(&str) -> Result<Publisher, PubError>,
    topic: &str,
    value: &Value,
) -> Result<(), String> {
    dial("margin-reviews")
        .and_then(|p| {
            declare(&p);
            p.publish(Class::State, topic, value)?;
            p.flush(spira_pub::report::FLUSH)
        })
        .map_err(|e| format!("{topic} not published: {e}"))
}

/// The topic and value of one comment, read through `margin`.
pub fn comment(
    margin: &dyn Margin,
    base: &str,
    run_dir: &Path,
    d: &Deliver,
) -> Result<(String, Value), String> {
    let thread = margin.thread(&d.collection, &d.thread)?;
    let his = thread
        .comments
        .iter()
        .find(|c| c.id == d.comment)
        .ok_or_else(|| format!("thread {} holds no comment {}", d.thread, d.comment))?;
    let doc = &thread.document;
    let text = margin.document_text(&doc.id, doc.version)?;
    let first = thread.anchor.first.max(1);
    let last = thread.anchor.last.max(first);
    let anchor = text
        .lines()
        .skip(first as usize - 1)
        .take((last - first) as usize + 1)
        .collect::<Vec<_>>()
        .join("\n");
    let at = if last > first {
        format!("{}:{first}-{last}", doc.path)
    } else {
        format!("{}:{first}", doc.path)
    };
    let code = cr::record::all(run_dir)?
        .into_iter()
        .find(|r| r.collection.as_deref() == Some(d.collection.as_str()));
    let (id, link, reply) = match code {
        Some(r) => (
            format!("{:03}", r.number),
            r.url,
            Some(format!(
                "cr reply --review {:03} --thread {} < reply.txt",
                r.number, d.thread
            )),
        ),
        // A collection posted by hand is still heard, under its own name.
        None => (format!("margin-{}", d.collection), None, None),
    };
    let link = link.unwrap_or_else(|| format!("{base}/c/{}", d.collection));
    let mut more = vec![("path", at.as_str()), ("thread", d.thread.as_str())];
    if let Some(reply) = &reply {
        more.push(("reply", reply));
    }
    let c = review::Comment {
        id: &d.comment,
        author: &his.author,
        anchor: &anchor,
        comment: &his.body,
    };
    Ok((
        review::topic(&id),
        review::comment(review::MARGIN, &link, &c, &more),
    ))
}

#[cfg(test)]
mod declared {
    use super::*;

    #[test_id(tax94bp)]
    #[test]
    fn the_review_topics_publisher_declares_reviews_cleared() {
        let publisher = spira_pub::Publisher::offline("margin-reviews").unwrap();
        declare(&publisher);
        assert_eq!(
            publisher.up_record()["ended"],
            serde_json::json!({"review/#": "clears"}),
        );
    }
}
