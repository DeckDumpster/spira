//! The bias verbs on the in-memory backend and a virtual clock.

use runtime::ports::VirtualClock;
use state_store::{Config, Contract, MemBackend, Ports};

use crate::control::claimable;
use crate::control::state::{self, Call};
use crate::control::store::Store;

const FLOOR_MS: u64 = 1_000;

struct Rig {
    store: Store<MemBackend>,
    n: std::sync::atomic::AtomicU32,
}

impl Rig {
    fn new() -> Self {
        let clock = VirtualClock::new(1_000_000);
        let c = Contract::open(
            MemBackend::new(),
            Ports::virtual_clock(&clock),
            Config {
                min_lock_ttl_ms: FLOOR_MS,
            },
        )
        .unwrap();
        Rig {
            store: Store::new(c, FLOOR_MS),
            n: Default::default(),
        }
    }

    fn call(&self, argv: &[&str]) -> (i32, String) {
        let n = self.n.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let request = format!("t/{n}");
        let call = Call {
            now: 1_000 + i64::from(n),
            request: &request,
            inputs: &claimable::FIXED,
        };
        let args: Vec<String> = argv.iter().map(|s| s.to_string()).collect();
        state::run(&self.store, &args, &call)
    }

    fn ok(&self, argv: &[&str]) -> serde_json::Value {
        let (code, out) = self.call(argv);
        assert_eq!(code, 0, "{argv:?}: {out}");
        serde_json::from_str(&out).unwrap()
    }

    fn head(&self) -> u64 {
        self.store.contract().head().unwrap()
    }
}

#[test_id(tcg16mn)]
#[test]
fn set_replaces_the_list_and_clear_removes_it_each_leaving_one_event() {
    let r = Rig::new();
    assert!(r.ok(&["bias", "show"]).is_null());

    let before = r.head();
    r.ok(&[
        "bias",
        "set",
        "issues:spira",
        "request:sp-6w66a7",
        "--actor",
        "op",
    ]);
    assert_eq!(r.head(), before + 1, "one revision, one event");
    let shown = r.ok(&["bias", "show"]);
    assert_eq!(
        shown["rules"],
        serde_json::json!(["issues:spira", "request:sp-6w66a7"])
    );
    assert_eq!(
        (shown["set_by"].as_str(), shown["set_at"].as_i64()),
        (Some("op"), Some(1_001))
    );
    assert!(r
        .store
        .contract()
        .get(&state_store::events_key(r.head()))
        .unwrap()
        .is_some());

    r.ok(&["bias", "set", "label:x", "--actor", "op"]);
    assert_eq!(
        r.ok(&["bias", "show"])["rules"],
        serde_json::json!(["label:x"])
    );

    let before = r.head();
    r.ok(&["bias", "clear", "--actor", "op"]);
    assert_eq!(r.head(), before + 1);
    assert!(r
        .store
        .contract()
        .get(&state_store::events_key(r.head()))
        .unwrap()
        .is_some());
    assert!(r.ok(&["bias", "show"]).is_null());

    let before = r.head();
    r.ok(&["bias", "clear", "--actor", "op"]);
    assert_eq!(r.head(), before, "clearing nothing writes nothing");
}

#[test_id(tq4he11)]
#[test]
fn a_malformed_rule_is_refused_by_name_and_the_row_is_unchanged() {
    let r = Rig::new();
    r.ok(&["bias", "set", "epic:sp-keep", "--actor", "op"]);
    let kept = r.ok(&["bias", "show"]);
    let head = r.head();
    let table: [(&[&str], &str); 6] = [
        (&["issue:spira"], "issue:spira"),
        (&["request:"], "request:"),
        (&["rest"], "rest"),
        (&["label:a label"], "label:a label"),
        (&["epic:sp-a", "epic:sp-a"], "epic:sp-a"),
        (&[], "bias clear"),
    ];
    for (rules, names) in table {
        let mut argv = vec!["bias", "set"];
        argv.extend(rules);
        argv.extend(["--actor", "op"]);
        let (code, out) = r.call(&argv);
        assert_eq!(code, crate::REFUSED, "{rules:?}: {out}");
        assert!(out.contains(names), "{rules:?}: {out}");
        if !rules.is_empty() {
            assert!(
                out.contains("issues:<repo>, request:<id>, epic:<id>, label:<label>"),
                "{out}"
            );
        }
        assert_eq!(r.ok(&["bias", "show"]), kept, "{rules:?}");
        assert_eq!(r.head(), head, "{rules:?} wrote");
    }
    r.ok(&["bias", "set", "request:sp-doesnotexist", "--actor", "op"]);
}

#[test_id(tj23vh4)]
#[test]
fn a_set_without_its_actor_is_cannot_tell_and_writes_nothing() {
    let r = Rig::new();
    let (code, _) = r.call(&["bias", "set", "label:x"]);
    assert_eq!(code, crate::CANNOT_TELL);
    assert!(r.ok(&["bias", "show"]).is_null());
}

#[test_id(td14pfy)]
#[test]
fn a_bias_row_changes_nothing_the_claimable_answer_says() {
    let r = Rig::new();
    assert_eq!(
        r.call(&["create-bead", "sp-a", "--ready", "--repo", "harness"])
            .0,
        0
    );
    let claimable = || {
        let call = Call {
            now: 1_000,
            request: "t/claimable",
            inputs: &claimable::FIXED,
        };
        claimable::run(
            &r.store,
            &["claimable".to_string()],
            &claimable::FIXED,
            &call,
        )
    };
    let beads = || {
        let (code, out) = claimable();
        assert_eq!(code, 0, "{out}");
        let mut answer: serde_json::Value = serde_json::from_str(&out).unwrap();
        answer.as_object_mut().unwrap().remove("rev");
        answer
    };
    let without = beads();
    r.ok(&["bias", "set", "epic:sp-a", "label:x", "--actor", "op"]);
    assert_eq!(beads(), without);
}
