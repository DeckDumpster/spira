//! The observe read seam shared by family A: while a task holds [`ThreadReads`] with
//! [`from_view`], a store read made on its thread is answered by the held view when it holds it;
//! any other is sent, and named the first time.
//!
//! [`ThreadReads`]: spira_store::lc_call::ThreadReads

use spira_store::lc_call::{LcError, Reply};

pub fn from_view(argv: &[String]) -> Option<Result<Reply, LcError>> {
    view_read(
        argv,
        || store_view::shared().is_some(),
        &mut std::io::stderr(),
    )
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
    use super::view_read;

    #[test_id(t9dgxmp)]
    #[test]
    fn a_view_miss_is_named_once_per_read_name() {
        let mut said = Vec::new();
        let mut miss = |words: &[&str]| {
            let argv: Vec<String> = words.iter().map(|w| w.to_string()).collect();
            assert!(view_read(&argv, || true, &mut said).is_none(), "{words:?}");
            String::from_utf8_lossy(&said).into_owned()
        };
        let line = |name: &str| {
            format!("view read: the store view does not hold `{name}`; asking the store\n")
        };
        miss(&["probe-read", "sp-a"]);
        assert_eq!(miss(&["probe-read", "sp-b"]), line("probe-read"));
        miss(&["content", "probe-ref", "incident:a/b"]);
        assert_eq!(
            miss(&["content", "probe-ref", "incident:c/d"]),
            line("probe-read") + &line("content probe-ref")
        );
    }
}
