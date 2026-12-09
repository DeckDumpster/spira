//! The incoming hold through the verbs a filer and `world` send, on the in-memory backend and a
//! virtual clock.

use lifecycle::bead::{BeadState, HoldKind};
use lifecycle::reason::HoldCause;
use runtime::ports::VirtualClock;
use serde_json::json;
use state_store::{Config, Contract, MemBackend, Ports};

use crate::control::claimable::{self, Verdict};
use crate::control::records::{Audit, LifecycleRecord};
use crate::control::state::{self, Call};
use crate::control::store::Store;

const FLOOR_MS: u64 = 1_000;
const TIP: &str = "0123456789abcdef0123456789abcdef01234567";
const SET: [&str; 8] = [
    "incoming-hold",
    "set",
    "--owner",
    "op-ryn",
    "--why",
    "only critical work",
    "--review-by",
    "2027-03-04T05:06:07Z",
];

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
            now: 1_000,
            request: &request,
            inputs: &claimable::FIXED,
        };
        let args: Vec<String> = argv.iter().map(|s| s.to_string()).collect();
        state::run(&self.store, &args, &call)
    }

    fn ok(&self, argv: &[&str]) -> String {
        let (code, out) = self.call(argv);
        assert_eq!(code, 0, "{argv:?}: {out}");
        out
    }

    fn record(&self, id: &str) -> LifecycleRecord {
        self.store.record(id).unwrap().unwrap().value
    }

    /// The audits of the revision that last wrote `id`'s record.
    fn last_write(&self, id: &str) -> Vec<Audit> {
        let rev = self.store.record(id).unwrap().unwrap().mod_rev.main;
        let e = self
            .store
            .contract()
            .get(&state_store::events_key(rev))
            .unwrap()
            .expect("an events key per txn");
        serde_json::from_value(e.value.data["evidence"]["then"].clone()).unwrap_or_default()
    }

    fn verdict(&self, id: &str) -> Verdict {
        let mut rec = self.record(id);
        rec.repo = Some("harness".into());
        rec.claim = Some(Default::default());
        let ctx = claimable::Ctx {
            stack_max: 4,
            ..Default::default()
        };
        claimable::judge(&rec, &Default::default(), &Default::default(), &ctx).verdict
    }

    /// `id` came out of its last write holding what the switch set by [`SET`] places.
    fn assert_born_held(&self, id: &str) {
        self.assert_held_by_switch(id);
        let audits = self.last_write(id);
        assert!(
            audits
                .iter()
                .any(|a| a.lc_key == id && a.event == "Hold" && a.actor == "op-ryn" && a.applied),
            "{id}: the revision that wrote the row carries no hold by the owner: {audits:?}"
        );
    }

    fn assert_held_by_switch(&self, id: &str) {
        let r = self.record(id);
        assert!(r.row.holds.contains(&HoldKind::Manual), "{id}: {:?}", r.row);
        let hold = r.row.manual_hold.expect("a manual hold record");
        assert_eq!(hold.cause, HoldCause::Sequencing, "{id}");
        let detail = hold.detail.unwrap();
        assert!(
            detail.starts_with("review-by:2027-03-04T05:06:07Z ")
                && detail.contains("incoming hold")
                && detail.contains("world release-incoming"),
            "{id}: {detail}"
        );
    }
}

#[test_id(tqrz7la)]
#[test]
fn every_row_born_or_promoted_under_the_switch_is_held_in_the_write_that_makes_it_so() {
    let r = Rig::new();
    r.ok(&["create-bead", "sp-open"]);
    let set = r.call(&SET);

    r.ok(&["create-bead", "sp-ready", "--ready"]);
    r.ok(&["create-bead", "sp-sub", "--submitted-tip", TIP]);
    r.ok(&["create-bead", "sp-later"]);
    assert_eq!(r.record("sp-later").row.state, BeadState::Open);
    assert!(
        r.record("sp-later").row.holds.is_empty(),
        "OPEN is not held"
    );
    r.ok(&["promote-filed", "sp-later"]);
    r.ok(&["promote-filed", "sp-open"]);

    for id in ["sp-ready", "sp-sub", "sp-later", "sp-open"] {
        r.assert_born_held(id);
    }
    assert_eq!(r.record("sp-sub").row.state, BeadState::Submitted);
    for id in ["sp-ready", "sp-later", "sp-open"] {
        assert_eq!(r.record(id).row.state, BeadState::Ready, "{id}");
        assert_eq!(r.verdict(id), Verdict::Held, "{id}");
    }
    assert_eq!(set.0, 0, "{}", set.1);
}

