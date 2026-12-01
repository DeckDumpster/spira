#[macro_use]
extern crate spira_test_id;
use lifecycle::delivery::{apply, DeliveryEvent, DeliveryEventKind, DeliveryRow, DeliveryState};
use proptest::prelude::*;

proptest! {
    #[test_id(t98shre)]
    #[test]
    fn only_a_queued_row_is_cut(s in 0u8..3, version in any::<u32>()) {
        let mut row = DeliveryRow::start_queue("sp-prop");
        row.state = [DeliveryState::Queued, DeliveryState::Batched, DeliveryState::Exited][usize::from(s)];
        row.version = version.into();
        let ev = DeliveryEvent { expect: row.state, version: row.version, kind: DeliveryEventKind::Cut { batch_id: "b".into() }, actor: "p".into() };
        prop_assert_eq!(apply(&row, &ev).applied, row.state == DeliveryState::Queued);
    }
}
