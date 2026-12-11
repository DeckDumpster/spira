//! `content list --label`: the content beads carrying one label, of which the world files none.

use crate::storefacts::{flag, Asked};

pub(crate) fn answer(_: &Asked, argv: &[&str]) -> Option<Result<String, String>> {
    let ["content", "list", args @ ..] = argv else {
        return None;
    };
    if args.contains(&"--status") {
        return None;
    }
    flag(args, "--label")?;
    Some(Ok("[]".into()))
}

#[cfg(test)]
mod tests {
    use crate::storefacts::probe::told;

    #[test_id(t7qcvao)]
    #[test]
    fn the_beads_carrying_a_label_are_answered_with_none() {
        let asked = [
            "content", "list", "--label", "trigger", "--limit", "0", "--json", "--brief",
        ];
        assert_eq!(told(&asked), Ok("[]".to_string()));
    }

    #[test_id(thrw556)]
    #[test]
    fn a_call_naming_both_a_label_and_a_status_is_the_status_calls_alone() {
        let asked = [
            "content", "list", "--status", "closed", "--label", "ask", "--limit", "0", "--brief", "--json",
        ];
        assert_eq!(told(&asked), Ok("[]".to_string()));
    }
}
