use super::*;
use decider::{Asked, Facts};
use serde_json::json;

const NOW: u64 = 1_000_000;
const INTERVAL_MS: u64 = 61_000;
const LABEL: &str = "needs-someone";

fn config() -> Config {
    Config {
        interval_ms: INTERVAL_MS,
        ask_label: LABEL.into(),
    }
}

fn carry() -> Carry {
    Carry {
        label: LABEL.into(),
        ..Carry::default()
    }
}

fn page(rel: &str, status: &str) -> Page {
    Page {
        rel: rel.into(),
        status: status.into(),
        writer: String::new(),
        urls: vec![],
    }
}

/// The two store reads: `asks` are the open asks' descriptions, `held` the beads held on an ask.
fn facts(asks: &[&str], held: &[&str]) -> Facts {
    let items: Vec<Value> = asks
        .iter()
        .enumerate()
        .map(|(n, d)| json!({"id": format!("ask-{n}"), "description": d}))
        .collect();
    let held: Vec<Value> = held.iter().map(|id| json!({"bead_id": id})).collect();
    Facts {
        reads: [
            (
                ASKS.to_string(),
                json!({"watermark": 1, "items": items}).to_string(),
            ),
            (HELD.to_string(), Value::from(held).to_string()),
        ]
        .into(),
        ..Facts::default()
    }
}

fn observed(seen: &Observed) -> Event {
    Event::Answered {
        asked: Asked {
            name: OBSERVE.into(),
            input: String::new(),
        },
        outcome: Outcome::Succeeded(serde_json::to_string(seen).unwrap()),
    }
}

fn pages(pages: Vec<Page>) -> Observed {
    Observed {
        pages,
        ..Observed::default()
    }
}

fn turn(
    event: &Event,
    facts: Result<&Facts, &str>,
    carried: &Carry,
    now_ms: u64,
) -> Decision<Carry> {
    Decide::default().decide(&Input {
        event,
        now_ms,
        facts,
        delivered: &[],
        carried,
        config: &config(),
    })
}

/// The lines each publish sets, and the subjects it clears.
fn published(d: &Decision<Carry>) -> (Vec<String>, Vec<String>) {
    let changes = d.effects.iter().filter_map(|e| match e {
        Effect::Publish(c) => Some(c),
        _ => None,
    });
    let mut set = vec![];
    let mut clear = vec![];
    for c in changes {
        set.extend(c.set.values().map(|v| v.text.clone()));
        clear.extend(c.clear.clone());
    }
    (set, clear)
}

fn held_by(seen: &Observed, facts: &Facts) -> Decision<Carry> {
    turn(&observed(seen), Ok(facts), &carry(), NOW)
}

#[test_id(tuhvrpe)]
#[test]
fn a_draft_page_no_ask_names_is_held_with_its_writer_unknown() {
    let d = held_by(
        &pages(vec![page("wiki/projects/p/designs/a.md", "draft")]),
        &facts(&[], &[]),
    );
    let (set, _) = published(&d);
    assert_eq!(set.len(), 1, "{set:?}");
    assert!(set[0].contains("wiki/projects/p/designs/a.md is draft"), "{set:?}");
    assert!(set[0].contains("written by unknown"), "{set:?}");
}

#[test_id(tyukxdi)]
#[test]
fn a_page_named_by_path_slug_or_artifact_url_in_an_open_ask_is_not_held() {
    let mut by_url = page("wiki/projects/p/designs/c.md", "draft");
    by_url.urls = vec!["https://claude.ai/artifact/abc".into()];
    let seen = pages(vec![
        page("wiki/projects/p/designs/a.md", "draft"),
        page("wiki/projects/p/designs/b.md", "in-review"),
        by_url,
        page("wiki/projects/p/designs/unnamed.md", "draft"),
    ]);
    let asks = [
        "please review wiki/projects/p/designs/a.md",
        "the b design is waiting",
        "see https://claude.ai/artifact/abc",
    ];
    let (set, _) = published(&held_by(&seen, &facts(&asks, &[])));
    assert_eq!(set.len(), 1, "only the page no ask names is held: {set:?}");
    assert!(set[0].contains("designs/unnamed.md"), "{set:?}");
}

#[test_id(tzuicmz)]
#[test]
fn a_page_named_only_in_the_mail_of_a_held_ask_is_not_held() {
    let seen = Observed {
        pages: vec![page("wiki/projects/p/designs/a.md", "draft")],
        mailed: [(
            "sp-held".to_string(),
            vec!["wiki/projects/p/designs/a.md".to_string()],
        )]
        .into(),
        ..Observed::default()
    };
    assert_eq!(
        published(&held_by(&seen, &facts(&[], &["sp-held"]))),
        (vec![], vec![])
    );
    let (set, _) = published(&held_by(&seen, &facts(&[], &["sp-other"])));
    assert_eq!(set.len(), 1, "the mail of a bead that holds no ask counts for nothing");
}

#[test_id(tkojwc1)]
#[test]
fn an_approved_page_is_never_held() {
    let d = held_by(
        &pages(vec![
            page("wiki/projects/p/designs/a.md", "approved"),
            page("wiki/projects/p/designs/b.md", "draft"),
        ]),
        &facts(&[], &[]),
    );
    let (set, _) = published(&d);
    assert_eq!(set.len(), 1, "{set:?}");
    assert!(set[0].contains("designs/b.md is draft"), "{set:?}");
}

