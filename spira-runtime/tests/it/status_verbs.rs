//! `scheduler bound`, `holds`, `uncalled` and `fleet` on the control socket's own
//! path: answered from the carry `sentinel-call` leaves on the status board, and "cannot tell"
//! until it has made a pass.

use std::sync::Arc;

use deciders::sentinel_call as sc;
use runtime::engine::StatusBoard;
use runtime::host::{EffectRunner, VirtualDriver};
use runtime::ports::{Clock, VirtualClock};
use runtime::{Engine, MemJournal};
use runtime_host::status::Control;
use spira_runtime::Effects;
use testkit::lc_store::LcStore;

const NO_PASS: &str = "cannot tell: no call pass has run yet";
const VERBS: [&str; 4] = ["bound", "holds", "uncalled", "fleet"];

struct Observing(String);

impl EffectRunner for Observing {
    fn run(&self, _: &str, spec: &runtime::EffectSpec) -> Result<String, String> {
        match spec.name.as_str() {
            sc::OBSERVE => Ok(self.0.clone()),
            other => Err(format!("{other} is not asked in this test")),
        }
    }

    fn class(&self, spec: &runtime::EffectSpec) -> runtime::pools::EffectClass {
        Effects::default().class(spec)
    }
}

fn ask(control: &Control, verb: &str) -> Result<String, String> {
    control
        .respond(&["scheduler".into(), verb.into()])
        .map_err(|e| e.to_string())
}

struct Rev;

impl runtime::changes::Changes for Rev {
    fn rev(&self) -> Option<u64> {
        Some(1)
    }
}

fn engine_over(snapshot: String, until_ms: u64) -> Control {
    let store = LcStore::serving("status-verbs");
    let root = testkit::TempDir::new("status-verbs");
    let settings = crate::settings::settings_over(&store, root.path());
    let clock = VirtualClock::new(1_700_000_000_000);
    let board = Arc::new(StatusBoard::default());
    let registrations: Vec<_> = spira_runtime::registrations(&settings)
        .into_iter()
        .filter(|r| r.name == sc::NAME)
        .collect();
    assert_eq!(registrations.len(), 1);
    let mut engine = Engine::open(MemJournal::new(), Arc::new(clock.clone()), registrations, 7)
        .expect("the engine opens")
        .with_sweep(60_000, Arc::new(Rev))
        .with_status_board(board.clone());
    spira_runtime::start_causes(&mut engine, &settings, 0);
    let until = clock.now_ms() + until_ms;
    let mut driver = VirtualDriver::new(engine, clock.clone(), Arc::new(Observing(snapshot)));
    while driver.step(until).expect("the loop runs") {}
    Control::new(board, Arc::new(|_, _, _| Ok(())), Arc::new(clock))
        .with_verb(Arc::new(spira_runtime::status_verbs::answer))
}

#[test_id(tv6na3q)]
#[test]
fn each_verb_cannot_tell_before_the_first_call_pass_and_answers_the_documents_the_pass_carried() {
    let before = engine_over(String::new(), 0);
    for verb in VERBS {
        assert_eq!(ask(&before, verb).unwrap_err(), NO_PASS, "{verb}");
    }

    let snap = sc::Snapshot {
        roster: vec!["builder".into()],
        runes: [("builder".to_string(), sc::RuneCfg::default())].into(),
        ready_by_rune: [("builder".to_string(), Some(0))].into(),
        urgent: Some(vec![]),
        express_ready: Some(0),
        max_live: Some(4),
        max_dwarves: Some(4),
        ..sc::Snapshot::default()
    };
    let after = engine_over(serde_json::to_string(&snap).unwrap(), 5 * 60_000);
    let bound: serde_json::Value = serde_json::from_str(&ask(&after, "bound").unwrap()).unwrap();
    assert!(bound.is_array(), "{bound}");
    let holds: serde_json::Value = serde_json::from_str(&ask(&after, "holds").unwrap()).unwrap();
    assert_eq!(holds, serde_json::json!([]));
    let uncalled: serde_json::Value =
        serde_json::from_str(&ask(&after, "uncalled").unwrap()).unwrap();
    assert!(uncalled.is_object(), "{uncalled}");
    let split: unit_model::fleet::Split =
        serde_json::from_str(&ask(&after, "fleet").unwrap()).unwrap();
    assert!(split.at_ms >= 1_700_000_000_000, "{split:?}");
    assert_eq!(split.total(), 0, "{split:?}");
    assert!(
        after
            .respond(&["scheduler".into(), "nothing-of-sentinel-call".into()])
            .is_err(),
        "a verb of no one's is not answered by this one"
    );
}
