//! `journal open-effects`: the effects the run's own journal holds open.

use crate::storefacts::Asked;

pub(crate) fn answer(at: &Asked, argv: &[&str]) -> Option<Result<String, String>> {
    let ["journal", "open-effects"] = argv else {
        return None;
    };
    Some(
        at.journal
            .boot()
            .map_err(|e| e.0)
            .and_then(|boot| serde_json::to_string(&boot.effects).map_err(|e| e.to_string())),
    )
}

#[cfg(test)]
mod tests {
    use crate::storefacts::probe::told;

    #[test_id(t56gltm)]
    #[test]
    fn the_runs_own_journal_is_read() {
        assert!(told(&["journal", "open-effects"]).is_ok_and(|a| a.starts_with('[')));
    }
}
