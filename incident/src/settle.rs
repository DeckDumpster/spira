//! The settle decision is `incident-pure`'s; the label a persisting alarm carries hashes, so it
//! is made here.

pub use incident_pure::settle::*;

use crate::decide::ref_hash;

pub fn fired_label(fixes: &[String]) -> String {
    let mut f = fixes.to_vec();
    f.sort();
    format!("{FIRED_LABEL_PREFIX}{}", ref_hash(&f.join(",")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tclyzwh)]
    #[test]
    fn the_fired_label_is_stable_across_fix_order_and_differs_per_fix_set() {
        let a = fired_label(&["b".into(), "a".into()]);
        assert_eq!(a, fired_label(&["a".into(), "b".into()]));
        assert_ne!(a, fired_label(&["a".into()]));
    }
}
