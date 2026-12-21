//! What an item is blocked on, in words an operator can act on; Loom and the terminal pane both
//! read it from here.

use crate::lcview::{age, bead_ids_in, AskRow, Row, Snapshot};

fn ask_of<'a>(s: &'a Snapshot, id: &str) -> Option<&'a AskRow> {
    s.asks.iter().find(|a| a.id == id)
}

fn labelled_ask(s: &Snapshot, id: &str) -> bool {
    !s.ask_label.is_empty()
        && s.meta
            .get(id)
            .is_some_and(|m| m.labels.contains(&s.ask_label))
}

/// A question for the operator: an open ask with a class, or a bead carrying the ask label. A
/// question with no class went to the Concierge.
pub fn to_operator(s: &Snapshot, id: &str) -> bool {
    match ask_of(s, id) {
        Some(a) => !a.class.is_empty(),
        None => labelled_ask(s, id),
    }
}

/// The unfinished blockers the claim judgement counts for `r`, in the order it names them.
pub fn blockers_of(s: &Snapshot, r: &Row) -> Vec<String> {
    let has = |h: &str| r.holds.iter().any(|x| x == h);
    if has("poison") {
        return Vec::new();
    }
    if has("wait") {
        let mut ids = bead_ids_in(r.reason.as_deref().unwrap_or(""));
        ids.dedup();
        ids.retain(|id| {
            s.rows.iter().any(|x| &x.id == id) || ask_of(s, id).is_some() || s.meta.contains_key(id)
        });
        return ids;
    }
    if !r.holds.is_empty() {
        return Vec::new();
    }
    r.blocker
        .iter()
        .filter(|b| !b.is_empty())
        .cloned()
        .collect()
}

fn plain_state(s: &Snapshot, id: &str) -> String {
    if let Some(a) = ask_of(s, id) {
        let since = a.opened_at.map_or_else(|| "?".into(), |t| age(s.now - t));
        let who = if a.class.is_empty() {
            "the Concierge"
        } else {
            "your answer"
        };
        return format!("waiting on {who}, {since}");
    }
    let Some(r) = s.rows.iter().find(|r| r.id == id) else {
        return if labelled_ask(s, id) {
            "waiting on your answer".into()
        } else {
            "not in the lifecycle".into()
        };
    };
    let since = age(s.now - r.since);
    if r.holds.iter().any(|h| h == "ask") {
        return format!("waiting on your answer, {since}");
    }
    if let Some(h) = r.holds.first().filter(|h| *h != "wait") {
        return format!("held ({h}), {since}");
    }
    match r.state.as_str() {
        "READY" => format!("ready, waiting for a builder, {since}"),
        "REWORK" => format!("in rework, waiting for a builder, {since}"),
        "WORKING" => format!("being built, {since}"),
        "SUBMITTED" => format!("submitted, waiting on the gate, {since}"),
        "CERTIFIED" => format!("certified, waiting for a round, {since}"),
        "IN_DELIVERY" => format!("in a round, {since}"),
        "LANDED" => "landed, not live yet".into(),
        other => format!("{}, {since}", other.to_lowercase()),
    }
}

/// `id`'s state in plain words; when it is itself blocked, on what and in what state.
pub fn state_words(s: &Snapshot, id: &str) -> String {
    if let Some(next) = s
        .rows
        .iter()
        .find(|r| r.id == id)
        .and_then(|r| blockers_of(s, r).into_iter().next())
        .filter(|n| n != id)
    {
        return format!("blocked itself on {next}, {}", plain_state(s, &next));
    }
    plain_state(s, id)
}

