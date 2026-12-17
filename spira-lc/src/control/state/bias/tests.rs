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

/// The content reads a claimable answer made: which read, and for which ids.
#[derive(Default)]
struct Reads(std::sync::Mutex<Vec<(&'static str, Vec<String>)>>);

impl claimable::Inputs for Reads {
    fn row_prefix(&self) -> Result<String, String> {
        claimable::FIXED.row_prefix()
    }
    fn config(&self) -> Result<claimable::Config, String> {
        claimable::FIXED.config()
    }
    fn statuses(
        &self,
        ids: &[String],
    ) -> Result<std::collections::BTreeMap<String, (String, String)>, String> {
        claimable::FIXED.statuses(ids)
    }
    fn items(
        &self,
        _watermark: Option<u64>,
        ids: &[String],
    ) -> Result<Vec<serde_json::Value>, String> {
        self.0.lock().unwrap().push(("items", ids.to_vec()));
        claimable::FIXED.items(None, ids)
    }
    fn claim_items(
        &self,
        _watermark: Option<u64>,
        ids: &[String],
    ) -> Result<Vec<serde_json::Value>, String> {
        self.0.lock().unwrap().push(("claim_items", ids.to_vec()));
        Ok(claimable::FIXED
            .items(None, ids)?
            .into_iter()
            .map(|mut row| {
                let id = row["id"].as_str().unwrap().to_string();
                row["external_ref"] = serde_json::json!(format!("github:o/spira#{id}"));
                row["drafted_by"] = serde_json::json!("sp-r");
                row["labels"] = serde_json::json!([format!("g-{}", &id[3..4])]);
                row
            })
            .collect())
    }
    fn run_dir(&self) -> Result<std::path::PathBuf, String> {
        claimable::FIXED.run_dir()
    }
    fn partitions(
        &self,
        config: &claimable::Config,
    ) -> Result<Vec<spira_config::runes::Partition>, String> {
        claimable::FIXED.partitions(config)
    }
    fn partitions_stamp(&self) -> Result<spira_config::runes::PartitionsStamp, String> {
        claimable::FIXED.partitions_stamp()
    }
}

impl Rig {
    fn claimable(&self, inputs: &Reads) -> (i32, String) {
        let call = Call {
            now: 1_000,
            request: "t/claimable",
            inputs,
        };
        claimable::run(&self.store, &["claimable".to_string()], inputs, &call)
    }

    /// Two READY candidates, one of them the child of `sp-e`, which is no candidate.
    fn with_a_child_of_an_item_that_is_not_a_candidate(&self) -> &Self {
        for id in ["sp-a", "sp-k"] {
            assert_eq!(
                self.call(&["create-bead", id, "--ready", "--repo", "harness"])
                    .0,
                0
            );
        }
        assert_eq!(
            self.call(&["set-claim-inputs", "sp-k", "--parent", "sp-e"])
                .0,
            0
        );
        assert_eq!(self.call(&["set-claim-inputs", "sp-a"]).0, 0);
        self
    }
}

#[test_id(tmh2b9q)]
#[test]
fn a_stored_bias_that_does_not_parse_makes_the_answer_cannot_tell_naming_the_row() {
    let r = Rig::new();
    r.with_a_child_of_an_item_that_is_not_a_candidate();
    let t = state_store::Txn::new().put(
        crate::keys::BIAS_CURRENT,
        state_store::Object::new(serde_json::json!({ "rules": "not a list" })),
    );
    r.store
        .contract()
        .txn(&t, &state_store::Request::new("t/bad", "op", "lc.bias"))
        .unwrap();
    let (code, out) = r.claimable(&Reads::default());
    assert_eq!(code, crate::CANNOT_TELL, "{out}");
    assert!(out.contains("bias/current"), "{out}");
}

#[test_id(t7c2kdn)]
#[test]
fn under_a_bias_the_answer_carries_it_the_parents_and_each_rows_reference_from_one_content_read() {
    let r = Rig::new();
    r.with_a_child_of_an_item_that_is_not_a_candidate();
    r.ok(&["bias", "set", "epic:sp-e", "label:x", "--actor", "op"]);
    let reads = Reads::default();
    let (code, out) = r.claimable(&reads);
    assert_eq!(code, 0, "{out}");
    let answer: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(
        answer["bias"]["rules"],
        serde_json::json!(["epic:sp-e", "label:x"])
    );
    assert_eq!(
        reads.0.lock().unwrap().as_slice(),
        [(
            "claim_items",
            vec!["sp-a".to_string(), "sp-k".to_string(), "sp-e".to_string()]
        )]
    );
    let by_id = |id: &str| {
        answer["beads"]
            .as_array()
            .unwrap()
            .iter()
            .find(|b| b["bead_id"] == id)
            .unwrap()["content"]
            .clone()
    };
    assert_eq!(by_id("sp-k")["external_ref"], "github:o/spira#sp-k");
    assert_eq!(by_id("sp-k")["drafted_by"], "sp-r");
    assert_eq!(answer["parents"].as_array().unwrap().len(), 1);
    assert_eq!(answer["parents"][0]["id"], "sp-e");
}

/// Reads whose claim read follows each row's origin, as the served store's does.
struct Origins(std::sync::Mutex<usize>);

impl claimable::Inputs for Origins {
    fn row_prefix(&self) -> Result<String, String> {
        claimable::FIXED.row_prefix()
    }
    fn config(&self) -> Result<claimable::Config, String> {
        claimable::FIXED.config()
    }
    fn statuses(
        &self,
        ids: &[String],
    ) -> Result<std::collections::BTreeMap<String, (String, String)>, String> {
        claimable::FIXED.statuses(ids)
    }
    fn items(
        &self,
        _watermark: Option<u64>,
        ids: &[String],
    ) -> Result<Vec<serde_json::Value>, String> {
        claimable::FIXED.items(None, ids)
    }
    fn claim_items(
        &self,
        _watermark: Option<u64>,
        ids: &[String],
    ) -> Result<Vec<serde_json::Value>, String> {
        *self.0.lock().unwrap() += 1;
        let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
        crate::plan::with_origins(&ids, &|ids| {
            let ids: Vec<String> = ids.iter().map(|i| i.to_string()).collect();
            Ok(claimable::FIXED
                .items(None, &ids)?
                .into_iter()
                .map(|mut row| {
                    row["came_from"] = match row["id"].as_str() {
                        Some("sp-a") => serde_json::json!("sp-closed"),
                        _ => serde_json::Value::Null,
                    };
                    row
                })
                .collect())
        })
    }
    fn run_dir(&self) -> Result<std::path::PathBuf, String> {
        claimable::FIXED.run_dir()
    }
    fn partitions(
        &self,
        config: &claimable::Config,
    ) -> Result<Vec<spira_config::runes::Partition>, String> {
        claimable::FIXED.partitions(config)
    }
    fn partitions_stamp(&self) -> Result<spira_config::runes::PartitionsStamp, String> {
        claimable::FIXED.partitions_stamp()
    }
}

#[test_id(tc7y1ps)]
#[test]
fn under_a_bias_a_candidates_closed_origin_is_in_the_answer_from_the_one_content_call() {
    let r = Rig::new();
    r.with_a_child_of_an_item_that_is_not_a_candidate();
    r.ok(&["bias", "set", "label:x", "--actor", "op"]);
    let inputs = Origins(std::sync::Mutex::new(0));
    let call = Call {
        now: 1_000,
        request: "t/claimable",
        inputs: &inputs,
    };
    let (code, out) = claimable::run(&r.store, &["claimable".to_string()], &inputs, &call);
    assert_eq!(code, 0, "{out}");
    let answer: serde_json::Value = serde_json::from_str(&out).unwrap();
    let carried: Vec<&str> = answer["parents"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["id"].as_str().unwrap())
        .collect();
    assert!(carried.contains(&"sp-closed"), "{carried:?}");
    assert_eq!(*inputs.0.lock().unwrap(), 1);
}

#[test_id(tx5gq0w)]
#[test]
fn with_no_bias_the_answer_and_its_one_content_read_are_the_plain_ones() {
    let r = Rig::new();
    r.with_a_child_of_an_item_that_is_not_a_candidate();
    let reads = Reads::default();
    let (code, out) = r.claimable(&reads);
    assert_eq!(code, 0, "{out}");
    let answer: serde_json::Value = serde_json::from_str(&out).unwrap();
    let mut keys: Vec<&str> = answer
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort();
    assert_eq!(keys, ["beads", "cannot_tell", "content_error", "rev"]);
    assert_eq!(
        reads.0.lock().unwrap().as_slice(),
        [("items", vec!["sp-a".to_string(), "sp-k".to_string()])]
    );
    assert!(answer["beads"][0]["content"].get("drafted_by").is_none());
}

#[test_id(td14pfy)]
#[test]
fn a_bias_row_adds_only_the_bias_and_the_parents_to_the_claimable_answer() {
    let r = Rig::new();
    r.with_a_child_of_an_item_that_is_not_a_candidate();
    let beads = |reads: &Reads| {
        let (code, out) = r.claimable(reads);
        assert_eq!(code, 0, "{out}");
        let mut answer: serde_json::Value = serde_json::from_str(&out).unwrap();
        answer.as_object_mut().unwrap().remove("rev");
        answer
    };
    let without = beads(&Reads::default());
    r.ok(&["bias", "set", "epic:sp-a", "label:x", "--actor", "op"]);
    let mut with = beads(&Reads::default());
    assert!(with.as_object_mut().unwrap().remove("bias").is_some());
    assert!(with.as_object_mut().unwrap().remove("parents").is_some());
    for bead in with["beads"].as_array_mut().unwrap() {
        let content = bead["content"].as_object_mut().unwrap();
        content.remove("external_ref");
        content.remove("drafted_by");
        content.remove("labels");
    }
    assert_eq!(with, without);
}

#[test_id(tkc3x7p)]
#[test]
fn bias_groups_counts_a_group_wholly_in_flight_as_matched_and_not_claimable() {
    let dir = testkit::TempDir::new("bias-groups-repairs");
    let toml = spira_config::process::fixture_toml(
        dir.path(),
        &[
            ("SPIRA_INCIDENT_LABEL", "g-r"),
            ("SPIRA_RED_TRACKER_LABEL", "g-s"),
            ("SPIRA_MENDER_LABEL", "g-t"),
        ],
    );
    let _env = testkit::env(&[("SPIRA_TOML", Some(&toml.to_string_lossy()))]);
    let r = Rig::new();
    for id in ["sp-a1", "sp-b1", "sp-c1", "sp-r1"] {
        assert_eq!(
            r.call(&["create-bead", id, "--ready", "--repo", "harness"])
                .0,
            0
        );
        assert_eq!(r.call(&["set-claim-inputs", id]).0, 0);
    }
    let mut working = r.store.record("sp-a1").unwrap().unwrap().value;
    working.row.state = lifecycle::bead::BeadState::Working;
    let t = state_store::Txn::new().put(
        crate::keys::lifecycle("sp-a1").as_str(),
        state_store::Object::new(crate::control::records::encode(&working).unwrap()),
    );
    r.store
        .contract()
        .txn(&t, &state_store::Request::new("t/working", "op", "lc.test"))
        .unwrap();
    r.ok(&[
        "bias",
        "set",
        "label:g-a",
        "label:g-b",
        "label:g-c",
        "--actor",
        "op",
    ]);
    let reads = Reads::default();
    let call = Call {
        now: 1_000,
        request: "t/groups",
        inputs: &reads,
    };
    let args = vec!["bias".to_string(), "groups".to_string()];
    let (code, out) = spira_config::process::with_fresh(|| state::run(&r.store, &args, &call))
        .expect("the fixture resolves");
    assert_eq!(code, 0, "{out}");
    let standing: spira_store::bias::Standing = serde_json::from_str(&out).unwrap();
    let seen: Vec<(&str, usize, usize)> = standing
        .groups
        .iter()
        .map(|g| (g.group.as_str(), g.matched, g.claimable))
        .collect();
    assert_eq!(
        seen,
        [
            ("label:g-a", 1, 0),
            ("label:g-b", 1, 1),
            ("label:g-c", 1, 1),
            ("rest", 0, 0)
        ]
    );
    let next = standing.next.unwrap();
    assert_eq!(
        next.group, "repair",
        "a repair is in no group and ranks first"
    );
    r.ok(&["bias", "clear", "--actor", "op"]);
    let (code, out) = state::run(&r.store, &args, &call);
    assert_eq!((code, out.as_str()), (0, "null"));
}