#[test_id(tstzbey)]
#[test]
fn an_unreadable_listing_is_held_as_design_asks_failed() {
    let seen = Observed {
        failure: Some("brain down".into()),
        ..Observed::default()
    };
    let (set, _) = published(&held_by(&seen, &facts(&[], &[])));
    assert_eq!(set.len(), 1, "{set:?}");
    assert!(set[0].contains("DESIGN-ASKS FAILED: brain down"), "{set:?}");
}

#[test_id(tjfz3f3)]
#[test]
fn an_ask_store_that_cannot_be_read_is_held_as_design_asks_failed() {
    let d = turn(&observed(&Observed::default()), Err("socket gone"), &carry(), NOW);
    let (set, _) = published(&d);
    assert!(
        set[0].contains("DESIGN-ASKS FAILED: the ask store could not be read: socket gone"),
        "{set:?}"
    );
}

#[test_id(tuavgjc)]
#[test]
fn a_failed_pass_clears_no_page_condition() {
    let draft = pages(vec![page("wiki/projects/p/designs/a.md", "draft")]);
    let first = held_by(&draft, &facts(&[], &[]));
    let failed = Observed {
        failure: Some("down".into()),
        ..Observed::default()
    };
    let second = turn(&observed(&failed), Ok(&facts(&[], &[])), &first.carry, NOW + 1);
    let (set, clear) = published(&second);
    assert_eq!(clear, Vec::<String>::new(), "{set:?}");
    assert_eq!(second.carry.watch.held.len(), 2, "the page and the failure both stand");
}

#[test_id(tk7r9bs)]
#[test]
fn a_page_gaining_an_ask_clears_its_condition() {
    let draft = pages(vec![page("wiki/projects/p/designs/a.md", "draft")]);
    let first = held_by(&draft, &facts(&[], &[]));
    let second = turn(
        &observed(&draft),
        Ok(&facts(&["review a"], &[])),
        &first.carry,
        NOW + 1,
    );
    assert_eq!(published(&second), (vec![], vec!["all".to_string()]));
    assert!(second.carry.watch.held.is_empty());
}

#[test_id(tz6doyw)]
#[test]
fn a_read_refused_inside_a_store_restart_changes_nothing_and_wakes_at_its_end() {
    let draft = pages(vec![page("wiki/projects/p/designs/a.md", "draft")]);
    let first = held_by(&draft, &facts(&[], &[]));
    let seen = Observed {
        restart_ends_at: Some(1_090),
        ..Observed::default()
    };
    let d = turn(&observed(&seen), Err("restarting"), &first.carry, NOW);
    assert!(d.effects.is_empty());
    assert_eq!(d.carry, first.carry);
    assert_eq!(d.next_wake_ms, Some(1_090_000.max(NOW + 1)));
}

#[test_id(t990qzr)]
#[test]
fn a_restart_that_is_already_over_wakes_at_the_next_millisecond() {
    let seen = Observed {
        restart_ends_at: Some(10),
        ..Observed::default()
    };
    let d = turn(&observed(&seen), Err("restarting"), &carry(), NOW);
    assert_eq!(d.next_wake_ms, Some(NOW + 1));
}

#[test_id(t42kn3o)]
#[test]
fn a_wake_asks_the_host_program_for_the_pages_and_arms_the_next_wake() {
    let d = turn(&Event::Woke, Ok(&facts(&[], &[])), &carry(), NOW);
    let [Effect::Probe(request)] = &d.effects[..] else {
        panic!("{:?}", d.effects)
    };
    assert_eq!(request.name, OBSERVE);
    assert_eq!(d.next_wake_ms, Some(NOW + INTERVAL_MS));
}

#[test_id(tc13zy1)]
#[test]
fn a_wake_before_the_ask_label_is_carried_carries_it_and_asks_to_wake_at_once() {
    let d = turn(&Event::Woke, Err("refused"), &Carry::default(), NOW);
    assert!(d.effects.is_empty());
    assert_eq!(d.carry.label, LABEL);
    assert_eq!(d.next_wake_ms, Some(NOW));
}

#[test_id(tkitn5x)]
#[test]
fn a_carry_journaled_before_the_label_was_kept_still_holds_its_condition_and_says_nothing_again() {
    let draft = pages(vec![page("wiki/projects/p/designs/a.md", "draft")]);
    let fresh = held_by(&draft, &facts(&[], &[]));
    assert_eq!(published(&fresh).0.len(), 1, "a carry holding nothing says it");
    let before = serde_json::json!({"watch": fresh.carry.watch}).to_string();
    let journaled: Carry = serde_json::from_str(&before).unwrap();
    assert_eq!(journaled.label, "");
    let d = turn(&observed(&draft), Ok(&facts(&[], &[])), &journaled, NOW + 1);
    assert_eq!(published(&d), (vec![], vec![]));
    assert_eq!(d.carry.watch, fresh.carry.watch);
}

#[test_id(twz2bd2)]
#[test]
fn a_publish_lost_at_a_restart_is_sent_again_only_for_what_is_still_held() {
    let first = held_by(
        &pages(vec![page("wiki/projects/p/designs/a.md", "draft")]),
        &facts(&[], &[]),
    );
    let Effect::Publish(change) = &first.effects[0] else {
        panic!()
    };
    let lost = Event::Answered {
        asked: Asked {
            name: PUBLISH.into(),
            input: serde_json::to_string(change).unwrap(),
        },
        outcome: Outcome::TimedOut {
            lost_at_restart: true,
        },
    };
    let again = turn(&lost, Err("n/a"), &first.carry, NOW + 1);
    assert_eq!(published(&again).0.len(), 1);
}
