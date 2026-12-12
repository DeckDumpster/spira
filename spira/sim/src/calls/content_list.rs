//! `content list`: the beads the scenario files among the ids asked for, and no bead for a label.

use serde_json::{json, Value};

use crate::storefacts::{flag, Asked};

pub(crate) fn answer(at: &Asked, argv: &[&str]) -> Option<Result<String, String>> {
    let ["content", "list", args @ ..] = argv else {
        return None;
    };
    if args.contains(&"--status") {
        return None;
    }
    Some(content_list(at, args))
}

fn content_list(at: &Asked, args: &[&str]) -> Result<String, String> {
    if let Some(other) = args.iter().enumerate().find_map(|(i, a)| {
        let value_of = |f: &str| i > 0 && args[i - 1] == f;
        let known = matches!(
            *a,
            "--all" | "--brief" | "--json" | "--limit" | "--id" | "--label-any"
        ) || value_of("--limit")
            || value_of("--id")
            || value_of("--label-any");
        (!known).then_some(*a)
    }) {
        return Err(format!("content list {other} is not modelled"));
    }
    let lc = at.world.lc();
    match (flag(args, "--id"), flag(args, "--label-any")) {
        (Some(ids), None) => Ok(Value::Array(
            ids.split(',')
                .filter(|id| lc.items.contains_key(*id))
                .map(|id| json!({ "id": id }))
                .collect(),
        )
        .to_string()),
        (None, Some(_)) => Ok("[]".into()),
        _ => Err("content list of every bead is not modelled".into()),
    }
}

#[cfg(test)]
mod tests {
    use crate::storefacts::probe::told;

    #[test_id(t0qdthg)]
    #[test]
    fn a_label_is_answered_with_no_bead() {
        let asked = [
            "content",
            "list",
            "--limit",
            "0",
            "--json",
            "--label-any",
            "ask",
        ];
        assert_eq!(told(&asked), Ok("[]".to_string()));
    }

    #[test_id(tcl1ux2)]
    #[test]
    fn an_id_the_world_does_not_file_is_listed_as_no_bead() {
        let asked = ["content", "list", "--all", "--limit", "0", "--id", "none", "--json"];
        assert_eq!(told(&asked), Ok("[]".to_string()));
    }
}
