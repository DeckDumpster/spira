//! `content list --status`: the live content beads, of which the world files none.

use crate::storefacts::{flag, Asked};

pub(crate) fn answer(_: &Asked, argv: &[&str]) -> Option<Result<String, String>> {
    let ["content", "list", args @ ..] = argv else {
        return None;
    };
    flag(args, "--status")?;
    Some(Ok("[]".into()))
}

#[cfg(test)]
mod tests {
    use crate::storefacts::probe::told;

    #[test_id(tygckk9)]
    #[test]
    fn the_live_content_beads_are_answered_with_none() {
        let asked = [
            "content",
            "list",
            "--status",
            "open,in_progress,blocked,deferred",
            "--json",
            "--limit",
            "0",
        ];
        assert_eq!(told(&asked), Ok("[]".to_string()));
    }
}
