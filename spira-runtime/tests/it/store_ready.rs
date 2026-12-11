//! The boot's wait on the store's start, against a real broker: what wakes it is the store saying
//! it is serving.

use std::time::Duration;

use runtime_host::store::Serving;
use spira_pub::topics::SERVE_LC;
use testkit::broker::Broker;

/// What a wait the store answers is given; it returns as soon as the store's word is mirrored.
const ANSWERED: Duration = Duration::from_secs(30);
/// clock-safe: caps a wait that must hear nothing, so it ends on its deadline.
const UNANSWERED: Duration = Duration::from_millis(50);

fn says_serving(broker: &Broker, at: u64) {
    testkit::broker::retain(
        broker.socket(),
        &[(
            SERVE_LC.into(),
            serde_json::json!({ "release": null, "at": at }).to_string(),
        )],
    );
}

#[test_id(trgfnms)]
#[test]
fn a_boot_is_woken_by_each_start_the_store_says_and_not_again_by_one_it_has_heard() {
    let broker = Broker::up();
    says_serving(&broker, 1);
    let serving = Serving::on(spira_pub::Retained::on(
        broker.socket(),
        SERVE_LC,
        &format!("store-ready-{}", std::process::id()),
    ));
    assert!(
        serving.wait(ANSWERED),
        "the start said before the boot began"
    );
    assert!(
        !serving.wait(UNANSWERED),
        "a start already heard does not wake the boot again"
    );
    says_serving(&broker, 2);
    assert!(serving.wait(ANSWERED), "the store's restart wakes the boot");
}

#[test_id(tb82l1s)]
#[test]
fn with_no_broker_a_wait_is_its_deadline_alone() {
    let serving = Serving::on(Err("no broker".into()));
    assert!(!serving.wait(Duration::ZERO));
}
