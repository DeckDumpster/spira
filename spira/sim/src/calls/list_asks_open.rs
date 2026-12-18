//! `list-asks --state OPEN`: one open ask for each bead held on an ask, until the answer lifts
//! the hold.

use serde_json::{json, Value};

use crate::loopworld::Lc;
use crate::storefacts::Asked;
use lifecycle::bead::HoldKind;

/// The asks `lc` holds open, as `list-asks` prints them: numbers as strings, oldest first.
pub(crate) fn open_asks(lc: &Lc) -> Value {
    let mut asks: Vec<(u64, Value)> = lc
        .rows
        .values()
        .filter(|r| r.holds.contains(&HoldKind::Ask))
        .map(|r| {
            let opened = lc.written.get(&r.bead_id).copied().unwrap_or_default() / 1000;
            let row = json!({
                "ask_id": format!("ask-{}", r.bead_id),
                "opened_at": opened.to_string(),
                "title": r.reason.clone().unwrap_or_default(),
                "class": "design",
                "work_bead": r.bead_id,
            });
            (opened, row)
        })
        .collect();
    asks.sort_by_key(|(opened, _)| *opened);
    Value::Array(asks.into_iter().map(|(_, row)| row).collect())
}

pub(crate) fn answer(at: &Asked, argv: &[&str]) -> Option<Result<String, String>> {
    let ["list-asks", "--state", "OPEN"] = argv else {
        return None;
    };
    Some(Ok(open_asks(&at.world.lc()).to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storefacts::probe::told;
    use lifecycle::bead::BeadEventKind;
    use lifecycle::reason::HoldCause;

    #[test_id(tufl54r)]
    #[test]
    fn no_open_ask_while_no_bead_is_held_on_one() {
        assert_eq!(
            told(&["list-asks", "--state", "OPEN"]),
            Ok("[]".to_string())
        );
    }

    #[test_id(tufl55s)]
    #[test]
    fn a_bead_held_on_an_ask_is_one_open_ask_until_the_hold_lifts() {
        let mut lc = Lc::default();
        lc.file(0, "sp-q");
        let hold = BeadEventKind::Hold {
            kind: HoldKind::Ask,
            cause: HoldCause::OperatorQuestion,
            detail: Some("which of the two?".into()),
        };
        lc.apply(7_000, "sp-q", "sp-q", hold).unwrap();
        let asks = open_asks(&lc);
        assert_eq!(asks[0]["work_bead"], "sp-q");
        assert_eq!(asks[0]["title"], "which of the two?");
        assert_eq!(asks[0]["opened_at"], "7");
        lc.answer(9_000, "sp-q").unwrap();
        assert_eq!(open_asks(&lc), json!([]));
    }
}
