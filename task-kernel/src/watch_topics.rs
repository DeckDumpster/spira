//! The watch rows' conditions as the kit reads and writes them: what a row has published, the
//! change that takes a broker there, and the observe input that carries it.
//! The broker-facing publisher is the host's.

use std::collections::BTreeMap;

use runtime::event::{fnv1a, EffectSpec, Event, Projection};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use spira_pub::report::level;
pub use spira_pub::report::Report;

use crate::answers::{answered_spec, lost_at_restart, WATCH_PUBLISH};

pub const PUBLISH_DEADLINE_MS: u64 = 10_000;
/// One effect's input, well under the store's 65,535-byte column once journaled.
pub const CHANGE_BYTES: usize = 16 * 1024;
/// One held condition: the payload of its topic.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Condition {
    pub level: String,
    pub text: String,
    /// Epoch seconds the subject first held a condition, kept while it goes on holding one.
    pub since: u64,
    /// Epoch seconds of the pass that last changed the value.
    pub at: u64,
}

/// What one row has published, by subject.
pub type Published = BTreeMap<String, Condition>;

/// One of the conditions a row holds, with the line it was first said with: a line rebuilt
/// each pass would move with its ages, and the value with it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Standing {
    pub id: String,
    pub subject: String,
    pub line: String,
}

/// A condition's id for free `text`, such as an error: an id is never cut, so it must be short.
pub fn digest_id(prefix: &str, text: &str) -> String {
    format!("{prefix}{:016x}", fnv1a(text))
}

/// `now`, each condition that was already in `before` keeping its line.
pub fn keep(before: &[Standing], mut now: Vec<Standing>) -> Vec<Standing> {
    for c in &mut now {
        if let Some(held) = held_as(before, &c.id, &c.subject) {
            c.line.clone_from(&held.line);
        }
    }
    now
}

fn held_as<'a>(held: &'a [Standing], id: &str, subject: &str) -> Option<&'a Standing> {
    held.iter().find(|h| h.id == id && h.subject == subject)
}

/// Puts `c` ahead of the rest unless a condition of its id is already held.
pub fn lead(held: &mut Vec<Standing>, c: Standing) {
    if !held.iter().any(|h| h.id == c.id) {
        held.insert(0, c);
    }
}

const ORPHAN: &str = "orphan/";

/// The condition of a maintenance, begun at `since`, whose owner is gone: its own, beside the
/// BLIND a row pages for a store it cannot read, so neither says the other's remedy.
pub fn orphan(since: u64, line: String) -> Standing {
    Standing {
        id: format!("{ORPHAN}{since}"),
        subject: "all".into(),
        line,
    }
}

/// Drops every [`orphan`] but the one begun at `still`.
pub fn drop_orphans(held: &mut Vec<Standing>, still: Option<u64>) {
    let still = still.map(|since| format!("{ORPHAN}{since}"));
    held.retain(|c| !c.id.starts_with(ORPHAN) || Some(&c.id) == still.as_ref());
}

/// The pass over a row whose subjects may hold several conditions: each subject's lines are
/// joined in the order of `held`. Moves `published` on, and returns the effect that takes the
/// broker there, if anything changed.
pub fn stand(
    row: &str,
    published: &mut Published,
    held: &[Standing],
    now_ms: u64,
) -> Option<EffectSpec> {
    let mut lines: BTreeMap<String, String> = BTreeMap::new();
    for c in held {
        lines
            .entry(c.subject.clone())
            .and_modify(|text| *text = format!("{text}; {}", c.line))
            .or_insert_with(|| c.line.clone());
    }
    let (next, change) = settle(row, published, lines, now_ms);
    *published = next;
    change.map(|c| effect(&c, now_ms))
}

/// A condition row's topics, carried beside its own state.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Watched {
    /// What holds, each with the line it is said with.
    pub held: Vec<Standing>,
    pub published: Published,
    /// For a row that reads only what moved: whether it has read everything once for these.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub seeded: bool,
}

impl Watched {
    /// The condition `id` on `subject`: with the line it is already held with, else `line`.
    pub fn kept(&self, id: &str, subject: &str, line: impl FnOnce() -> String) -> Standing {
        self.find(id, subject).cloned().unwrap_or_else(|| Standing {
            id: id.into(),
            subject: subject.into(),
            line: line(),
        })
    }

