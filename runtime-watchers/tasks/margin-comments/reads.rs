use crate::review_topics::{self, SayReview};
use crate::world::Watched;
use std::path::Path;

/// Marks one comment's sequence delivered: `margin.changed`'s `record_done`.
pub type RecordDone<'a> = &'a dyn Fn(&Path, u64, &[u64], u64) -> Result<(), String>;

impl Watched<'_> {
    /// Publishes one comment of the operator's in the reader on its review's topic, read through the configured reader.
    pub fn margin_deliver(
        &self,
        say: SayReview,
        done: RecordDone,
        input: &str,
    ) -> Result<String, String> {
        let margin =
            margin_client::HttpMargin::configured(|k: &str| spira_config::process::cfg(k))?;
        self.margin_deliver_with(&margin, &margin.base, say, done, input)
    }

    /// [`Self::margin_deliver`] over `margin`, whose address `base` links a collection neither `cr` nor `design-review` posted.
    pub fn margin_deliver_with(
        &self,
        margin: &dyn margin_client::Margin,
        base: &str,
        say: SayReview,
        done: RecordDone,
        input: &str,
    ) -> Result<String, String> {
        use crate::margin_comments::Deliver;
        let d: Deliver =
            serde_json::from_str(input).map_err(|e| format!("margin.deliver: bad input: {e}"))?;
        let (topic, value) = review_topics::comment(margin, base, &self.run_dir, &d)?;
        say(&topic, &value)?;
        done(&self.run_dir, d.seq, &d.batch, d.through)?;
        Ok(format!("comment {} published on {topic}", d.comment))
    }

    /// Runs `cr unseal` for the open review holding the published collection; `cr` refuses any other state, so a replay skips it.
    pub fn margin_publish(
        &self,
        say: SayReview,
        done: RecordDone,
        input: &str,
    ) -> Result<String, String> {
        self.margin_publish_with(
            &|| {
                let margin =
                    margin_client::HttpMargin::configured(|k: &str| spira_config::process::cfg(k))?;
                Ok(Box::new(margin))
            },
            say,
            done,
            input,
        )
    }

    /// [`Self::margin_publish`] with the reader a design collection needs, built only when one is.
    pub fn margin_publish_with(
        &self,
        reader: &dyn Fn() -> Result<Box<dyn margin_client::Margin>, String>,
        say: SayReview,
        done: RecordDone,
        input: &str,
    ) -> Result<String, String> {
        use crate::margin_comments::{Publish, PUBLISH_CALL_SECS};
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
        let note = match review {
            None => match design {
                Some(d) if d.state != "open" => {
                    format!("design {} is {}; nothing to publish", d.page, d.state)
                }
                Some(d) => review_topics::design_published(reader()?.as_ref(), say, &d)?,
                None => "not a code review".to_string(),
            },
            Some(r) if r.state != cr::record::State::Open => format!(
                "review {:03} is {}; nothing to unseal",
                r.number,
                r.state.as_str()
            ),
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
                String::from_utf8_lossy(&out.stdout).trim().to_string()
            }
        };
        done(&self.run_dir, p.seq, &p.batch, p.through)?;
        Ok(note)
    }
}
