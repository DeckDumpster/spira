//! The reconciler row runs on what its rows read and on the deadlines its observations arm,
//! never on a period: a task rig with the engine's sweep, virtual time, a scripted observation.

use std::sync::{Arc, Mutex};

use reconciler_engine::table::Parts;
use runtime::event::EventKind;
use runtime::taskrig::TaskRig;
use runtime::units::{Exit, UnitHandle, UnitRan};
use runtime::{StoreChanged, STORE_STREAM};
use spira_runtime::row_host::{PassIn, PassOut, RowSource};
use spira_runtime::watchers::reconciler::{NAME, STREAM, TICK};
use spira_runtime::watchers::reconciler_rows::PASS;

const DAY_MS: u64 = 86_400_000;
const LOOK_WINDOW_MS: u64 = 11_000;

fn row() -> &'static spira_runtime::tasks::Task {
    spira_runtime::tasks::all()
        .find(|t| t.name == NAME)
        .unwrap()
}

fn rig() -> TaskRig {
    rig_arming(None, false)
}

/// A pass arms its deadline `armed` seconds after it, on the first pass alone with `first_only`.
fn rig_arming(armed: Option<u64>, first_only: bool) -> TaskRig {
    let mut s = spira_runtime::settings::fixture();
    s.task_modes.insert(NAME.into(), runtime::Mode::Act);
    s.reconciler_rows = RowSource::new(|| {
        let row = Parts::named("kept")
            .desired(|| None)
            .observe(|| reconciler_engine::table::Observation::Unknown("none".into()))
            .gap(|_, _| 0.0)
            .step("kept", |_| unreachable!())
            .judge(|_, _| reconciler_engine::table::Judgement::Effective)
            .reads(reconciler_engine::table::Reads::backstop_only());
        row.build().into_iter().collect()
    });
    let reg = spira_runtime::watchers::reconciler_rows::hosting(&s);
    let rig = TaskRig::new(1, reg.with_wake(spira_runtime::wake(row(), &s)))
        .unwrap()
        .with_sweep();
    let seen = Arc::new(Mutex::new(0u64));
    rig.double(PASS, move |input| {
        let asked: PassIn = serde_json::from_str(input).unwrap();
        *seen.lock().unwrap() += 1;
        let due = armed
            .filter(|_| !first_only || *seen.lock().unwrap() == 1)
            .map(|a| asked.at + a * 1000);
        Ok(serde_json::to_string(&PassOut {
            due,
            ..PassOut::default()
        })
        .unwrap())
    })
}

fn looks(rig: &TaskRig) -> Vec<u64> {
    rig.requested()
        .iter()
        .filter(|q| q.name == PASS)
        .map(|q| q.at)
        .collect()
}

fn started() -> TaskRig {
    let mut rig = rig();
    rig.tick(STREAM, EventKind::new(TICK, "")).unwrap();
    rig
}

fn backstop_ms() -> u64 {
    let period = row()
        .period
        .expect("the reconciler keeps a backstop period");
    assert_eq!(period.duty, spira_runtime::tasks::Duty::Backstop);
    (period.every)(&spira_runtime::settings::fixture())
}

#[test_id(tcwfavo)]
#[test]
fn a_virtual_day_with_no_change_and_no_delivery_looks_once_per_backstop_and_not_because_time_passed(
) {
    let mut rig = started();
    let backstop = backstop_ms();
    assert_ne!(
        backstop, 900_000,
        "the fixture pins a backstop that is not the shipped default"
    );
    rig.advance(DAY_MS - 1).unwrap();
    let all = looks(&rig);
    assert_eq!(all.len() as u64, DAY_MS.div_ceil(backstop), "{all:?}");
    assert!(
        all.windows(2).all(|w| w[1] - w[0] == backstop),
        "a look comes one backstop after the last: {all:?}"
    );
}

/// Each cause, delivered half a backstop after the boot look, is one look within the gap, and the next backstop look is a full period after it.
fn assert_a_pass_of_this_cause_restarts_the_backstop(
    deliver: impl Fn(&mut TaskRig),
    mut rig: TaskRig,
) {
    let backstop = backstop_ms();
    rig.tick(STREAM, EventKind::new(TICK, "")).unwrap();
    rig.advance(backstop / 2).unwrap();
    assert_eq!(looks(&rig), vec![0]);
    let at = rig.now();
    deliver(&mut rig);
    rig.advance(LOOK_WINDOW_MS).unwrap();
    let all = looks(&rig);
    assert_eq!(all.len(), 2, "{all:?}");
    assert!(
        all[1] >= at && all[1] - at <= LOOK_WINDOW_MS && all[1] < backstop,
        "{all:?} from {at}"
    );
    let caused = all[1];
    rig.advance(caused + backstop - rig.now() - 1_000).unwrap();
    assert_eq!(
        looks(&rig).len(),
        2,
        "no backstop look before a full period after the pass: {:?}",
        looks(&rig)
    );
    rig.advance(2_000).unwrap();
    assert_eq!(looks(&rig)[2], caused + backstop, "{:?}", looks(&rig));
}

#[test_id(tc9fimv)]
#[test]
fn a_store_key_it_declares_restarts_the_backstop_period() {
    let deliver = |rig: &mut TaskRig| {
        rig.deliver(
            STORE_STREAM,
            StoreChanged {
                rev: 2,
                keys: vec!["lifecycle/sp-a".into()],
                ..Default::default()
            }
            .kind(),
        )
        .unwrap()
    };
    assert_a_pass_of_this_cause_restarts_the_backstop(deliver, rig());
}