    /// The condition `id` on `subject` if it is already held.
    pub fn find(&self, id: &str, subject: &str) -> Option<&Standing> {
        held_as(&self.held, id, subject)
    }

    /// What `row`'s observe is asked with: see [`carried`].
    pub fn input(&self, row: &str) -> String {
        carried(row, &self.published)
    }

    /// The pass at `now_ms` over everything that holds, [`bounded`]: see [`stand`]. The caller
    /// chooses each line, with [`kept`](Watched::kept) where the held one stands, since a row may
    /// also replace one; [`keep`] is for a row that never does.
    pub fn pass(&mut self, row: &str, held: Vec<Standing>, now_ms: u64) -> Option<EffectSpec> {
        self.held = bounded(held);
        stand(row, &mut self.published, &self.held, now_ms)
    }
}

/// What a row's conditions may weigh. The carry holds each line twice, in `held` and joined in
/// `published`, and is one row of the store's 65,535-byte column.
const HELD_BYTES: usize = 16 * 1024;
pub const LINE_BYTES: usize = 1024;

pub fn cut(line: &mut String, most: usize) {
    if line.len() > most {
        let end = (0..=most)
            .rev()
            .find(|i| line.is_char_boundary(*i))
            .unwrap_or(0);
        line.truncate(end);
        line.push('…');
    }
}

const MORE: &str = "more/";

/// How many conditions `c` stands for, when it is the count of those past the bound.
pub fn counted(c: &Standing) -> Option<usize> {
    c.id.strip_prefix(MORE).and_then(|n| n.parse().ok())
}

/// `held` inside [`HELD_BYTES`]: long lines are cut, and the conditions past the bound become a
/// last one counting them, on their subject if they share one, else on `all`.
pub fn bounded(held: Vec<Standing>) -> Vec<Standing> {
    let (mut kept, mut over, mut spent) = (vec![], Vec::<Standing>::new(), 0);
    for mut c in held {
        cut(&mut c.line, LINE_BYTES);
        // The JSON around a condition and its published value.
        let cost = c.id.len() + 2 * (c.subject.len() + c.line.len()) + 128;
        if over.is_empty() && spent + cost <= HELD_BYTES {
            spent += cost;
            kept.push(c);
        } else {
            over.push(c);
        }
    }
    if let Some(first) = over.first() {
        let subject = if over.iter().all(|c| c.subject == first.subject) {
            first.subject.clone()
        } else {
            "all".into()
        };
        let n: usize = over.iter().map(|c| counted(c).unwrap_or(1)).sum();
        kept.push(Standing {
            id: format!("{MORE}{n}"),
            subject,
            line: format!("and {n} more"),
        });
    }
    kept
}

/// A stamped line less its leading `<iso>` stamp and `[tag]`, whichever it has.
pub fn unstamped(line: &str) -> &str {
    let stamped = line.split_once(' ').filter(|(first, _)| {
        first.ends_with('Z') && first.starts_with(|c: char| c.is_ascii_digit())
    });
    let line = stamped.map_or(line, |(_, rest)| rest);
    line.strip_prefix('[')
        .and_then(|l| l.split_once("] "))
        .map_or(line, |(_, rest)| rest)
}

/// The effect that publishes `line` once to `watch/<row>/event`.
pub fn report(row: &str, line: &str, now_ms: u64) -> EffectSpec {
    let event = Report::new(line, now_ms / 1000);
    effect(
        &Change {
            prefix: prefix(row),
            set: Published::new(),
            clear: vec![],
            seq: 0,
            event: Some(event),
        },
        now_ms,
    )
}

/// The effect that says again whatever of `published` the publisher does not hold, for a row
/// with no observe to carry it. `None` with nothing published.
pub fn say_again(row: &str, published: &Published, now_ms: u64) -> Option<EffectSpec> {
    let input = carried(row, published);
    (!input.is_empty()).then(|| {
        EffectSpec::keyed(
            WATCH_PUBLISH,
            format!("watch/{row}/{now_ms}/held"),
            input,
            PUBLISH_DEADLINE_MS,
        )
    })
}

/// The input of one publish: the values to retain and the subjects to forget under `prefix`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Change<V = Condition> {
    pub prefix: String,
    pub set: BTreeMap<String, V>,
    pub clear: Vec<String>,
    /// The order the change was decided in: a topic already told a later one is left alone.
    /// Zero is unordered.
    #[serde(default, skip_serializing_if = "unordered")]
    pub seq: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event: Option<Report>,
}

