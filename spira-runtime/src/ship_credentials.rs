//! `check-config`'s refusal of `lc.ship` acting on an `s3://` destination its process cannot sign for.

use deciders::lc_ship::{NAME, URL_KEY};
use state_store_sqlite::durability::put::{Dest, S3Creds};

/// `Ok` unless the task acts on an `s3://` destination and `lookup` lacks the key. No credential
/// value is in the message.
pub fn check(
    mode: runtime::Mode,
    url: &str,
    lookup: impl Fn(&str) -> Option<String>,
) -> Result<(), String> {
    if mode != runtime::Mode::Act || url.is_empty() {
        return Ok(());
    }
    match Dest::parse(url).map_err(|e| format!("{NAME}: {URL_KEY}: {e}"))? {
        Dest::File(_) => Ok(()),
        Dest::S3 { .. } => S3Creds::from_vars(lookup)
            .map(|_| ())
            .map_err(|e| format!("{NAME}: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(ttbfule)]
    #[test]
    fn credentials_are_demanded_only_of_an_acting_task_with_an_s3_destination() {
        let none = |_: &str| None;
        assert!(check(runtime::Mode::Act, "s3://b/p", none).is_err());
        assert!(check(runtime::Mode::Act, "", none).is_ok());
        assert!(check(runtime::Mode::Act, "file:///x", none).is_ok());
        assert!(check(runtime::Mode::Observe, "s3://b/p", none).is_ok());
    }

    #[test_id(tuhkoey)]
    #[test]
    fn the_refusal_names_the_task_and_what_is_missing_and_no_value() {
        let said = check(runtime::Mode::Act, "s3://b/p", |k| {
            (k == "AWS_REGION").then(|| "a-region".to_string())
        })
        .unwrap_err();
        assert_eq!(
            said,
            "lc.ship: AWS_ACCESS_KEY_ID / AWS_SECRET_ACCESS_KEY are not in the environment"
        );
        let said = check(runtime::Mode::Act, "ftp://nowhere", |_| None).unwrap_err();
        assert!(said.starts_with("lc.ship: SPIRA_LC_BACKUP_URL: "), "{said}");
    }
}
