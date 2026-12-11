use super::*;

const NOW_SECS: u64 = 1_800_000_000;
const DAY: u64 = 86_400;

/// The store's facts and items, as the two reads print them.
#[derive(Default)]
struct Store {
    facts: Vec<Value>,
    items: BTreeMap<String, &'static str>,
}

impl Store {
    fn item(&mut self, id: &str, product: &'static str) {
        self.items.insert(id.into(), product);
    }

    fn fact(&mut self, item: &str, kind: &str, cause: String, at: u64) {
        let product = if item.starts_with("sp-deck") {
            "deck"
        } else {
            "spira"
        };
        self.item(item, product);
        self.facts.push(serde_json::json!({
            "issue_id": item, "event_type": kind, "new_value": cause, "at": at.to_string()
        }));
    }

    fn returned(&mut self, item: &str, age: u64) {
        self.fact(
            item,
            VERDICT,
            format!("tip-{item} return\nit skips the helper"),
            NOW_SECS - age,
        );
    }

    fn overruled(&mut self, item: &str) {
        self.fact(
            item,
            OVERRULE,
            format!("tip-{item} by=pat ruling=sp-r\nit is right"),
            NOW_SECS,
        );
    }

    fn returns(&mut self, from: usize, to: usize) {
        for n in from..to {
            self.returned(&format!("sp-{n}"), DAY);
        }
    }

    fn facts(&self) -> Facts {
        let items: Vec<Value> = self
            .items
            .iter()
            .map(|(id, product)| serde_json::json!({ "bead_id": id, "repo": product }))
            .collect();
        Facts {
            reads: [
                (
                    FACTS.to_string(),
                    Value::Array(self.facts.clone()).to_string(),
                ),
                (ITEMS.to_string(), Value::Array(items).to_string()),
            ]
            .into(),
            ..Facts::default()
        }
    }
}

fn turn(store: &Store, carry: &Carry, now_secs: u64) -> Decision<Carry> {
    Decide::default().decide(&Input {
        event: &Event::Woke,
        now_ms: now_secs * 1000,
        facts: Ok(&store.facts()),
        delivered: &[],
        carried: carry,
        config: &Config,
    })
}

fn published(d: &Decision<Carry>) -> Vec<(String, String)> {
    d.effects
        .iter()
        .flat_map(|e| match e {
            Effect::Publish(c) => c
                .set
                .iter()
                .map(|(k, v)| (k.clone(), v.text.clone()))
                .collect(),
            _ => vec![],
        })
        .collect()
}

#[test_id(t4mw8ko)]
#[test]
fn two_overruled_of_twelve_returns_raise_a_condition_naming_the_product_and_both_items() {
    let mut s = Store::default();
    s.returns(0, 12);
    s.overruled("sp-3");
    s.overruled("sp-7");
    let said = published(&turn(&s, &Carry::default(), NOW_SECS));
    assert_eq!(said.len(), 1, "{said:?}");
    let (product, line) = &said[0];
    assert_eq!(product, "spira");
    for want in [
        "Product spira",
        "sp-3 (change)",
        "sp-7 (change)",
        "2 of 12",
        "steward's prompt",
        "brief",
    ] {
        assert!(line.contains(want), "{want}: {line}");
    }
}

#[test_id(tp9xq2c)]
#[test]
fn one_overruled_of_twelve_returns_raises_nothing() {
    let mut s = Store::default();
    s.returns(0, 12);
    s.overruled("sp-3");
    assert!(published(&turn(&s, &Carry::default(), NOW_SECS)).is_empty());
}

#[test_id(tz3hd6v)]
#[test]
fn three_overruled_of_five_returns_raise_nothing_below_the_minimum_count() {
    let mut s = Store::default();
    s.returns(0, 5);
    for n in 0..3 {
        s.overruled(&format!("sp-{n}"));
    }
    assert!(published(&turn(&s, &Carry::default(), NOW_SECS)).is_empty());
}

#[test_id(tb5ns0j)]
#[test]
fn a_later_return_that_brings_the_share_under_one_in_ten_clears_the_condition() {
    let mut s = Store::default();
    s.returns(0, 12);
    s.overruled("sp-3");
    s.overruled("sp-7");
    let raised = turn(&s, &Carry::default(), NOW_SECS);
    assert_eq!(published(&raised).len(), 1);
    s.returns(12, 22);
    let cleared = turn(&s, &raised.carry, NOW_SECS + 60);
    assert!(
        matches!(&cleared.effects[..], [Effect::Publish(c)] if c.clear == ["spira"]),
        "{:?}",
        cleared.effects
    );
}