fn unordered(seq: &u64) -> bool {
    *seq == 0
}

/// What an observe was last told had been published under `prefix`.
#[derive(Serialize, Deserialize)]
pub struct Carried<V> {
    pub prefix: String,
    pub published: BTreeMap<String, V>,
}

/// The pass at `now_ms` over `row`'s current conditions (subject → line): what the row has
/// published after it, and the change that takes the broker there, if any. A condition whose
/// line is unchanged keeps its value, `at` included.
pub fn settle(
    row: &str,
    published: &Published,
    conditions: BTreeMap<String, String>,
    now_ms: u64,
) -> (Published, Option<Change>) {
    let conditions = conditions
        .into_iter()
        .map(|(subject, text)| (subject, (level(&text).to_string(), text)))
        .collect();
    settle_levelled(row, published, conditions, now_ms)
}

/// [`settle`] for a row whose lines name priorities that are not the condition's: subject →
/// (level, line).
pub fn settle_levelled(
    row: &str,
    published: &Published,
    conditions: BTreeMap<String, (String, String)>,
    now_ms: u64,
) -> (Published, Option<Change>) {
    let now = now_ms / 1000;
    let (mut next, mut change) = (
        Published::new(),
        Change {
            prefix: prefix(row),
            set: Published::new(),
            clear: Vec::new(),
            seq: 0,
            event: None,
        },
    );
    for (subject, (level, text)) in conditions {
        let held = published.get(&subject);
        let value = match held {
            Some(held) if held.text == text => held.clone(),
            _ => {
                let value = Condition {
                    level,
                    since: held.map_or(now, |h| h.since),
                    at: now,
                    text,
                };
                change.set.insert(subject.clone(), value.clone());
                value
            }
        };
        next.insert(subject, value);
    }
    change.clear = published
        .keys()
        .filter(|s| !next.contains_key(*s))
        .cloned()
        .collect();
    let changed = !change.set.is_empty() || !change.clear.is_empty();
    (next, changed.then_some(change))
}

/// The effect that publishes `change`. Its key is the change's own: a shared one would have the
/// engine refuse a change while an earlier one is in flight, with the carry already past it.
pub fn effect(change: &Change, now_ms: u64) -> EffectSpec {
    let input = serde_json::to_string(change).unwrap_or_default();
    EffectSpec::keyed(
        WATCH_PUBLISH,
        key(&change.prefix, &input, now_ms),
        input,
        PUBLISH_DEADLINE_MS,
    )
}

/// The idempotency key of the publish of `input` under `prefix`.
pub fn key(prefix: &str, input: &str, now_ms: u64) -> String {
    format!("{prefix}/{now_ms}/{:016x}", fnv1a(input))
}

/// `change` as changes whose inputs each fit [`CHANGE_BYTES`]; one value past it goes alone.
pub fn split<V: Serialize>(change: Change<V>) -> Vec<Change<V>> {
    fn bytes(v: &impl Serialize) -> usize {
        serde_json::to_string(v).map_or(0, |s| s.len()) + 1
    }
    let empty = || Change {
        prefix: change.prefix.clone(),
        set: BTreeMap::new(),
        clear: vec![],
        seq: change.seq,
        event: None,
    };
    let (mut out, mut part, mut spent) = (vec![], empty(), 0);
    part.event.clone_from(&change.event);
    let mut room_for = |part: &mut Change<V>, cost: usize| {
        if spent > 0 && spent + cost > CHANGE_BYTES {
            out.push(std::mem::replace(part, empty()));
            spent = 0;
        }
        spent += cost;
    };
    for (subject, value) in change.set {
        room_for(&mut part, bytes(&subject) + bytes(&value));
        part.set.insert(subject, value);
    }
    for subject in change.clear {
        room_for(&mut part, bytes(&subject));
        part.clear.push(subject);
    }
    out.push(part);
    out
}

/// [`effect`] for each part of `change`'s [`split`].
pub fn effects(change: Change, now_ms: u64) -> Vec<EffectSpec> {
    split(change)
        .iter()
        .map(|part| effect(part, now_ms))
        .collect()
}