#[test_id(tdr5inl)]
#[test]
fn a_filer_that_repeats_a_held_birth_is_answered_as_it_is_unheld() {
    let r = Rig::new();
    r.ok(&SET);
    let born = ["create-bead", "sp-a", "--ready", "--repo", "harness"];
    r.ok(&born);
    assert!(r
        .store
        .create(
            "sp-a",
            Some("harness"),
            None,
            2_000,
            &state_store::Request::new("again", "t", "t")
        )
        .unwrap());
    r.ok(&[
        "create-bead",
        "sp-a",
        "--submitted-tip",
        TIP,
        "--repo",
        "harness",
    ]);
    assert_eq!(r.record("sp-a").row.state, BeadState::Submitted);
    r.assert_held_by_switch("sp-a");
    r.ok(&["incoming-hold", "off"]);
    let out = r.ok(&["incoming-hold", "lift", "sp-a", "--actor", "op"]);
    assert!(out.contains("lifted"), "{out}");
}

#[test_id(twl3hna)]
#[test]
fn the_generic_promote_event_is_held_too() {
    let r = Rig::new();
    r.ok(&["create-bead", "sp-a"]);
    r.ok(&SET);
    r.ok(&[
        "event",
        "bead",
        "sp-a",
        "--expect",
        "OPEN",
        "--version",
        "0",
        "--actor",
        "queue",
        "--kind",
        "\"Promote\"",
    ]);
    r.assert_born_held("sp-a");
}

#[test_id(tgez2we)]
#[test]
fn rows_already_ready_or_working_are_unchanged_by_the_switch_going_on_and_off() {
    let r = Rig::new();
    r.ok(&["create-bead", "sp-ready", "--ready"]);
    r.ok(&["create-bead", "sp-work", "--ready"]);
    let claim = json!({ "Claim": { "holder": "dwarf-1", "lease_until": 9_000, "stack": {}, "stack_depth": 0, "stack_max_depth": 4, "persona": null, "directed": null, "account": null } });
    r.ok(&[
        "event",
        "bead",
        "sp-work",
        "--expect",
        "READY",
        "--version",
        "0",
        "--actor",
        "dwarf-1",
        "--kind",
        &claim.to_string(),
    ]);
    let revs = || ["sp-ready", "sp-work"].map(|id| r.store.record(id).unwrap().unwrap().mod_rev);
    let before = revs();
    r.call(&SET);
    assert_eq!(revs(), before);
    r.call(&["incoming-hold", "off"]);
    r.call(&["incoming-hold", "lift", "sp-ready", "--actor", "op"]);
    r.call(&["incoming-hold", "lift", "sp-work", "--actor", "op"]);
    assert_eq!(revs(), before);
}

#[test_id(txjhfgf)]
#[test]
fn with_the_switch_off_births_and_promotions_are_written_as_before() {
    let r = Rig::new();
    r.ok(&SET);
    r.ok(&["incoming-hold", "off"]);
    r.ok(&["create-bead", "sp-ready", "--ready"]);
    r.ok(&["create-bead", "sp-open"]);
    r.ok(&["promote-filed", "sp-open"]);
    assert_eq!(
        r.record("sp-ready"),
        LifecycleRecord::born("sp-ready", None, None, 1_000)
    );
    let promoted = r.record("sp-open").row;
    assert_eq!(
        (promoted.version, promoted.holds.len(), promoted.reason),
        (1, 0, None)
    );
    assert_eq!(r.verdict("sp-open"), Verdict::Claimable);
}

#[test_id(tkxlwm7)]
#[test]
fn the_switch_that_placed_a_hold_is_never_lifted_from_under_it() {
    let r = Rig::new();
    r.ok(&SET);
    r.ok(&["create-bead", "sp-a", "--ready"]);
    let out = r.ok(&["incoming-hold", "lift", "sp-a", "--actor", "op"]);
    assert!(out.contains("\"left\""), "{out}");
    r.assert_born_held("sp-a");
}

#[test_id(tifcuua)]
#[test]
fn a_second_set_is_refused_naming_the_owner_the_time_and_the_exit() {
    let r = Rig::new();
    r.ok(&SET);
    let (code, out) = r.call(&[
        "incoming-hold",
        "set",
        "--owner",
        "other",
        "--why",
        "again",
        "--review-by",
        "2027-01-01",
    ]);
    assert_eq!(code, crate::REFUSED, "{out}");
    for want in ["op-ryn", "1970-01-01T00:16:40Z", "world release-incoming"] {
        assert!(out.contains(want), "{want}: {out}");
    }
    let (code, out) = r.call(&[
        "incoming-hold",
        "set",
        "--owner",
        "o",
        "--why",
        "w",
        "--review-by",
        "soon",
    ]);
    assert_eq!(code, crate::REFUSED, "{out}");
}

