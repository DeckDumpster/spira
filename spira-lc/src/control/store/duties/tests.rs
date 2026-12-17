use std::cell::Cell;

use lifecycle::duty::{DutyRow, DutyState};
use runtime::ports::VirtualClock;
use serde_json::Value;
use state_store::{Config, Contract, MemBackend, Object, Ports, Request};

use super::{DutyRecord, Store};
use crate::control::state::{self, Call};

const AT: i64 = 1_767_225_600;

struct Rig {
    s: Store<MemBackend>,
    n: Cell<u64>,
}

impl Rig {
    fn new() -> Self {
        let c = Contract::open(
            MemBackend::new(),
            Ports::virtual_clock(&VirtualClock::new(AT as u64 * 1_000)),
            Config {
                min_lock_ttl_ms: 1_000,
            },
        )
        .unwrap();
        Rig {
            s: Store::new(c, 1_000),
            n: Cell::new(0),
        }
    }

    fn lc(&self, argv: &[&str]) -> (i32, String) {
        self.n.set(self.n.get() + 1);
        let id = format!("r{}", self.n.get());
        let args: Vec<String> = argv.iter().map(|s| s.to_string()).collect();
        state::run(
            &self.s,
            &args,
            &Call {
                now: AT,
                request: &id,
                inputs: &crate::control::claimable::FIXED,
            },
        )
    }

    fn json(&self, argv: &[&str]) -> Value {
        let (rc, out) = self.lc(argv);
        assert_eq!(rc, 0, "{argv:?}: {out}");
        serde_json::from_str(&out).unwrap()
    }

    fn json_close_ask(&self, ask: &str) {
        let (rc, out) = self.lc(&[
            "close-ask",
            ask,
            "--exit",
            "answered",
            "--quote",
            "yes",
            "--actor",
            "operator",
            "--channel",
            "chat",
        ]);
        assert_eq!(rc, 0, "{out}");
    }

    fn add(&self, owner: &str, item: Option<&str>, deadline: &str, text: &str) -> String {
        let mut argv = vec![
            "create-duty",
            "--owner",
            owner,
            "--deadline",
            deadline,
            "--text",
            text,
        ];
        if let Some(i) = item {
            argv.extend(["--item", i]);
        }
        self.json(&argv)["duty_id"].as_str().unwrap().to_string()
    }

    fn ids(&self, argv: &[&str]) -> Vec<String> {
        let mut all = vec!["list-duties"];
        all.extend(argv);
        self.json(&all)["duties"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| d["duty_id"].as_str().unwrap().to_string())
            .collect()
    }

    /// The duty `id` rewritten as `edit` leaves it, the way the scheduler's own machine step will.
    fn force(&self, id: &str, edit: impl Fn(&mut DutyRow)) {
        let key = crate::control::keys::duty(id);
        let item = self.s.contract().get(&key).unwrap().unwrap();
        let mut rec: DutyRecord = crate::control::records::decode(&key, &item.value).unwrap();
        edit(&mut rec.row);
        let t = state_store::Txn::new().put(
            &key,
            Object::new(crate::control::records::encode(&rec).unwrap()),
        );
        let overdue_open = format!("{}{id}", crate::control::keys::DUTY_OPEN);
        assert!(self.s.contract().get(&overdue_open).unwrap().is_some());
        self.s
            .contract()
            .txn(&t, &Request::new(&format!("force-{id}"), "test", "t"))
            .unwrap();
    }
}