/// The effect again when `ev` says a `watch.publish` was lost with a stopping process, less
/// whatever `published` has moved past. A lost clear is in no carry, so nothing else resends it.
pub fn again(view: &Projection, ev: &Event, published: &Published) -> Option<EffectSpec> {
    let lost =
        answered_spec(view, ev).filter(|s| s.name == WATCH_PUBLISH && lost_at_restart(ev))?;
    let mut change: Change = serde_json::from_str(&lost.input).ok()?;
    // A report is chatter: a lost one is not said twice.
    change.event = None;
    change
        .set
        .retain(|subject, value| published.get(subject) == Some(value));
    change
        .clear
        .retain(|subject| !published.contains_key(subject));
    (!change.set.is_empty() || !change.clear.is_empty()).then(|| effect(&change, ev.at))
}

pub fn prefix(row: &str) -> String {
    format!("watch/{row}")
}

/// What `row`'s observe is asked with; empty when it has published nothing.
pub fn carried(row: &str, published: &Published) -> String {
    carried_under(&prefix(row), published.clone())
}

/// [`carried`] for any prefix and payload.
pub fn carried_under<V: Serialize>(prefix: &str, published: BTreeMap<String, V>) -> String {
    if published.is_empty() {
        return String::new();
    }
    serde_json::to_string(&Carried {
        prefix: prefix.to_string(),
        published,
    })
    .unwrap_or_default()
}

/// The observe input `input` of a row that also takes parameters, carrying what the row last
/// published when it has published anything.
pub fn asked_with(mut input: serde_json::Value, row: &str, published: &Published) -> String {
    if !published.is_empty() {
        input["prefix"] = json!(prefix(row));
        input["published"] = json!(published);
    }
    input.to_string()
}