#[test_id(tk1ra8e)]
#[test]
fn products_are_judged_apart_and_a_held_line_is_not_said_again() {
    let mut s = Store::default();
    s.returns(0, 12);
    for n in 100..112 {
        s.returned(&format!("sp-deck{n}"), DAY);
    }
    s.overruled("sp-3");
    s.overruled("sp-4");
    let first = turn(&s, &Carry::default(), NOW_SECS);
    assert_eq!(
        published(&first)
            .iter()
            .map(|(p, _)| p.as_str())
            .collect::<Vec<_>>(),
        ["spira"]
    );
    assert!(turn(&s, &first.carry, NOW_SECS + 3_600).effects.is_empty());
}

#[test_id(tw7yc3f)]
#[test]
fn a_return_older_than_the_window_is_not_counted_and_the_oldest_one_wakes_the_row_as_it_leaves() {
    let mut s = Store::default();
    s.returns(0, 11);
    s.returned("sp-old", WINDOW_SECS + 10);
    s.overruled("sp-old");
    s.overruled("sp-1");
    s.overruled("sp-2");
    let d = turn(&s, &Carry::default(), NOW_SECS);
    assert_eq!(published(&d).len(), 1, "11 in the window, 2 overruled");
    assert_eq!(
        d.next_wake_ms,
        Some((NOW_SECS - DAY + WINDOW_SECS + 1) * 1000)
    );
}

#[test_id(tn6gs4u)]
#[test]
fn a_read_that_failed_holds_what_stands_and_waits_for_the_next_store_change() {
    let d = Decide::default().decide(&Input {
        event: &Event::Woke,
        now_ms: 5_000,
        facts: Err("the store did not answer"),
        delivered: &[],
        carried: &Carry::default(),
        config: &Config,
    });
    assert!(d.effects.is_empty());
    assert_eq!(d.next_wake_ms, None);
}

#[test_id(tj2vp9d)]
#[test]
fn the_kinds_and_the_return_call_are_the_names_the_steward_records() {
    use spira_config::fact_kind::{STEWARD_DRAFT_RETURN, STEWARD_OVERRULE, STEWARD_VERDICT};
    assert_eq!(
        [VERDICT, DRAFT_RETURN, OVERRULE],
        [
            STEWARD_VERDICT.as_str(),
            STEWARD_DRAFT_RETURN.as_str(),
            STEWARD_OVERRULE.as_str()
        ]
    );
    assert_eq!(RETURN_CALL, spira_config::change_pass::RETURN);
}

#[test_id(tv4ec7a)]
#[test]
fn the_paths_the_condition_names_are_the_briefs_and_the_prompts_that_exist() {
    assert_eq!(BRIEF_PATH, spira_config::BRIEF_PATH);
    assert!(testkit::manifest_dir()
        .join("..")
        .join(PROMPT_PATH)
        .is_file());
    let mut s = Store::default();
    s.returns(0, 12);
    s.overruled("sp-3");
    s.overruled("sp-7");
    let (_, line) = &published(&turn(&s, &Carry::default(), NOW_SECS))[0];
    assert!(
        line.contains(PROMPT_PATH) && line.contains(BRIEF_PATH),
        "{line}"
    );
}

#[test_id(tq8lf2m)]
#[test]
fn the_next_read_starts_on_the_day_boundary_a_window_back_and_a_return_before_it_is_not_counted() {
    let mut s = Store::default();
    s.returns(0, 12);
    s.overruled("sp-3");
    s.overruled("sp-7");
    let d = turn(&s, &Carry::default(), NOW_SECS);
    let since: u64 = d.carry.since.parse().unwrap();
    assert_eq!(since % DAY, 0);
    assert!(since <= NOW_SECS - WINDOW_SECS && NOW_SECS - WINDOW_SECS - since < DAY);
    let later = turn(&s, &d.carry, NOW_SECS + 40 * DAY);
    assert!(
        later
            .effects
            .iter()
            .any(|e| matches!(e, Effect::Publish(c) if c.clear == ["spira"])),
        "all returns have left the window"
    );
    assert_eq!(
        later.carry.since.parse::<u64>().unwrap(),
        (NOW_SECS + 10 * DAY) / DAY * DAY
    );
}