#[test_id(tno6my0)]
#[test]
fn every_duty_verb_round_trips_through_the_store() {
    let r = Rig::new();
    let shown = r.json(&[
        "create-duty",
        "--owner",
        "concierge",
        "--item",
        "sp-a",
        "--when",
        "item-live",
        "--deadline",
        "2000",
        "--text",
        "reply to Ryan",
    ]);
    let id = shown["duty_id"].as_str().unwrap();
    let got = r.json(&["show-duty", id]);
    assert_eq!(got, shown);
    assert_eq!(
        (
            got["state"].as_str(),
            got["owner"].as_str(),
            got["item"].as_str(),
            got["condition"].as_str()
        ),
        (
            Some("WAITING"),
            Some("concierge"),
            Some("sp-a"),
            Some("item-live")
        )
    );
    assert_eq!(
        (
            got["deadline"].as_i64(),
            got["text"].as_str(),
            got["overdue"].as_bool()
        ),
        (Some(2000), Some("reply to Ryan"), Some(false))
    );

    let changed = r.json(&[
        "change-duty",
        id,
        "--deadline",
        "3000",
        "--when",
        "item-state=LANDED",
        "--text",
        "say it landed",
    ]);
    assert_eq!(
        (
            changed["deadline"].as_i64(),
            changed["condition"].as_str(),
            changed["text"].as_str()
        ),
        (Some(3000), Some("item-state=LANDED"), Some("say it landed"))
    );
    assert_eq!(r.json(&["show-duty", id]), changed);

    let done = r.json(&["close-duty", id, "--exit", "done", "--text", "told him"]);
    assert_eq!(
        (
            done["state"].as_str(),
            done["closed_with"].as_str(),
            done["closed_at"].as_i64()
        ),
        (Some("DONE"), Some("told him"), Some(AT))
    );
    assert_eq!(r.json(&["show-duty", id])["state"], "DONE");

    let other = r.add("concierge", None, "2000", "second");
    let withdrawn = r.json(&[
        "close-duty",
        &other,
        "--exit",
        "withdrawn",
        "--text",
        "moot",
    ]);
    assert_eq!(
        (
            withdrawn["state"].as_str(),
            withdrawn["closed_with"].as_str()
        ),
        (Some("WITHDRAWN"), Some("moot"))
    );
}

#[test_id(tu1aimd)]
#[test]
fn a_duty_on_listed_items_or_an_ask_is_stored_and_shown_verbatim() {
    let r = Rig::new();
    for when in ["items-landed=sp-a,sp-b", "ask-answered=sp-q"] {
        let made = r.json(&[
            "create-duty",
            "--owner",
            "o",
            "--deadline",
            "2000",
            "--text",
            "x",
            "--when",
            when,
        ]);
        let shown = r.json(&["show-duty", made["duty_id"].as_str().unwrap()]);
        assert_eq!(shown, made);
        assert_eq!(
            (shown["condition"].as_str(), shown["item"].as_str()),
            (Some(when), None)
        );
    }
}

#[test_id(t2zfob3)]
#[test]
fn a_duty_filed_on_an_item_cannot_change_to_a_condition_that_takes_none_and_is_told_the_way() {
    let r = Rig::new();
    let id = r.add("concierge", Some("sp-a"), "10", "a");
    for when in ["items-landed=sp-b", "ask-answered=sp-q"] {
        let (rc, out) = r.lc(&["change-duty", &id, "--when", when]);
        assert_eq!(rc, 2, "{when}: {out}");
        assert!(out.contains("withdraw") && out.contains("add"), "{out}");
    }
    assert_eq!(r.json(&["show-duty", &id])["condition"], Value::Null);
}

#[test_id(tn1022f)]
#[test]
fn the_store_assigns_each_duty_its_own_id_and_refuses_one_without_a_deadline() {
    let r = Rig::new();
    let (a, b) = (
        r.add("concierge", None, "10", "a"),
        r.add("concierge", None, "10", "b"),
    );
    assert_ne!(a, b);
    assert!(a < b, "ids sort in the order they were assigned");
    let (rc, out) = r.lc(&["create-duty", "--owner", "concierge", "--text", "x"]);
    assert_eq!(rc, 2, "{out}");
    assert!(out.contains("deadline"), "{out}");
    let (rc, out) = r.lc(&[
        "create-duty",
        "--owner",
        "concierge",
        "--text",
        "x",
        "--deadline",
        "9",
        "--when",
        "item-live",
    ]);
    assert_eq!(rc, 2, "{out}");
    assert_eq!(r.ids(&[]), [a, b]);
}

