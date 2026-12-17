const DISPATCHED: &str = "\
    add change done help list show withdraw";

use std::cell::Cell;

use runtime::ports::VirtualClock;
use spira_lc::duty_verbs::{self, Store};
use state_store::{Config, Contract, MemBackend, Ports};

const AT: i64 = 1_767_225_600;

/// `duty` over the store's real verbs, in this process.
struct Desk {
    store: Store<MemBackend>,
    n: Cell<i64>,
}

impl Desk {
    fn new() -> Self {
        let contract = Contract::open(
            MemBackend::new(),
            Ports::virtual_clock(&VirtualClock::new(AT as u64 * 1_000)),
            Config {
                min_lock_ttl_ms: 1_000,
            },
        )
        .expect("a store");
        Desk {
            store: Store::new(contract, 1_000),
            n: Cell::new(0),
        }
    }

    /// One `duty` call, `later` seconds on.
    fn duty_at(&self, later: i64, argv: &[&str]) -> duty::Done {
        let args: Vec<String> = argv.iter().map(|a| a.to_string()).collect();
        duty::run(&args, &mut |call: &[String]| {
            self.n.set(self.n.get() + 1);
            Ok(duty_verbs::run(
                &self.store,
                call,
                AT + later,
                &format!("r{}", self.n.get()),
            ))
        })
    }

    fn duty(&self, argv: &[&str]) -> String {
        let done = self.duty_at(0, argv);
        assert_eq!(done.code, duty::OK, "{argv:?}: {done:?}");
        done.out
    }

    fn owed(&self, text: &str) -> String {
        self.duty(&[
            "add",
            "--text",
            text,
            "--by",
            "2026-12-15T18:00:00Z",
            "--owed-to",
            "operator",
        ])
    }
}

#[test_id(tqkgobe)]
#[test]
fn an_owed_duty_is_refused_without_his_words_and_shows_them_and_the_account() {
    let d = Desk::new();
    let id = d.owed("re-cut stage 2");
    let done = ["done", "--id", &id, "--did", "re-cut and landed"];
    let bare = d.duty_at(0, &done);
    assert_eq!(bare.code, duty::REFUSED, "{bare:?}");
    assert!(bare.err.contains("--chat-answer"), "{}", bare.err);
    let unaccounted = d.duty_at(
        0,
        &[
            "change",
            "--id",
            &id,
            "--by",
            "2026-12-20T18:00:00Z",
            "--chat-answer",
            "ok",
        ],
    );
    assert_eq!(unaccounted.code, duty::BAD_ARGUMENTS, "{unaccounted:?}");

    d.duty(&[
        "change",
        "--id",
        &id,
        "--by",
        "2026-12-20T18:00:00Z",
        "--chat-answer",
        "friday is fine",
        "--account",
        "moved to friday",
    ]);
    d.duty(&[&done[..], &["--chat-answer", "good, close it"]].concat());
    let shown = d.duty(&["show", "--id", &id]);
    for part in [
        "state: DONE",
        "deadline: 2026-12-20T18:00:00Z",
        "\"friday is fine\" | account: moved to friday",
        "\"good, close it\" | account: re-cut and landed",
    ] {
        assert!(shown.contains(part), "{part}: {shown}");
    }
}

#[test_id(trkk0rg)]
#[test]
fn list_owed_names_each_open_owed_duty_with_its_age() {
    let d = Desk::new();
    let open = d.owed("waits");
    let closed = d.owed("closed");
    d.duty(&[
        "withdraw",
        "--id",
        &closed,
        "--reason",
        "moot",
        "--chat-answer",
        "drop it",
    ]);
    d.duty(&["add", "--text", "not owed", "--by", "2026-12-15T18:00:00Z"]);
    let listed = d.duty_at(183_600, &["list", "--owed"]);
    assert_eq!(listed.code, duty::OK, "{listed:?}");
    assert_eq!(
        listed.out,
        format!("{open}\tconcierge\t2026-12-15T18:00:00Z\t2d3h\t-\twaits")
    );
    let json = d.duty_at(183_600, &["list", "--owed", "--json"]).out;
    let rows: serde_json::Value = serde_json::from_str(&json).expect("JSON");
    assert_eq!(rows["duties"].as_array().map(Vec::len), Some(1), "{json}");
    assert_eq!(rows["duties"][0]["age"], 183_600);
}

#[test_id(tssmvlx)]
#[test]
fn verbs_are_stated_with_no_config_or_socket_and_nothing_is_written() {
    testkit::assert_states_verbs("duty", DISPATCHED);
}
