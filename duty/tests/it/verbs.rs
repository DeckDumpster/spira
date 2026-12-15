const DISPATCHED: &str = "\
    add change done help list show withdraw";

use std::cell::Cell;

use margin_client::{FakeMargin, Margin, READER};
use runtime::ports::VirtualClock;
use spira_lc::duty_verbs::{self, Store};
use state_store::{Config, Contract, MemBackend, Ports};

const AT: i64 = 1_767_225_600;

/// `duty` over the store's real verbs, in this process, with `margin` as the reader.
struct Desk {
    store: Store<MemBackend>,
    margin: FakeMargin,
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
            margin: FakeMargin::default(),
            n: Cell::new(0),
        }
    }

    /// One `duty` call, `later` seconds on.
    fn duty_at(&self, later: i64, argv: &[&str]) -> duty::Done {
        let args: Vec<String> = argv.iter().map(|a| a.to_string()).collect();
        duty::run(&args, &mut |call: &[String]| {
            self.n.set(self.n.get() + 1);
            let margin = self.margin.clone();
            Ok(duty_verbs::run(
                &self.store,
                call,
                AT + later,
                &format!("r{}", self.n.get()),
                &move || Box::new(margin.clone()) as Box<dyn Margin>,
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
fn a_later_deadline_on_an_owed_duty_is_put_to_him_and_the_deadline_stands() {
    let d = Desk::new();
    let id = d.owed("re-cut stage 2");
    let later = ["change", "--id", &id, "--by", "2026-12-20T18:00:00Z"];
    let bare = d.duty_at(0, &later);
    assert_eq!(bare.code, duty::REFUSED, "{bare:?}");
    assert!(bare.err.contains("--why"), "{}", bare.err);
    assert!(d.margin.comments_posted().is_empty());

    let asked = d.duty(&[&later[..], &["--why", "the round is red"]].concat());
    let url = "https://margin.invalid/c/col1#thread-";
    assert!(
        asked.contains("not applied") && asked.contains(url),
        "{asked}"
    );
    let posted = d.margin.comments_posted();
    assert_eq!(posted.len(), 1);
    assert!(posted[0].body.contains("the round is red") && !posted[0].held);

    let shown = d.duty(&["show", "--id", &id]);
    assert!(shown.contains("deadline: 2026-12-15T18:00:00Z"), "{shown}");
    assert!(
        shown.contains(&format!(
            "pending request: {id}.r1: deadline to 2026-12-20T18:00:00Z"
        )),
        "{shown}"
    );

    let thread = d.margin.thread("col1", "col1-t1").expect("the thread");
    d.margin
        .reply_as(&thread.id, READER, "no, keep it", (AT as u64 + 60) * 1_000);
    let answered = d.margin.thread("col1", &thread.id).expect("the thread");
    let comment = &answered.comments.last().expect("his reply").id;
    let (code, out) = duty_verbs::run(
        &d.store,
        &["grant-duty", &format!("{id}.r1"), "--comment", comment].map(String::from),
        AT + 61,
        "grant",
        &|| Box::new(d.margin.clone()) as Box<dyn Margin>,
    );
    assert_eq!(code, 0, "{out}");
    let shown = d.duty(&["show", "--id", &id]);
    assert!(
        shown.contains("his reply") && shown.contains("no, keep it"),
        "{shown}"
    );
    assert!(shown.contains("pending request: none"), "{shown}");
}

#[test_id(te6t8s5)]
#[test]
fn a_duty_added_done_on_grant_is_not_closed_by_its_owners_done() {
    let d = Desk::new();
    let id = d.duty(&[
        "add",
        "--text",
        "delete the alarm",
        "--by",
        "2026-12-15T18:00:00Z",
        "--done-on-grant",
    ]);
    let done = d.duty(&[
        "done",
        "--id",
        &id,
        "--did",
        "deleted",
        "--why",
        "no replacement",
    ]);
    assert!(done.contains("not applied"), "{done}");
    let shown = d.duty(&["show", "--id", &id]);
    for part in [
        "state: WAITING",
        "owed to operator: true",
        "done on grant: true",
        "mark it done: deleted",
    ] {
        assert!(shown.contains(part), "{part}: {shown}");
    }
}

#[test_id(trkk0rg)]
#[test]
fn list_owed_names_each_open_owed_duty_with_its_age_and_pending_request() {
    let d = Desk::new();
    let waiting = d.owed("waits for him");
    let quiet = d.owed("nothing asked");
    let closed = d.owed("closed");
    d.duty(&["done", "--id", &closed, "--did", "sent"]);
    d.duty(&["add", "--text", "not owed", "--by", "2026-12-15T18:00:00Z"]);
    d.duty(&[
        "withdraw",
        "--id",
        &waiting,
        "--reason",
        "moot",
        "--why",
        "superseded",
    ]);
    let listed = d.duty_at(183_600, &["list", "--owed"]);
    assert_eq!(listed.code, duty::OK, "{listed:?}");
    assert_eq!(
        listed.out.lines().collect::<Vec<_>>(),
        [
            format!("{waiting}\tconcierge\t2026-12-15T18:00:00Z\t2d3h\t-\t{waiting}.r1: withdraw it: moot\twaits for him"),
            format!("{quiet}\tconcierge\t2026-12-15T18:00:00Z\t2d3h\t-\tnone\tnothing asked"),
        ]
    );
    let json = d.duty_at(183_600, &["list", "--owed", "--json"]).out;
    let rows: serde_json::Value = serde_json::from_str(&json).expect("JSON");
    assert_eq!(rows["duties"].as_array().map(Vec::len), Some(2), "{json}");
    assert_eq!(rows["duties"][0]["age"], 183_600);
    assert_eq!(rows["duties"][0]["pending"]["id"], format!("{waiting}.r1"));
}

#[test_id(tssmvlx)]
#[test]
fn verbs_are_stated_with_no_config_or_socket_and_nothing_is_written() {
    testkit::assert_states_verbs("duty", DISPATCHED);
}