#[test_id(teq6d8p)]
#[test]
fn list_filters_by_owner_item_state_and_overdue_and_each_answers_exactly_its_matches() {
    let r = Rig::new();
    let a = r.add("concierge", Some("sp-a"), "10", "a");
    let b = r.add("dwarf", Some("sp-b"), "20", "b");
    let c = r.add("concierge", Some("sp-b"), "30", "c");
    let d = r.add("concierge", None, "40", "d");
    r.json(&["close-duty", &d, "--exit", "done", "--text", "did"]);
    let e = r.add("dwarf", None, "50", "e");
    r.json(&["close-duty", &e, "--exit", "withdrawn", "--text", "no"]);
    r.force(&c, |row| row.overdue = true);
    r.force(&b, |row| row.state = DutyState::Due);

    assert_eq!(
        r.ids(&[]),
        [a.clone(), b.clone(), c.clone()],
        "open duties by default"
    );
    assert_eq!(r.ids(&["--owner", "concierge"]), [a.clone(), c.clone()]);
    assert_eq!(r.ids(&["--item", "sp-b"]), [b.clone(), c.clone()]);
    assert_eq!(
        r.ids(&["--owner", "concierge", "--item", "sp-b"]),
        std::slice::from_ref(&c)
    );
    assert_eq!(r.ids(&["--state", "DUE"]), std::slice::from_ref(&b));
    assert_eq!(r.ids(&["--state", "WAITING"]), [a, c.clone()]);
    assert_eq!(r.ids(&["--state", "DONE"]), std::slice::from_ref(&d));
    assert_eq!(r.ids(&["--state", "WITHDRAWN"]), std::slice::from_ref(&e));
    assert_eq!(
        r.ids(&["--state", "DONE", "--owner", "dwarf"]),
        Vec::<String>::new()
    );
    assert_eq!(r.ids(&["--overdue"]), [c]);
    assert_eq!(r.ids(&["--state", "WITHDRAWN", "--owner", "dwarf"]), [e]);
}

#[test_id(t4t9u1i)]
#[test]
fn a_walk_with_limit_two_over_five_duties_returns_each_once_in_order() {
    let r = Rig::new();
    let all: Vec<String> = (0..5)
        .map(|i| r.add("concierge", None, &(100 - i).to_string(), "t"))
        .collect();
    for closed in [None, Some("--state")] {
        if closed.is_some() {
            for id in &all {
                r.json(&["close-duty", id, "--exit", "done", "--text", "x"]);
            }
        }
        let mut seen = Vec::new();
        let mut after: Option<String> = None;
        loop {
            let mut argv = vec!["list-duties", "--limit", "2"];
            if closed.is_some() {
                argv.extend(["--state", "DONE"]);
            }
            if let Some(a) = &after {
                argv.extend(["--after", a]);
            }
            let page = r.json(&argv);
            seen.extend(
                page["duties"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|d| d["duty_id"].as_str().unwrap().to_string()),
            );
            match page["next"].as_str() {
                Some(n) => after = Some(n.to_string()),
                None => break,
            }
        }
        assert_eq!(seen, all);
    }
}

#[test_id(tbm5sam)]
#[test]
fn a_changed_when_returns_a_due_duty_to_waiting_and_a_changed_by_clears_the_overdue_mark() {
    let r = Rig::new();
    let id = r.add("concierge", Some("sp-a"), "10", "a");
    r.force(&id, |row| {
        row.state = DutyState::Due;
        row.overdue = true;
    });
    let kept = r.json(&["change-duty", &id, "--text", "reworded"]);
    assert_eq!(
        (kept["state"].as_str(), kept["overdue"].as_bool()),
        (Some("DUE"), Some(true))
    );
    let by = r.json(&["change-duty", &id, "--deadline", "99"]);
    assert_eq!(
        (by["state"].as_str(), by["overdue"].as_bool()),
        (Some("DUE"), Some(false))
    );
    let when = r.json(&["change-duty", &id, "--when", "item-live"]);
    assert_eq!(
        (when["state"].as_str(), when["condition"].as_str()),
        (Some("WAITING"), Some("item-live"))
    );
}

