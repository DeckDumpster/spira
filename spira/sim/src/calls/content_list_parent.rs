//! `content list --parent <ids>`: the world files no child under an epic.

use crate::storefacts::{flag, Asked};

pub(crate) fn answer(_: &Asked, argv: &[&str]) -> Option<Result<String, String>> {
    let ["content", "list", args @ ..] = argv else {
        return None;
    };
    flag(args, "--parent")?;
    Some(Ok("[]".into()))
}

#[cfg(test)]
mod tests {
    use crate::storefacts::probe::told;

    #[test_id(tk81y6k)]
    #[test]
    fn a_parents_children_are_answered_with_none() {
        let asked = ["content", "list", "--limit", "0", "--brief", "--json", "--parent", "a,b"];
        assert_eq!(told(&asked), Ok("[]".to_string()));
    }
}