#[test_id(thkqpvk)]
#[test]
fn a_declared_file_restarts_the_backstop_period() {
    let deliver = |rig: &mut TaskRig| {
        let declared = (row().files)(&spira_runtime::settings::fixture());
        let path = declared
            .first()
            .expect("the row declares a file")
            .to_string_lossy()
            .into_owned();
        rig.deliver_files(&[&path]).unwrap();
    };
    assert_a_pass_of_this_cause_restarts_the_backstop(deliver, rig());
}

#[test_id(t5powfq)]
#[test]
fn a_unit_ending_restarts_the_backstop_period() {
    let deliver = |rig: &mut TaskRig| {
        let ran = UnitRan {
            handle: UnitHandle::named("spira-groom-prod.service"),
            exit: Exit::Code(0),
            duration_ms: 1,
        };
        rig.deliver(runtime::sources::UNITS_STREAM, ran.event_kind())
            .unwrap();
    };
    assert_a_pass_of_this_cause_restarts_the_backstop(deliver, rig());
}

#[test_id(tv4ow6z)]
#[test]
fn a_forge_job_delivery_restarts_the_backstop_period() {
    let deliver = |rig: &mut TaskRig| {
        let job = runtime::ForgeChanged {
            repository: "acme/widgets".into(),
            kind: runtime::ForgeKind::JobLeftQueue,
            number: Some(9),
        };
        rig.deliver(runtime::FORGE_STREAM, job.kind()).unwrap();
    };
    assert_a_pass_of_this_cause_restarts_the_backstop(deliver, rig());
}

#[test_id(t67kqxz)]
#[test]
fn an_armed_deadline_restarts_the_backstop_period() {
    let backstop = backstop_ms();
    let armed = backstop / 1000 * 3 / 4;
    let mut rig = rig_arming(Some(armed), true);
    rig.tick(STREAM, EventKind::new(TICK, "")).unwrap();
    rig.advance(armed * 1000 - 1_000).unwrap();
    assert_eq!(looks(&rig), vec![0]);
    rig.advance(2_000).unwrap();
    assert_eq!(looks(&rig), vec![0, armed * 1000]);
    rig.advance(backstop - 3_000).unwrap();
    assert_eq!(looks(&rig).len(), 2, "{:?}", looks(&rig));
    rig.advance(2_000).unwrap();
    assert_eq!(looks(&rig)[2], armed * 1000 + backstop, "{:?}", looks(&rig));
}

#[test_id(td632bk)]
#[test]
fn a_store_key_under_a_prefix_it_declares_moves_it_to_one_look_within_its_gap_and_none_before() {
    let mut rig = started();
    rig.advance(backstop_ms() / 2).unwrap();
    assert_eq!(looks(&rig).len(), 1);
    let at = rig.now();
    rig.deliver(
        STORE_STREAM,
        StoreChanged {
            rev: 2,
            keys: vec!["lifecycle/sp-a".into()],
            ..Default::default()
        }
        .kind(),
    )
    .unwrap();
    rig.advance(LOOK_WINDOW_MS).unwrap();
    let all = looks(&rig);
    assert_eq!(all.len(), 2, "{all:?}");
    assert!(
        all[1] >= at && all[1] - at <= LOOK_WINDOW_MS,
        "{all:?} from {at}"
    );
}

#[test_id(tbodpc1)]
#[test]
fn a_unit_it_audits_ending_moves_it_to_one_look_and_a_key_it_does_not_declare_moves_nothing() {
    let mut rig = started();
    rig.advance(backstop_ms() / 2).unwrap();
    rig.deliver(
        STORE_STREAM,
        StoreChanged {
            rev: 2,
            keys: vec!["unrelated/k".into()],
            ..Default::default()
        }
        .kind(),
    )
    .unwrap();
    rig.advance(LOOK_WINDOW_MS).unwrap();
    assert_eq!(looks(&rig).len(), 1, "an undeclared key woke it");
    let ran = UnitRan {
        handle: UnitHandle::named("spira-groom-prod.service"),
        exit: Exit::Code(0),
        duration_ms: 1,
    };
    rig.deliver(runtime::sources::UNITS_STREAM, ran.event_kind())
        .unwrap();
    rig.advance(LOOK_WINDOW_MS).unwrap();
    assert_eq!(looks(&rig).len(), 2, "{:?}", looks(&rig));
}

#[test_id(tgk321b)]
#[test]
fn a_deadline_an_observation_carries_is_a_look_at_that_instant_and_not_before() {
    let armed = backstop_ms() / 1000 * 3 / 4;
    let mut rig = rig_arming(Some(armed), false);
    rig.tick(STREAM, EventKind::new(TICK, "")).unwrap();
    rig.advance(armed * 1000 - 1_000).unwrap();
    assert_eq!(looks(&rig), vec![0]);
    rig.advance(2_000).unwrap();
    assert_eq!(looks(&rig)[..2], [0, armed * 1000]);
}

#[test_id(td3o9mk)]
#[test]
fn a_change_to_a_file_it_declares_moves_it_to_one_look() {
    let mut rig = started();
    rig.advance(backstop_ms() / 2).unwrap();
    let declared = (row().files)(&spira_runtime::settings::fixture());
    let path = declared
        .first()
        .expect("the row declares a file")
        .to_string_lossy()
        .into_owned();
    rig.deliver_files(&[&path]).unwrap();
    rig.advance(LOOK_WINDOW_MS).unwrap();
    assert_eq!(looks(&rig).len(), 2, "{:?}", looks(&rig));
}