#[test_id(t0nlodo)]
#[test]
fn a_closed_duty_refuses_change_done_and_withdraw_and_an_unknown_id_is_no_duty() {
    let r = Rig::new();
    let id = r.add("concierge", None, "10", "a");
    r.json(&["close-duty", &id, "--exit", "done", "--text", "did"]);
    for argv in [
        vec!["change-duty", &id, "--text", "x"],
        vec!["close-duty", &id, "--exit", "done", "--text", "x"],
        vec!["close-duty", &id, "--exit", "withdrawn", "--text", "x"],
    ] {
        let (rc, out) = r.lc(&argv);
        assert_eq!(rc, 3, "{argv:?}: {out}");
        assert!(out.contains("DONE") && out.contains("duty add"), "{out}");
    }
    assert_eq!(r.json(&["show-duty", &id])["closed_with"], "did");
    for argv in [
        ["show-duty", "du-9"].as_slice(),
        &["change-duty", "du-9", "--text", "x"],
        &["close-duty", "du-9", "--exit", "done", "--text", "x"],
    ] {
        assert_eq!(r.lc(argv).0, 1, "{argv:?}");
    }
}

#[test_id(tz8qtfs)]
#[test]
fn the_open_set_is_reached_by_item_and_by_deadline_and_a_closed_duty_leaves_both() {
    let r = Rig::new();
    let id = r.add("concierge", Some("sp-a"), "77", "a");
    let keys = |prefix: &str| {
        r.s.contract()
            .list(&[prefix], &state_store::Selector::Everything)
            .unwrap()
            .0
            .into_iter()
            .map(|i| i.key)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        keys(&crate::control::keys::duty_item("sp-a")),
        [format!("{}{id}", crate::control::keys::duty_item("sp-a"))]
    );
    assert_eq!(
        keys(crate::control::keys::DUTY_BY_DEADLINE),
        [crate::control::keys::duty_deadline(77, &id)]
    );
    r.json(&["change-duty", &id, "--deadline", "88"]);
    assert_eq!(
        keys(crate::control::keys::DUTY_BY_DEADLINE),
        [crate::control::keys::duty_deadline(88, &id)]
    );
    r.json(&["close-duty", &id, "--exit", "withdrawn", "--text", "x"]);
    assert!(
        keys(crate::control::keys::DUTY_BY_DEADLINE).is_empty()
            && keys(crate::control::keys::DUTY_OPEN).is_empty()
            && keys(&crate::control::keys::duty_item("sp-a")).is_empty()
    );
}

#[test_id(ta1cybh)]
#[test]
fn a_bad_when_on_change_is_refused_naming_the_conditions_and_empty_text_names_its_exit() {
    let r = Rig::new();
    let id = r.add("concierge", None, "10", "a");
    for when in ["whenever", "item-live", "fleet-idle=now"] {
        let (rc, out) = r.lc(&["change-duty", &id, "--when", when]);
        assert_eq!(rc, 2, "{when}: {out}");
    }
    let (_, out) = r.lc(&["change-duty", &id, "--when", "whenever"]);
    assert!(
        [
            "item-state",
            "item-live",
            "round-finished",
            "fleet-idle",
            "release-active",
            "items-landed",
            "ask-answered"
        ]
        .iter()
        .all(|c| out.contains(c)),
        "{out}"
    );
    let (rc, out) = r.lc(&["change-duty", &id, "--text", " "]);
    assert_eq!(rc, 3, "{out}");
    assert!(
        out.contains("WAITING") && !out.contains("IllegalTransition"),
        "{out}"
    );
    assert_eq!(r.json(&["show-duty", &id])["condition"], Value::Null);
}

