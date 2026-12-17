//! `requeue-orphans --actor <actor>`: a bead in delivery that no open round names. The world
//! keeps no record of the rounds a requeue would spare, so it names none.

use serde_json::json;

use crate::storefacts::Asked;
use lifecycle::bead::BeadState;

pub(crate) fn answer(at: &Asked, argv: &[&str]) -> Option<Result<String, String>> {
    let ["requeue-orphans", "--actor", _] = argv else {
        return None;
    };
    let lc = at.world.lc();
    let orphans: Vec<&str> = lc
        .rows
        .values()
        .filter(|r| r.state == BeadState::InDelivery)
        .filter(|r| {
            !lc.rounds_log
                .iter()
                .any(|round| !round.ended() && round.members.iter().any(|(id, _)| *id == r.bead_id))
        })
        .map(|r| r.bead_id.as_str())
        .collect();
    Some(Ok(json!({
        "orphans": orphans,
        "repos": {},
        "requeued": [],
        "leased": [],
        "running": [],
        "failed": [],
        "phantom_batches": [],
        "abandoned": [],
    })
    .to_string()))
}

#[cfg(test)]
mod tests {
    use crate::storefacts::probe::told;

    #[test_id(t8c7vmx)]
    #[test]
    fn no_bead_is_orphaned_and_applying_the_requeue_is_refused() {
        assert!(told(&["requeue-orphans", "--actor", "reconciler"])
            .is_ok_and(|a| a.contains("\"orphans\":[]")));
        assert!(
            told(&["requeue-orphans", "--actor", "reconciler", "--apply"])
                .is_err_and(|why| why.contains("not modelled"))
        );
    }
}