/// One line per unfinished blocker: id whole first, then its title and state.
pub fn note(s: &Snapshot, r: &Row) -> String {
    blockers_of(s, r)
        .iter()
        .map(|b| {
            let title = s
                .meta
                .get(b)
                .map(|m| m.title.as_str())
                .or_else(|| ask_of(s, b).map(|a| a.title.as_str()))
                .filter(|t| !t.is_empty());
            match title {
                Some(t) => format!("{b} {t} — {}", state_words(s, b)),
                None => format!("{b} — {}", state_words(s, b)),
            }
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// The ids a question holds: the item it was asked from, and every item blocked on it.
pub fn held_by(s: &Snapshot, id: &str) -> Vec<String> {
    let mut out: Vec<String> = ask_of(s, id)
        .map(|a| a.work_bead.clone())
        .filter(|w| !w.is_empty())
        .into_iter()
        .collect();
    for r in &s.rows {
        if blockers_of(s, r).iter().any(|b| b == id) && !out.contains(&r.id) {
            out.push(r.id.clone());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lcview::Meta;

    fn row(id: &str, state: &str, blocker: Option<&str>) -> Row {
        Row {
            id: id.into(),
            state: state.into(),
            blocker: blocker.map(String::from),
            since: 1000 - 20 * 60,
            ..Default::default()
        }
    }

    fn snap() -> Snapshot {
        let mut s = Snapshot {
            now: 1000,
            ..Default::default()
        };
        s.asks.push(AskRow {
            id: "sp-q".into(),
            opened_at: Some(1000 - 6 * 86400),
            title: "which way".into(),
            class: "design".into(),
            work_bead: "sp-a".into(),
        });
        s.asks.push(AskRow {
            id: "sp-c".into(),
            opened_at: Some(1000),
            class: String::new(),
            ..Default::default()
        });
        s.rows = vec![
            row("sp-a", "READY", Some("sp-q")),
            row("sp-b", "READY", Some("sp-w")),
            row("sp-w", "WORKING", None),
            row("sp-chain", "READY", Some("sp-a")),
            row("sp-conc", "READY", Some("sp-c")),
        ];
        s.meta.insert(
            "sp-w".into(),
            Meta {
                title: "the builder's work".into(),
                ..Default::default()
            },
        );
        s
    }

    fn at<'a>(s: &'a Snapshot, id: &str) -> &'a Row {
        s.rows.iter().find(|r| r.id == id).unwrap()
    }

    #[test_id(tutfa8s)]
    #[test]
    fn a_question_and_a_bead_being_built_are_named_with_their_state_and_who_moves_them() {
        let s = snap();
        assert_eq!(state_words(&s, "sp-q"), "waiting on your answer, 6d");
        assert_eq!(state_words(&s, "sp-c"), "waiting on the Concierge, 0s");
        assert_eq!(
            note(&s, at(&s, "sp-b")),
            "sp-w the builder's work — being built, 20m"
        );
    }

    #[test_id(ti5gug2)]
    #[test]
    fn a_chain_names_the_next_blocker_and_what_it_waits_on() {
        let s = snap();
        assert_eq!(
            note(&s, at(&s, "sp-chain")),
            "sp-a — blocked itself on sp-q, waiting on your answer, 6d"
        );
    }

    #[test_id(tkud9ze)]
    #[test]
    fn a_question_holds_its_work_bead_and_every_item_blocked_on_it() {
        let s = snap();
        assert_eq!(held_by(&s, "sp-q"), ["sp-a"]);
        assert_eq!(held_by(&s, "sp-a"), ["sp-chain"]);
    }

    #[test_id(t7vmng9)]
    #[test]
    fn the_view_names_what_a_question_holds_and_what_blocks_an_item() {
        let mut s = snap();
        s.repos = vec![];
        let v = crate::lcview::view(&s);
        assert_eq!(v.decide[0].note, "holds sp-a");
        let f = crate::lcview::render(&v, 120).join("\n");
        assert!(f.contains("holds sp-a"), "{f}");
    }

    #[test_id(t5y9jcx)]
    #[test]
    fn only_a_question_with_a_class_is_the_operators() {
        let s = snap();
        assert!(to_operator(&s, "sp-q"));
        assert!(!to_operator(&s, "sp-c"));
        assert!(!to_operator(&s, "sp-w"));
    }
}
