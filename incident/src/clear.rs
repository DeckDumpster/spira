//! A detector closes the incident it filed when its condition ends: the row reads DROPPED with
//! the typed cause `cleared`, and the evidence is the detector's own reading.

use crate::decide::Scope;
use crate::real::RealBd;
use spira_store::lc_call::LcError;

pub const ACTOR: &str = "detector";

/// The detectors that close their own incidents, as a row's `clear:` label names them.
pub const LANDING_STALL: &str = "landing-stall";
pub const GATE_UNJUDGED: &str = "gate-unjudged";
pub const SOP_LINT: &str = "sop-lint";
pub use crate::intake::UNIT_DETECTOR;

pub fn by(detector: &str) -> Option<spira_store::incident::Clear> {
    Some(spira_store::incident::Clear::By(detector.into()))
}

pub fn no_clear() -> Option<spira_store::incident::Clear> {
    Some(spira_store::incident::Clear::NoClear)
}

/// What the store holds for `reference`, as far as closing goes.
pub trait Open {
    /// The unfinished incident beads whose `external_ref` is exactly `reference`.
    fn open_with(&self, reference: &str) -> Result<Vec<String>, String>;
    fn close_cleared(&self, id: &str, evidence: &str) -> Result<(), String>;
}

/// Closes every unfinished incident carrying `reference`; none open is already closed.
pub fn close_cleared(s: &dyn Open, reference: &str, evidence: &str) -> Result<String, String> {
    let open = s.open_with(reference)?;
    for id in &open {
        s.close_cleared(id, evidence)
            .map_err(|e| format!("close {id}: {e}"))?;
    }
    Ok(match open.as_slice() {
        [] => format!("no open incident for {reference}"),
        ids => format!("closed {}", ids.join(" ")),
    })
}

pub struct Real(pub RealBd);

impl Open for Real {
    fn open_with(&self, reference: &str) -> Result<Vec<String>, String> {
        let rows = self
            .0
            .list_beads(Scope::Unfinished, None, None, Some(reference))?;
        Ok(rows.into_iter().map(|(r, _)| r.id).collect())
    }

    fn close_cleared(&self, id: &str, evidence: &str) -> Result<(), String> {
        spira_store::lifecycle_row::close_cleared(id, evidence, ACTOR).map_err(|e| match e {
            LcError::Refused(m)
            | LcError::Fault(m)
            | LcError::ReadEnded(m)
            | LcError::NotRunning(m) => m,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    struct Fake {
        open: Result<Vec<String>, String>,
        closed: RefCell<Vec<(String, String)>>,
        refuse: bool,
    }

    impl Open for Fake {
        fn open_with(&self, _: &str) -> Result<Vec<String>, String> {
            self.open.clone()
        }
        fn close_cleared(&self, id: &str, evidence: &str) -> Result<(), String> {
            if self.refuse {
                return Err("refused".into());
            }
            self.closed.borrow_mut().push((id.into(), evidence.into()));
            Ok(())
        }
    }

    fn fake(open: Result<Vec<String>, String>, refuse: bool) -> Fake {
        Fake {
            open,
            closed: RefCell::default(),
            refuse,
        }
    }

    #[test_id(tj9vnal)]
    #[test]
    fn an_open_incident_with_the_reference_is_closed_with_the_evidence() {
        let f = fake(Ok(vec!["sp-i".into()]), false);
        assert_eq!(
            close_cleared(&f, "incident:x:1", "moot: over"),
            Ok("closed sp-i".into())
        );
        assert_eq!(
            *f.closed.borrow(),
            [("sp-i".to_string(), "moot: over".to_string())]
        );
    }

    #[test_id(tkp9i26)]
    #[test]
    fn an_incident_already_closed_leaves_nothing_to_redo() {
        let f = fake(Ok(vec![]), false);
        assert!(close_cleared(&f, "incident:x:1", "moot: over").is_ok());
        assert!(f.closed.borrow().is_empty());
    }

    #[test_id(t3n4kau)]
    #[test]
    fn a_store_that_cannot_list_or_refuses_the_close_is_an_error_to_redo() {
        assert!(close_cleared(&fake(Err("down".into()), false), "r", "e").is_err());
        assert!(close_cleared(&fake(Ok(vec!["sp-i".into()]), true), "r", "e").is_err());
    }
}