#[test_id(txkg5rl)]
#[test]
fn mark_duty_sets_due_and_overdue_once_and_the_deadline_read_skips_an_overdue_duty() {
    let r = Rig::new();
    let (a, b, c) = (
        r.add("concierge", Some("sp-a"), "300", "a"),
        r.add("concierge", None, "100", "b"),
        r.add("dwarf", None, "200", "c"),
    );
    let ids = |through: Option<&str>| -> Vec<String> {
        let mut argv = vec!["duty-deadlines"];
        argv.extend(through.into_iter().flat_map(|t| ["--through", t]));
        r.json(&argv)["duties"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| d["duty_id"].as_str().unwrap().to_string())
            .collect()
    };
    assert_eq!(
        ids(None),
        [b.clone(), c.clone(), a.clone()],
        "soonest deadline first"
    );
    assert_eq!(ids(Some("200")), [b.clone(), c.clone()]);

    let due = r.json(&["mark-duty", &a, "--as", "due"]);
    assert_eq!(
        (due["state"].as_str(), due["overdue"].as_bool()),
        (Some("DUE"), Some(false))
    );
    let (rc, out) = r.lc(&["mark-duty", &a, "--as", "due"]);
    assert_eq!(rc, crate::REFUSED, "{out}");

    let late = r.json(&["mark-duty", &b, "--as", "overdue"]);
    assert_eq!(
        (late["state"].as_str(), late["overdue"].as_bool()),
        (Some("WAITING"), Some(true))
    );
    let (rc, out) = r.lc(&["mark-duty", &b, "--as", "overdue"]);
    assert_eq!(rc, crate::REFUSED, "{out}");
    assert_eq!(
        ids(None),
        [c.clone(), a.clone()],
        "an overdue duty leaves the deadline index"
    );
    assert_eq!(r.ids(&["--overdue"]), std::slice::from_ref(&b));
    assert_eq!(r.ids(&[]).len(), 3, "it stays open");

    r.json(&["change-duty", &b, "--deadline", "250"]);
    assert_eq!(
        ids(None),
        [c, b, a],
        "a moved deadline clears the mark and re-enters the index"
    );
    assert_eq!(r.lc(&["mark-duty", "du-99999999", "--as", "due"]).0, 1);
    assert_eq!(r.lc(&["mark-duty", "x", "--as", "sooner"]).0, 2);
}

#[test_id(txqiseh)]
#[test]
fn list_filters_by_condition_name_with_any_argument_or_by_the_whole_spec() {
    let r = Rig::new();
    let add = |when: Option<&str>| {
        let mut argv = vec![
            "create-duty",
            "--owner",
            "concierge",
            "--item",
            "sp-a",
            "--deadline",
            "9",
            "--text",
            "x",
        ];
        argv.extend(when.into_iter().flat_map(|w| ["--when", w]));
        r.json(&argv)["duty_id"].as_str().unwrap().to_string()
    };
    let (spira, harness, idle, none) = (
        add(Some("round-finished=spira")),
        add(Some("round-finished=harness")),
        add(Some("fleet-idle")),
        add(None),
    );
    assert_eq!(
        r.ids(&["--condition", "round-finished"]),
        [spira.clone(), harness]
    );
    assert_eq!(r.ids(&["--condition", "round-finished=spira"]), [spira]);
    assert_eq!(r.ids(&["--condition", "fleet-idle"]), [idle]);
    assert_eq!(
        r.ids(&[]).len(),
        4,
        "{none} has no condition and is listed only without the filter"
    );
}

#[test_id(tb1b90e)]
#[test]
fn the_follow_through_duty_of_an_answered_ask_is_owed_and_takes_his_words() {
    let r = Rig::new();
    r.lc(&["create-ask", "sp-q"]);
    r.json_close_ask("sp-q");
    let duties = r.json(&["list-duties"]);
    let duty = &duties["duties"][0];
    assert_eq!(
        (
            duty["owed_to_operator"].as_bool(),
            duty["condition"].as_str()
        ),
        (Some(true), Some("ask-answered=sp-q"))
    );
    let id = duty["duty_id"].as_str().unwrap().to_string();
    let close = ["close-duty", &id, "--exit", "done", "--text", "filed it"];
    let (rc, out) = r.lc(&close);
    assert_eq!(rc, 3, "{out}");
    assert!(out.contains("--chat-answer"), "{out}");
}