/// Whether an observe's input carries anything a row published.
pub fn carries(input: &str) -> bool {
    serde_json::from_str::<Carried<Value>>(input).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture::{event, requested, view};

    fn standing(id: &str, subject: &str, line: &str) -> Standing {
        Standing {
            id: id.into(),
            subject: subject.into(),
            line: line.into(),
        }
    }

    fn cond(text: &str, since: u64, at: u64) -> Condition {
        Condition {
            level: level(text).into(),
            text: text.into(),
            since,
            at,
        }
    }

    fn lines(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test_id(ty09xka)]
    #[test]
    fn a_condition_that_is_new_is_published_with_the_time_it_began_and_one_unchanged_is_left_alone()
    {
        let (held, change) = settle("r", &Published::new(), lines(&[("s", "P1 down")]), 5_000);
        assert_eq!(held["s"], cond("P1 down", 5, 5));
        let change = change.unwrap();
        assert_eq!(
            (change.prefix.as_str(), change.set.len(), change.clear.len()),
            ("watch/r", 1, 0)
        );
        let (same, none) = settle("r", &held, lines(&[("s", "P1 down")]), 9_000);
        assert_eq!(same, held);
        assert!(none.is_none());
    }

    #[test_id(ti4ram7)]
    #[test]
    fn a_condition_whose_line_changes_keeps_when_it_began_and_moves_when_it_changed() {
        let before: Published = [("s".to_string(), cond("P2 a", 5, 5))].into();
        let (now, change) = settle("r", &before, lines(&[("s", "P2 b")]), 9_000);
        assert_eq!((now["s"].since, now["s"].at), (5, 9));
        assert_eq!(change.unwrap().set["s"].text, "P2 b");
    }

    #[test_id(tb8k3t2)]
    #[test]
    fn a_subject_that_no_longer_holds_is_cleared_and_the_level_is_read_from_the_line() {
        let before: Published = [("gone".to_string(), cond("x", 1, 1))].into();
        let (now, change) = settle("r", &before, lines(&[("new", "P0 p0 and P3")]), 2_000);
        assert_eq!(now["new"].level, "P0");
        assert_eq!(change.unwrap().clear, ["gone"]);
        assert!(!now.contains_key("gone"));
    }

    #[test_id(txgxpcb)]
    #[test]
    fn a_row_whose_priorities_are_not_the_conditions_publishes_the_level_it_names() {
        let levelled: BTreeMap<_, _> =
            [("s".to_string(), ("P0".to_string(), "mild".to_string()))].into();
        let (now, _) = settle_levelled("r", &Published::new(), levelled, 1_000);
        assert_eq!(now["s"].level, "P0");
    }

    #[test_id(tbj544x)]
    #[test]
    fn a_change_is_published_by_an_effect_keyed_by_the_change_so_two_in_flight_do_not_collide() {
        let change = Change::<Condition> {
            prefix: "watch/r".into(),
            set: [("s".to_string(), cond("x", 1, 1))].into(),
            clear: vec![],
            seq: 0,
            event: None,
        };
        let a = effect(&change, 1_000);
        assert_eq!(
            (a.name.as_str(), a.deadline_ms),
            (WATCH_PUBLISH, PUBLISH_DEADLINE_MS)
        );
        assert_eq!(a.key, key("watch/r", &a.input, 1_000));
        assert_ne!(a.key, effect(&change, 2_000).key);
        assert!(
            !a.input.contains("\"seq\""),
            "an unordered change names no order"
        );
    }

    #[test_id(trff7xg)]
    #[test]
    fn the_pass_over_several_conditions_of_one_subject_joins_their_lines_in_order() {
        let mut published = Published::new();
        let held = [
            standing("a", "s", "first"),
            standing("b", "s", "second"),
            standing("c", "t", "third"),
        ];
        let fx = stand("r", &mut published, &held, 1_000).unwrap();
        assert_eq!(published["s"].text, "first; second");
        assert_eq!(published["t"].text, "third");
        assert!(fx.input.contains("first; second"));
        assert!(stand("r", &mut published, &held, 2_000).is_none());
    }

    #[test_id(t4dhoh1)]
    #[test]
    fn a_condition_that_was_held_keeps_its_line_and_a_new_one_keeps_its_own() {
        let before = [standing("a", "s", "old line")];
        let now = keep(
            &before,
            vec![
                standing("a", "s", "rebuilt line"),
                standing("b", "s", "fresh"),
            ],
        );
        assert_eq!(
            (now[0].line.as_str(), now[1].line.as_str()),
            ("old line", "fresh")
        );
        let other_subject = keep(&before, vec![standing("a", "t", "rebuilt")]);
        assert_eq!(other_subject[0].line, "rebuilt");
    }

    #[test_id(tzhajkn)]
    #[test]
    fn a_condition_leads_the_rest_unless_one_of_its_id_is_already_held() {
        let mut held = vec![standing("a", "s", "x")];
        lead(&mut held, standing("b", "s", "y"));
        assert_eq!(held[0].id, "b");
        lead(&mut held, standing("a", "t", "z"));
        assert_eq!(held.len(), 2);
    }

    #[test_id(thesys8)]
    #[test]
    fn every_orphan_but_the_one_still_begun_is_dropped() {
        let mut held = vec![
            orphan(5, "o5".into()),
            orphan(9, "o9".into()),
            standing("a", "s", "x"),
        ];
        drop_orphans(&mut held, Some(9));
        assert_eq!(
            held.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
            ["orphan/9", "a"]
        );
        drop_orphans(&mut held, None);
        assert_eq!(held.len(), 1);
        assert_eq!(orphan(3, "l".into()).subject, "all");
    }

    #[test_id(t363sw1)]
    #[test]
    fn a_free_text_id_is_a_short_digest_prefixed_and_stable() {
        let id = digest_id("err/", "some long error text");
        assert_eq!(id.len(), "err/".len() + 16);
        assert_eq!(id, digest_id("err/", "some long error text"));
        assert_ne!(id, digest_id("err/", "other"));
    }

    #[test_id(td07swt)]
    #[test]
    fn a_held_condition_is_found_by_id_and_subject_and_its_line_kept() {
        let w = Watched {
            held: vec![standing("a", "s", "held line")],
            ..Default::default()
        };
        assert_eq!(w.find("a", "s").unwrap().line, "held line");
        assert!(w.find("a", "t").is_none());
        assert_eq!(w.kept("a", "s", || panic!("not asked")).line, "held line");
        assert_eq!(w.kept("b", "s", || "built".into()).line, "built");
    }

    #[test_id(twy5qgi)]
    #[test]
    fn a_pass_moves_what_is_published_and_asks_for_the_change_once() {
        let mut w = Watched::default();
        let fx = w
            .pass("r", vec![standing("a", "s", "P1 x")], 3_000)
            .unwrap();
        assert_eq!(fx.name, WATCH_PUBLISH);
        assert_eq!(w.published["s"].since, 3);
        assert!(w
            .pass("r", vec![standing("a", "s", "P1 x")], 4_000)
            .is_none());
        assert!(w.input("r").contains("\"prefix\":\"watch/r\""));
    }

    #[test_id(t46bp97)]
    #[test]
    fn a_carry_that_published_nothing_asks_its_observe_with_nothing() {
        assert_eq!(Watched::default().input("r"), "");
        assert_eq!(carried("r", &Published::new()), "");
        assert!(!carries(""));
        assert!(!carries("{}"));
    }

    #[test_id(tedfhkk)]
    #[test]
    fn what_an_observe_carries_is_recognised_as_a_row_having_published() {
        let published: Published = [("s".to_string(), cond("x", 1, 1))].into();
        let input = carried("r", &published);
        assert!(carries(&input));
        let combined = asked_with(json!({"k": 1}), "r", &published);
        let v: Value = serde_json::from_str(&combined).unwrap();
        assert_eq!(
            (v["k"].clone(), v["prefix"].clone()),
            (json!(1), json!("watch/r"))
        );
        assert!(v["published"]["s"].is_object());
        assert_eq!(
            asked_with(json!({"k": 1}), "r", &Published::new()),
            r#"{"k":1}"#
        );
    }

    #[test_id(toj4mxj)]
    #[test]
    fn a_long_line_is_cut_on_a_character_boundary_and_marked() {
        let mut l = "ééé".to_string();
        cut(&mut l, 3);
        assert_eq!(l, "é…");
        let mut short = "ok".to_string();
        cut(&mut short, 2);
        assert_eq!(short, "ok");
    }

    #[test_id(t1hzz2s)]
    #[test]
    fn conditions_past_the_bound_become_one_last_condition_counting_them() {
        let big = "x".repeat(LINE_BYTES);
        let many: Vec<_> = (0..40)
            .map(|i| standing(&format!("c{i}"), "s", &big))
            .collect();
        let kept = bounded(many);
        let last = kept.last().unwrap();
        let n = counted(last).unwrap();
        assert!(
            n > 0 && kept.len() + n == 41,
            "{} kept, {n} counted",
            kept.len()
        );
        assert_eq!(
            (last.subject.as_str(), last.line.as_str()),
            ("s", format!("and {n} more").as_str())
        );
        assert!(counted(&kept[0]).is_none());
    }

    #[test_id(txyu6nc)]
    #[test]
    fn the_overflow_of_several_subjects_is_counted_on_all_and_a_small_set_is_untouched() {
        let big = "x".repeat(LINE_BYTES);
        let many: Vec<_> = (0..40)
            .map(|i| standing(&format!("c{i}"), &format!("s{i}"), &big))
            .collect();
        assert_eq!(bounded(many).last().unwrap().subject, "all");
        let few = vec![standing("a", "s", "x")];
        assert_eq!(bounded(few.clone()), few);
    }

    #[test_id(t539r96)]
    #[test]
    fn a_stamped_line_is_read_without_its_stamp_and_tag_whichever_it_has() {
        assert_eq!(unstamped("2024-02-29T00:00:00Z [watch:r] hello"), "hello");
        assert_eq!(unstamped("2024-02-29T00:00:00Z hello"), "hello");
        assert_eq!(unstamped("[watch:r] hello"), "hello");
        assert_eq!(unstamped("hello there"), "hello there");
        assert_eq!(unstamped("1 plain words"), "1 plain words");
    }

    #[test_id(t9sopuv)]
    #[test]
    fn a_report_is_published_once_as_an_event_with_nothing_retained() {
        let fx = report("r", "P1 it broke", 7_000);
        let change: Change = serde_json::from_str(&fx.input).unwrap();
        assert_eq!(change.prefix, "watch/r");
        assert!(change.set.is_empty() && change.clear.is_empty());
        let ev = change.event.unwrap();
        assert_eq!((ev.level.as_str(), ev.at), ("P1", 7));
    }

    #[test_id(tlsecs7)]
    #[test]
    fn what_a_row_published_is_said_again_for_a_row_with_no_observe_and_nothing_otherwise() {
        assert!(say_again("r", &Published::new(), 1_000).is_none());
        let published: Published = [("s".to_string(), cond("x", 1, 1))].into();
        let fx = say_again("r", &published, 1_000).unwrap();
        assert_eq!(
            (fx.name.as_str(), fx.key.as_str()),
            (WATCH_PUBLISH, "watch/r/1000/held")
        );
        assert!(carries(&fx.input));
    }

    fn change_of(n: usize, width: usize) -> Change {
        let text = "y".repeat(width);
        Change {
            prefix: "watch/r".into(),
            set: (0..n)
                .map(|i| (format!("s{i:03}"), cond(&text, 1, 1)))
                .collect(),
            clear: vec![],
            seq: 3,
            event: None,
        }
    }

    #[test_id(td72qkp)]
    #[test]
    fn a_change_that_fits_goes_whole_and_one_that_does_not_goes_in_parts_each_inside_the_bound() {
        assert_eq!(split(change_of(2, 10)).len(), 1);
        let parts = split(change_of(60, 1_000));
        assert!(parts.len() > 1);
        assert_eq!(parts.iter().map(|p| p.set.len()).sum::<usize>(), 60);
        assert!(parts
            .iter()
            .all(|p| serde_json::to_string(p).unwrap().len() <= CHANGE_BYTES && p.seq == 3));
        assert_eq!(effects(change_of(60, 1_000), 1_000).len(), parts.len());
    }

    #[test_id(txnuxhe)]
    #[test]
    fn a_value_past_the_bound_goes_alone_and_the_clears_follow_the_sets() {
        let mut big = change_of(1, CHANGE_BYTES * 2);
        big.clear = vec!["old".into()];
        let parts = split(big);
        assert_eq!(parts.iter().map(|p| p.clear.len()).sum::<usize>(), 1);
        assert_eq!(parts[0].set.len(), 1);
    }

    fn lost_publish(change: &Change) -> (Projection, Event) {
        let spec = effect(change, 100);
        let asked = requested("t.stream", "req", &spec);
        let ev = event(
            "t.stream",
            runtime::event::EFFECT_TIMED_OUT,
            runtime::engine::LOST_AT_RESTART,
            200,
            "ans",
            Some("req"),
        );
        (view(&[asked, ev.clone()]), ev)
    }

    #[test_id(tz2cx09)]
    #[test]
    fn a_publish_lost_with_a_stopping_process_is_said_again_for_what_still_stands() {
        let kept = cond("kept", 1, 1);
        let change = Change {
            prefix: "watch/r".into(),
            set: [
                ("s".to_string(), kept.clone()),
                ("moved".to_string(), cond("old", 1, 1)),
            ]
            .into(),
            clear: vec!["gone".into(), "back".into()],
            seq: 0,
            event: Some(Report::new("chatter", 1)),
        };
        let (v, ev) = lost_publish(&change);
        let published: Published = [
            ("s".to_string(), kept),
            ("moved".to_string(), cond("new", 2, 2)),
            ("back".to_string(), cond("again", 3, 3)),
        ]
        .into();
        let again: Change =
            serde_json::from_str(&again(&v, &ev, &published).unwrap().input).unwrap();
        assert_eq!(again.set.keys().collect::<Vec<_>>(), ["s"]);
        assert_eq!(again.clear, ["gone"]);
        assert!(again.event.is_none(), "a report is not said twice");
    }

    #[test_id(t18twwk)]
    #[test]
    fn a_lost_publish_with_nothing_left_to_say_is_not_asked_again() {
        let change = change_of(1, 5);
        let (v, ev) = lost_publish(&change);
        assert!(again(&v, &ev, &Published::new()).is_none());
    }

    #[test_id(tjbyoml)]
    #[test]
    fn only_a_publish_lost_at_a_restart_is_asked_again() {
        let change = change_of(1, 5);
        let asked = requested("t.stream", "req", &effect(&change, 100));
        let failed = event(
            "t.stream",
            runtime::event::EFFECT_FAILED,
            "boom",
            200,
            "ans",
            Some("req"),
        );
        let published: Published = change.set.clone();
        assert!(again(&view(&[asked.clone(), failed.clone()]), &failed, &published).is_none());
        let other = requested(
            "t.stream",
            "req",
            &EffectSpec::keyed("t.write", "k", "{}", 1),
        );
        let lost = event(
            "t.stream",
            runtime::event::EFFECT_TIMED_OUT,
            runtime::engine::LOST_AT_RESTART,
            200,
            "ans",
            Some("req"),
        );
        assert!(again(&view(&[other, lost.clone()]), &lost, &published).is_none());
    }
}
