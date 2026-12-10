use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::review_topics::{self, SayReview};
use super::{Deliver, Publish};
use crate::world::Watched;

/// The program's half of a deliver: one comment, read through the configured reader.
pub const COMMENT: &str = "margin.comment";
/// The program's half of a publish: `cr unseal`, or a design page's pass read.
pub const UNSEAL: &str = "margin.unseal";
/// The batch a deliver or publish answered, marked done.
pub const DONE: &str = "margin.done";
/// How long each request to the program may take: `cr unseal`'s own bound and a margin.
pub const PROGRAM_DEADLINE_MS: u64 = (crate::margin_comments::PUBLISH_CALL_SECS + 10) * 1000;

/// What the program read: the line the effect answers, and the review event to publish first.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Read {
    pub note: String,
    pub say: Option<(String, Value)>,
}

/// `margin.deliver` and `margin.publish` as the scheduler runs them: the reads, `cr unseal` and the
/// done record are asked of the program (`ask(effect, input)`); the review event is published here,
/// before the done record, so a failed publish leaves the act to be tried again.
pub fn run(
    ask: &dyn Fn(&str, &str) -> Result<String, String>,
    say: SayReview,
    read: &str,
    input: &str,
) -> Result<String, String> {
    let r: Read = serde_json::from_str(&ask(read, input)?)
        .map_err(|e| format!("{read}: unreadable answer: {e}"))?;
    if let Some((topic, value)) = &r.say {
        say(topic, value)?;
    }
    ask(DONE, input)?;
    Ok(r.note)
}

/// The sequence, batch and resume point a deliver or publish input names.
#[derive(Deserialize)]
struct Batch {
    seq: u64,
    batch: Vec<u64>,
    through: u64,
}

/// Marks one sequence done within its batch and moves the resume point: `margin.changed`'s `record_done`.
pub type RecordDone<'a> = &'a dyn Fn(u64, &[u64], u64) -> Result<(), String>;

/// [`DONE`]: `record` over the batch `input` names.
pub fn done(record: RecordDone, input: &str) -> Result<String, String> {
    let b: Batch = serde_json::from_str(input).map_err(|e| format!("{DONE}: bad input: {e}"))?;
    record(b.seq, &b.batch, b.through)?;
    Ok(format!("done {}", b.seq))
}

fn answer(r: Read) -> Result<String, String> {
    serde_json::to_string(&r).map_err(|e| e.to_string())
}