#[test_id(t94ighq)]
#[test]
fn an_owed_duty_is_moved_withdrawn_and_done_on_his_words_which_stay_with_the_account() {
    let r = Rig::new();
    let owed = |text: &str| {
        let id = r.add("concierge", None, "2000", text);
        r.json(&["change-duty", &id, "--owed-to", "operator"]);
        id
    };
    let (kept, dropped) = (owed("kept"), owed("dropped"));
    let untouched = r.json(&["show-duty", &kept]);
    for argv in [
        vec!["change-duty", &kept, "--deadline", "9000"],
        vec!["change-duty", &kept, "--deadline", "1000"],
        vec!["close-duty", &kept, "--exit", "done", "--text", "x"],
        vec!["close-duty", &kept, "--exit", "withdrawn", "--text", "x"],
    ] {
        let (rc, out) = r.lc(&argv);
        assert_eq!(rc, 3, "{argv:?}: {out}");
        assert!(out.contains("--chat-answer"), "{out}");
    }
    for argv in [
        vec![
            "change-duty",
            &kept,
            "--deadline",
            "9000",
            "--chat-answer",
            "yes",
        ],
        vec![
            "change-duty",
            &kept,
            "--deadline",
            "9000",
            "--chat-answer",
            " ",
            "--account",
            "a",
        ],
        vec![
            "close-duty",
            &kept,
            "--exit",
            "done",
            "--text",
            "x",
            "--chat-answer",
            "",
        ],
    ] {
        assert_eq!(r.lc(&argv).0, 2, "{argv:?}");
    }
    assert_eq!(r.json(&["show-duty", &kept]), untouched);

    r.json(&[
        "change-duty",
        &kept,
        "--deadline",
        "9000",
        "--chat-answer",
        "next week is fine",
        "--account",
        "moved it out",
    ]);
    r.json(&[
        "close-duty",
        &kept,
        "--exit",
        "done",
        "--text",
        "filed all",
        "--chat-answer",
        "good",
    ]);
    let shown = r.json(&["show-duty", &kept]);
    assert_eq!(
        (shown["state"].as_str(), shown["deadline"].as_i64()),
        (Some("DONE"), Some(9000))
    );
    assert_eq!(
        shown["chat_answers"],
        serde_json::json!([
            {"words": "next week is fine", "account": "moved it out", "at": AT},
            {"words": "good", "account": "filed all", "at": AT},
        ])
    );
    let gone = r.json(&[
        "close-duty",
        &dropped,
        "--exit",
        "withdrawn",
        "--text",
        "superseded",
        "--chat-answer",
        "drop it",
    ]);
    assert_eq!(gone["state"], "WITHDRAWN");
    assert_eq!(gone["chat_answers"][0]["words"], "drop it");
}

/// A row an earlier release left waiting on a reply.
#[test_id(t5wbcs2)]
#[test]
fn an_owed_duty_recorded_with_a_pending_request_is_closed_on_his_words() {
    let r = Rig::new();
    let id = r.add("concierge", None, "2000", "waiting");
    let key = crate::control::keys::duty(&id);
    let mut item = r.s.contract().get(&key).unwrap().unwrap().value;
    item.data["owed_to_operator"] = serde_json::json!(true);
    item.data["done_on_grant"] = serde_json::json!(true);
    item.data["requests"] = serde_json::json!([{"id": "du-1.r1", "answer": "Pending"}]);
    r.s.contract()
        .txn(
            &state_store::Txn::new().put(&key, item),
            &Request::new("old", "test", "t"),
        )
        .unwrap();
    let done = r.json(&[
        "close-duty",
        &id,
        "--exit",
        "done",
        "--text",
        "landed",
        "--chat-answer",
        "close it",
    ]);
    assert_eq!(done["state"], "DONE");
}

#[test_id(t4rpf0e)]
#[test]
fn the_mark_set_on_an_existing_duty_is_never_cleared_and_list_owed_names_only_those_open() {
    let r = Rig::new();
    let plain = r.add("concierge", None, "2000", "plain");
    let marked = r.add("concierge", None, "2000", "marked");
    let closed = r.add("concierge", None, "2000", "closed");
    for id in [&marked, &closed] {
        let v = r.json(&["change-duty", id, "--owed-to", "operator"]);
        assert_eq!(v["owed_to_operator"], true);
    }
    r.json(&[
        "close-duty",
        &closed,
        "--exit",
        "done",
        "--text",
        "did",
        "--chat-answer",
        "yes",
    ]);
    for argv in [
        [
            "change-duty",
            &marked,
            "--deadline",
            "1000",
            "--chat-answer",
            "sooner",
            "--account",
            "moved",
        ]
        .as_slice(),
        &["change-duty", &marked, "--owed-to", "operator"],
    ] {
        assert_eq!(r.json(argv)["owed_to_operator"], true, "{argv:?}");
    }
    let (rc, out) = r.lc(&["change-duty", &marked, "--owed-to", "nobody"]);
    assert_eq!(rc, 2, "{out}");
    let owed = r.json(&["list-duties", "--owed"]);
    let rows = owed["duties"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "{owed}");
    assert_eq!(
        (rows[0]["duty_id"].as_str(), rows[0]["age"].as_i64()),
        (Some(marked.as_str()), Some(0))
    );
    assert_eq!(r.ids(&[]), [plain, marked]);
}

