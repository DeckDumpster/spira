//! `incidents list`: the world files no incidents, so the list is empty.

use crate::storefacts::Asked;

pub(crate) fn answer(_at: &Asked, argv: &[&str]) -> Option<Result<String, String>> {
    let ["incidents", args @ ..] = argv else {
        return None;
    };
    Some(match args {
        // not-a-lifecycle-list: the incident rows
        ["list"] => Ok("[]".into()),
        _ => Err(format!("incidents {args:?} is not modelled")),
    })
}

#[cfg(test)]
mod tests {
    use crate::storefacts::probe::told;

    #[test_id(tincl01)]
    #[test]
    fn the_world_has_no_incident_rows() {
        assert_eq!(told(&["incidents", "list"]), Ok("[]".to_string()));
    }

    #[test_id(tincl02)]
    #[test]
    fn an_incidents_verb_the_world_does_not_model_is_refused() {
        assert!(told(&["incidents", "list", "--all"]).is_err());
    }
}
