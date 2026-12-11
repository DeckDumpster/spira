//! `watch.refusals.file`: the incident of a refusal class past its baseline.

use deciders::watch_refusals::{Filing, FILE};

/// Files the incident in-process, exactly as `incident file <title> -` files it.
pub fn file(input: &str) -> Result<String, String> {
    let f: Filing = serde_json::from_str(input).map_err(|e| format!("{FILE}: {e}"))?;
    incident::intake::file_payload_with(&f.title, f.body.as_bytes(), declare)
        .map(|()| format!("filed {}", f.title))
}

/// A refusal class over its baseline is a count in a window, with no reading kept to end it.
pub fn declare(e: &mut incident::intake::Env) {
    e.clear = incident::clear::no_clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(t1qw1y2)]
    #[test]
    fn a_filing_with_unreadable_input_is_refused() {
        let err = file("{").unwrap_err();
        assert!(err.starts_with(FILE), "{err}");
    }

    #[test_id(thb4g2t)]
    #[test]
    fn a_refusal_class_incident_declares_it_has_no_clear() {
        assert_eq!(
            incident::intake::declaration_of(declare),
            incident::clear::no_clear()
        );
    }
}