fn overdue_gauge(r: &Rig, now: i64) -> Vec<spira_otel::metrics::Series> {
    let at = std::time::UNIX_EPOCH + std::time::Duration::from_secs(now as u64);
    crate::slow::forget_held();
    crate::store_gauges::hold_owed_overdue(&r.s, at);
    crate::slow::held()
}

fn deadline_series(all: &[spira_otel::metrics::Series]) -> Vec<&spira_otel::metrics::Series> {
    all.iter()
        .filter(|s| s.name == crate::store_gauges::OWED_OVERDUE_GAUGE)
        .collect()
}

#[test_id(tm55d05)]
#[test]
fn an_owed_duty_past_its_deadline_is_pushed_under_its_id_owner_and_opened_at_alone() {
    let r = Rig::new();
    let id = r.add("concierge", None, "2000", "re-cut stage 2");
    r.json(&["change-duty", &id, "--owed-to", "operator"]);
    let stored = r.s.duty(&id).unwrap().unwrap();
    let all = overdue_gauge(&r, AT);
    let gauge = deadline_series(&all);
    assert_eq!(gauge.len(), 1);
    let mut labels = gauge[0].labels.clone();
    labels.sort();
    assert_eq!(
        labels,
        [
            ("id".to_string(), id.clone()),
            ("opened_at".to_string(), stored.opened_at.to_string()),
            ("owner".to_string(), "concierge".to_string()),
        ]
    );
    assert_eq!(gauge[0].value, 2000.0);
}

#[test_id(t50xiwe)]
#[test]
fn a_duty_keeps_one_label_set_while_its_text_condition_and_waited_on_state_change() {
    let r = Rig::new();
    let id = r.add("concierge", None, "2000", "first words");
    r.json(&["change-duty", &id, "--owed-to", "operator"]);
    let before = overdue_gauge(&r, AT);
    r.force(&id, |row| {
        row.text = "other words".into();
        row.condition = Some(lifecycle::duty::Condition::parse("items-landed=sp-a", None).unwrap());
        row.state = DutyState::Due;
    });
    let after = overdue_gauge(&r, AT);
    assert_eq!(
        deadline_series(&before)[0].labels,
        deadline_series(&after)[0].labels
    );
    let detail = |all: &[spira_otel::metrics::Series]| {
        all.iter()
            .find(|s| s.name == crate::store_gauges::OWED_OVERDUE_DETAIL_GAUGE)
            .unwrap()
            .labels
            .clone()
    };
    assert_ne!(
        detail(&before),
        detail(&after),
        "the detail follows what changed"
    );
}

#[test_id(tq4n5f6)]
#[test]
fn only_an_open_owed_duty_past_its_deadline_is_pushed() {
    let r = Rig::new();
    r.add("concierge", None, "2000", "not owed");
    let ahead = r.add(
        "concierge",
        None,
        &(AT + 600).to_string(),
        "owed, not yet due",
    );
    r.json(&["change-duty", &ahead, "--owed-to", "operator"]);
    assert!(overdue_gauge(&r, AT).is_empty(), "unowed and not yet due");
    assert_eq!(deadline_series(&overdue_gauge(&r, AT + 600)).len(), 1);

    let done = r.add("concierge", None, "2000", "owed, then done");
    r.json(&["change-duty", &done, "--owed-to", "operator"]);
    assert_eq!(deadline_series(&overdue_gauge(&r, AT)).len(), 1);
    r.json(&[
        "close-duty",
        &done,
        "--exit",
        "done",
        "--text",
        "did",
        "--chat-answer",
        "yes",
    ]);
    assert!(overdue_gauge(&r, AT).is_empty());
}
