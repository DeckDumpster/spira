//! The observe read seam shared by family A: while a task holds [`ThreadReads`] with
//! [`from_view`], a store read made on its thread is answered by the held view when it holds it;
//! any other is sent, and named the first time.
//!
//! [`ThreadReads`]: spira_store::lc_call::ThreadReads

use spira_store::lc_call::{LcError, Reply, ThreadReads};

pub fn from_view(argv: &[String]) -> Option<Result<Reply, LcError>> {
    view_read(
        argv,
        || store_view::shared().is_some(),
        &mut std::io::stderr(),
    )
}

thread_local! {
    static CLAIM_FACT: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// While held, this thread's `claimable` read is answered by the claim view a decider was handed
/// as a fact, and every other read as [`from_view`] answers it.
pub struct ClaimFact {
    _reads: ThreadReads,
}

impl ClaimFact {
    pub fn begin(view: Option<String>) -> ClaimFact {
        CLAIM_FACT.set(view);
        ClaimFact {
            _reads: ThreadReads::begin(from_fact),
        }
    }
}

impl Drop for ClaimFact {
    fn drop(&mut self) {
        CLAIM_FACT.set(None);
    }
}

fn from_fact(argv: &[String]) -> Option<Result<Reply, LcError>> {
    let fact = (argv == ["claimable"])
        .then(|| CLAIM_FACT.with_borrow(Clone::clone))
        .flatten();
    match fact {
        Some(out) => Some(Ok(Reply {
            code: 0,
            out,
            err: String::new(),
            read_ended: false,
        })),
        None => from_view(argv),
    }
}

fn view_read(
    argv: &[String],
    viewing: impl FnOnce() -> bool,
    out: &mut dyn std::io::Write,
) -> Option<Result<Reply, LcError>> {
    let words: Vec<&str> = argv.iter().map(String::as_str).collect();
    let held = match words.as_slice() {
        ["claimable"] => store_view::held_claim_view(),
        _ => store_view::held_reply(&words),
    };
    if held.is_none() && viewing() {
        note_miss(out, &words);
    }
    held
}

/// The verbs whose second word is a subverb; after any other it is an operand, such as an id.
const VERB_FAMILIES: [&str; 3] = ["content", "journal", "section"];

/// Names a view miss by the read's verb, once per name for this process.
fn note_miss(out: &mut dyn std::io::Write, words: &[&str]) {
    let depth = if words.first().is_some_and(|w| VERB_FAMILIES.contains(w)) {
        2
    } else {
        1
    };
    let name: Vec<&str> = words
        .iter()
        .take_while(|w| !w.starts_with('-') && !w.contains(['/', '{']))
        .take(depth)
        .copied()
        .collect();
    let name = name.join(" ");
    static SEEN: std::sync::Mutex<std::collections::BTreeSet<String>> =
        std::sync::Mutex::new(std::collections::BTreeSet::new());
    if !SEEN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(name.clone())
    {
        return;
    }
    // A diagnostic that cannot be written has nowhere else to go.
    let _ = writeln!(
        out,
        "view read: the store view does not hold `{name}`; asking the store"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(words: &[&str]) -> Vec<String> {
        words.iter().map(|w| w.to_string()).collect()
    }

    fn missed(words: &[&str], viewing: bool) -> String {
        let mut out = Vec::new();
        let held = view_read(&argv(words), || viewing, &mut out);
        assert!(held.is_none(), "no view is installed in this process");
        String::from_utf8(out).unwrap()
    }

    #[test_id(tvf8vnn)]
    #[test]
    fn a_read_the_view_misses_while_viewing_is_named_by_its_verb() {
        let said = missed(&["list", "--state", "READY"], true);
        assert_eq!(
            said,
            "view read: the store view does not hold `list`; asking the store\n"
        );
    }

    #[test_id(t6x5gn6)]
    #[test]
    fn a_miss_is_named_only_once_for_each_name() {
        assert!(!missed(&["show-once-only", "b1"], true).is_empty());
        assert_eq!(missed(&["show-once-only", "b2"], true), "");
    }

    #[test_id(te5d8x8)]
    #[test]
    fn a_read_made_with_no_view_held_says_nothing() {
        assert_eq!(missed(&["unviewed-verb"], false), "");
    }

    #[test_id(t4hddkt)]
    #[test]
    fn a_verb_with_a_subverb_is_named_with_it_and_an_operand_or_flag_ends_the_name() {
        assert!(missed(&["content", "note-sub", "b1"], true).contains("`content note-sub`"));
        assert!(missed(&["plain-verb", "sp-1/x"], true).contains("`plain-verb`"));
        assert!(missed(&["flagged", "--json", "x"], true).contains("`flagged`"));
    }

    fn read(words: &[&str]) -> Option<String> {
        from_fact(&argv(words)).map(|r| r.expect("a held answer").out)
    }

    #[test_id(t7oogda)]
    #[test]
    fn a_claimable_read_is_answered_by_the_handed_view_only_while_it_is_held() {
        let view = r#"{"rev":9,"beads":[]}"#;
        {
            let _held = ClaimFact::begin(Some(view.to_string()));
            assert_eq!(read(&["claimable"]).as_deref(), Some(view));
            assert_eq!(read(&["claimable", "--json"]), None);
            assert_eq!(read(&["list"]), None);
        }
        assert_eq!(read(&["claimable"]), None);
        let _none = ClaimFact::begin(None);
        assert_eq!(read(&["claimable"]), None);
    }

    #[test_id(t5hzd40)]
    #[test]
    fn a_claimable_read_the_view_misses_is_named_claimable() {
        assert!(missed(&["claimable"], true).contains("`claimable`"));
    }
}
