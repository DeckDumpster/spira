//! The claim view a decider hands the observe as a declared fact. While one is held, the claim
//! verbs the observe runs read it, and every other read of the store is refused: the observe
//! reads nothing from the control store itself.

use spira_store::lc_call::{LcError, Reply, ThreadReads};

thread_local! {
    static VIEW: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// Every read refused on this thread, for a test to see that none was asked.
#[cfg(test)]
pub(crate) mod refused {
    thread_local! {
        static LOG: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    pub(crate) fn record(read: String) {
        LOG.with_borrow_mut(|l| l.push(read));
    }
    pub(crate) fn take() -> Vec<String> {
        LOG.take()
    }
}

pub struct Held {
    _reads: ThreadReads,
}

pub fn begin(view: Option<String>) -> Held {
    VIEW.set(view);
    Held {
        _reads: ThreadReads::begin(answer),
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        VIEW.set(None);
    }
}

fn answer(argv: &[String]) -> Option<Result<Reply, LcError>> {
    if argv == ["claimable"] {
        return Some(match VIEW.with_borrow(Clone::clone) {
            Some(out) => Ok(Reply {
                code: 0,
                out,
                err: String::new(),
                read_ended: false,
            }),
            None => Err(LcError::Refused(
                "the claim view was not handed over".to_string(),
            )),
        });
    }
    #[cfg(test)]
    refused::record(argv.join(" "));
    Some(Err(LcError::Refused(format!(
        "`{}`: the observe reads the control store only through the facts it is handed",
        argv.join(" ")
    ))))
}

/// The beads the claim view names: the only ones whose worktree can decide a claim.
pub fn beads_of(view: &str) -> Vec<String> {
    serde_json::from_str::<serde_json::Value>(view)
        .ok()
        .and_then(|v| {
            v.get("beads")?
                .as_array()?
                .iter()
                .map(|b| Some(b.get("bead_id")?.as_str()?.to_string()))
                .collect()
        })
        .unwrap_or_default()
}

/// The revision the claim view was read at.
pub fn rev_of(view: &str) -> Option<u64> {
    serde_json::from_str::<serde_json::Value>(view)
        .ok()?
        .get("rev")?
        .as_u64()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(words: &[&str]) -> Result<String, LcError> {
        let argv: Vec<String> = words.iter().map(|w| w.to_string()).collect();
        answer(&argv)
            .expect("every read is answered")
            .map(|r| r.out)
    }

    #[test_id(t7oogda)]
    #[test]
    fn a_claimable_read_is_answered_by_the_handed_view_and_every_other_read_is_refused() {
        let view = r#"{"rev":9,"beads":[]}"#;
        let _held = begin(Some(view.to_string()));
        assert_eq!(read(&["claimable"]).unwrap(), view);
        assert!(matches!(read(&["list"]), Err(LcError::Refused(_))));
        assert!(matches!(
            read(&["claimable", "--json"]),
            Err(LcError::Refused(_))
        ));
    }

    #[test_id(t5hzd40)]
    #[test]
    fn with_no_view_handed_the_claimable_read_is_refused_and_the_view_ends_when_dropped() {
        {
            let _held = begin(None);
            assert!(matches!(read(&["claimable"]), Err(LcError::Refused(_))));
        }
        let _again = begin(Some("{}".into()));
        drop(_again);
        assert!(VIEW.with_borrow(Option::is_none));
    }

    #[test_id(tkv3m8c)]
    #[test]
    fn the_revision_is_the_views_own_and_a_view_without_one_has_none() {
        assert_eq!(rev_of(r#"{"rev":9,"beads":[]}"#), Some(9));
        assert_eq!(rev_of(r#"{"beads":[]}"#), None);
        assert_eq!(rev_of("not json"), None);
        assert_eq!(
            beads_of(r#"{"rev":9,"beads":[{"bead_id":"sp-a"}]}"#),
            ["sp-a"]
        );
        assert!(beads_of("not json").is_empty());
    }
}