#[test_id(t7p1gor)]
#[test]
fn a_tip_filed_on_a_row_born_before_the_switch_is_held_and_released() {
    let r = Rig::new();
    r.ok(&["create-bead", "sp-open"]);
    r.ok(&["create-bead", "sp-ready", "--ready"]);
    r.ok(&SET);
    for id in ["sp-open", "sp-ready"] {
        assert!(
            r.record(id).row.holds.is_empty(),
            "turning it on touched {id}"
        );
        r.ok(&["create-bead", id, "--submitted-tip", TIP]);
        assert_eq!(r.record(id).row.state, BeadState::Submitted, "{id}");
        r.assert_born_held(id);
    }
    r.ok(&["incoming-hold", "off"]);
    for id in ["sp-open", "sp-ready"] {
        let out = r.ok(&["incoming-hold", "lift", id, "--actor", "op"]);
        assert!(out.contains("lifted"), "{id}: {out}");
        assert!(r.record(id).row.holds.is_empty(), "{id}");
    }
}

#[test_id(tlvb8zb)]
#[test]
fn show_answers_its_marked_ids_a_page_at_a_time() {
    let r = Rig::new();
    r.ok(&SET);
    let total = crate::control::store::MARKED_PAGE + 1;
    for n in 0..total {
        r.ok(&["create-bead", &format!("sp-{n:04}"), "--ready"]);
    }
    let page = |args: &[&str]| -> spira_store::incoming_hold::Shown {
        serde_json::from_str(&r.ok(args)).unwrap()
    };
    let first = page(&["incoming-hold", "show"]);
    let after = first.next.clone().expect("a second page");
    let second = page(&["incoming-hold", "show", "--after", &after]);
    assert_eq!(
        (first.marked.len(), second.marked.len(), second.next),
        (crate::control::store::MARKED_PAGE, 1, None)
    );
    assert_eq!(first.standing + second.standing, total);
}

/// The store's handlers behind the client `world` calls, and behind the caller verbs.
struct Door(std::sync::Arc<Rig>);

impl spira_store::lc_call::Transport for Door {
    fn exchange(
        &self,
        argv: &[String],
        _: Option<&str>,
        _: std::time::Duration,
    ) -> Result<spira_store::lc_call::Reply, String> {
        let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
        let (code, out) = self.0.call(&argv);
        Ok(spira_store::lc_call::Reply {
            code,
            out,
            err: String::new(),
            read_ended: false,
        })
    }
}

impl crate::callers::Machine for &Rig {
    fn call(&mut self, args: &[String]) -> (i32, String) {
        let argv: Vec<&str> = args.iter().map(String::as_str).collect();
        Rig::call(self, &argv)
    }
}

fn hand(r: &Rig, args: &[&str]) {
    let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
    let answer = crate::callers::run("hold", &args, &mut &*r);
    assert_eq!(answer.code, 0, "{answer:?}");
}

#[test_id(t7gra2s)]
#[test]
fn release_lifts_only_the_switchs_standing_holds_and_names_every_row() {
    let r = std::sync::Arc::new(Rig::new());
    r.ok(&SET);
    for id in ["sp-lift", "sp-hand", "sp-ask", "sp-drop"] {
        r.ok(&["create-bead", id, "--ready"]);
        r.assert_born_held(id);
    }
    hand(
        &r,
        &[
            "sp-hand",
            "manual",
            "--purpose",
            "sequence",
            "--reason",
            "waits on tenancy",
        ],
    );
    hand(&r, &["sp-ask", "ask", "which one?"]);
    r.ok(&[
        "event",
        "bead",
        "sp-drop",
        "--expect",
        "READY",
        "--version",
        "1",
        "--actor",
        "op",
        "--kind",
        r#"{"Drop":{"reason":"unwanted"}}"#,
    ]);
    let hand_hold = r.record("sp-hand").row.manual_hold;

    let client = spira_store::lc_call::LcClient::over(std::sync::Arc::new(Door(r.clone())), true);
    let mut said = Vec::new();
    let mut off = false;
    let rc =
        spira_world::incoming::release(&client, "concierge", &mut |l| said.push(l), &mut || {
            off = true
        });
    assert!(off);
    let said = said.join("\n");
    assert_eq!(rc, 0, "{said}");
    for want in [
        "set by op-ryn",
        "lifted sp-lift",
        "lifted sp-ask",
        "left sp-hand: re-held by hand",
        "left sp-drop: gone DROPPED",
    ] {
        assert!(said.contains(want), "{want}: {said}");
    }
    assert!(r.record("sp-lift").row.holds.is_empty());
    assert_eq!(
        r.record("sp-ask").row.holds,
        std::collections::BTreeSet::from([HoldKind::Ask])
    );
    assert_eq!(r.record("sp-hand").row.manual_hold, hand_hold);
    assert!(r.record("sp-hand").row.holds.contains(&HoldKind::Manual));
    assert!(r.store.incoming_switch().unwrap().is_none());
    assert!(r.store.incoming_marked(None).unwrap().0.is_empty());
}