impl Watched<'_> {
    /// [`COMMENT`] through the configured reader.
    pub fn margin_comment(&self, input: &str) -> Result<String, String> {
        let margin =
            margin_client::HttpMargin::configured(|k: &str| spira_config::process::cfg(k))?;
        self.margin_comment_with(&margin, &margin.base, input)
    }

    /// [`COMMENT`] over `margin`, whose address `base` links a collection neither `cr` nor `design-review` posted.
    pub fn margin_comment_with(
        &self,
        margin: &dyn margin_client::Margin,
        base: &str,
        input: &str,
    ) -> Result<String, String> {
        let d: Deliver =
            serde_json::from_str(input).map_err(|e| format!("margin.deliver: bad input: {e}"))?;
        let (topic, value) = review_topics::comment(margin, base, &self.run_dir, &d)?;
        answer(Read {
            note: format!("comment {} published on {topic}", d.comment),
            say: Some((topic, value)),
        })
    }

    /// [`UNSEAL`]: `cr unseal` for the open review holding the published collection (`cr` refuses
    /// any other state, so a replay skips it), or the pass on a design page, read through the
    /// configured reader.
    pub fn margin_unseal(&self, input: &str) -> Result<String, String> {
        self.margin_unseal_with(
            &|| {
                let margin =
                    margin_client::HttpMargin::configured(|k: &str| spira_config::process::cfg(k))?;
                Ok(Box::new(margin))
            },
            input,
        )
    }

    /// [`Self::margin_unseal`] with the reader a design collection needs, built only when one is.
    pub fn margin_unseal_with(
        &self,
        reader: &dyn Fn() -> Result<Box<dyn margin_client::Margin>, String>,
        input: &str,
    ) -> Result<String, String> {
        use crate::margin_comments::PUBLISH_CALL_SECS;
        let p: Publish =
            serde_json::from_str(input).map_err(|e| format!("margin.publish: bad input: {e}"))?;
        let review = cr::record::all(&self.run_dir)?
            .into_iter()
            .find(|r| r.collection.as_deref() == Some(p.collection.as_str()));
        let design = if review.is_none() {
            design_review::by_collection(&self.run_dir, &p.collection)
        } else {
            None
        };
        let read = |note: String| Read { note, say: None };
        answer(match review {
            None => match design {
                Some(d) if d.state != "open" => read(format!(
                    "design {} is {}; nothing to publish",
                    d.page, d.state
                )),
                Some(d) => {
                    let said = std::cell::RefCell::new(None);
                    let note = review_topics::design_published(
                        reader()?.as_ref(),
                        &|t, v| {
                            *said.borrow_mut() = Some((t.to_string(), v.clone()));
                            Ok(())
                        },
                        &d,
                    )?;
                    Read {
                        note,
                        say: said.into_inner(),
                    }
                }
                None => read("not a code review".to_string()),
            },
            Some(r) if r.state != cr::record::State::Open => read(format!(
                "review {:03} is {}; nothing to unseal",
                r.number,
                r.state.as_str()
            )),
            Some(r) => {
                let cr = spira_config::release_env::tool("cr")?;
                let out = spira_config::bounded::bounded_for(cr, &PUBLISH_CALL_SECS.to_string())
                    .args(["unseal", "--review", &format!("{:03}", r.number)])
                    .output()
                    .map_err(|e| format!("cr: {e}"))?;
                if !out.status.success() {
                    return Err(format!(
                        "cr exited {}: {}",
                        out.status,
                        String::from_utf8_lossy(&out.stderr).trim()
                    ));
                }
                read(String::from_utf8_lossy(&out.stdout).trim().to_string())
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test_id(tks7yil)]
    #[test]
    fn a_read_is_published_before_its_batch_is_marked_done_and_a_failed_publish_marks_nothing() {
        let told = RefCell::new(vec![]);
        let ask = |effect: &str, _: &str| {
            told.borrow_mut().push(effect.to_string());
            Ok(if effect == DONE {
                "done 3".to_string()
            } else {
                answer(Read {
                    note: "comment c published on review/001".into(),
                    say: Some(("review/001".into(), serde_json::json!({ "c": 1 }))),
                })?
            })
        };
        let say = |t: &str, _: &Value| {
            told.borrow_mut().push(format!("say {t}"));
            Ok(())
        };
        assert_eq!(
            run(&ask, &say, COMMENT, "{}"),
            Ok("comment c published on review/001".into())
        );
        assert_eq!(*told.borrow(), [COMMENT, "say review/001", DONE]);
        told.borrow_mut().clear();
        let refused = |_: &str, _: &Value| Err("broker down".to_string());
        assert!(run(&ask, &refused, COMMENT, "{}").is_err());
        assert_eq!(*told.borrow(), [COMMENT]);
    }

    #[test_id(tqn34z9)]
    #[test]
    fn a_done_records_the_batch_its_input_names() {
        let got = RefCell::new(None);
        let record = |seq: u64, batch: &[u64], through: u64| {
            *got.borrow_mut() = Some((seq, batch.to_vec(), through));
            Ok(())
        };
        let input = r#"{"collection":"c","seq":4,"batch":[2,3],"through":9}"#;
        assert_eq!(done(&record, input), Ok("done 4".into()));
        assert_eq!(*got.borrow(), Some((4, vec![2, 3], 9)));
        assert!(done(&record, "x").unwrap_err().contains("bad input"));
    }
}
