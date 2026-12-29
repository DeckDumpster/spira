//! Whether a member whose tip changes a test may join a round or batch: only once its test review
//! is clean. A running, sent-back, voiceless or unbegun review keeps it out, certified or not.

use std::path::Path;

use gate::test_review::admit::{self, Admission};

use super::round::Skip;
use super::Ctx;

pub(super) const KIND: &str = "test-review";

pub(super) fn why(c: &Ctx, path: &Path, id: &str, tip: &str) -> Option<String> {
    let armed = spira_config::process::cfg_bool(gate::test_review::ARMED_KEY).unwrap_or(false);
    if !armed || c.r.name != c.s.home_repo {
        return None;
    }
    let Some(landing) = c.r.landref.as_deref() else {
        return Some(format!(
            "{id}: no landing ref to read its test review against — not admitted"
        ));
    };
    let git = gate::test_review::git::Git::new(path);
    let a = admit::admission(&admit::Ask {
        run: &c.s.run,
        git: &git,
        landing,
        bead: id,
        tip,
        armed,
        refuting: spira_config::test_review_ledger::refutation(&c.s.run, id)
            .is_some_and(|f| f.tip == tip),
        now: gate::test_review::now_secs(),
        fx: &gate::test_review::session::Real,
    });
    let reason = match a {
        Admission::Admit => return None,
        Admission::Wait(w) => w,
        Admission::Begin => "its test review has not begun".into(),
        Admission::Return(t) => format!("its test review does not stand: {}", t.trim()),
    };
    Some(format!(
        "{id}: {reason} — not admitted until a clean review at {tip}"
    ))
}

pub(super) fn refusal(c: &Ctx, path: &Path, id: &str, tip: &str) -> Option<Skip> {
    why(c, path, id, tip).map(|why| Skip {
        id: id.to_string(),
        kind: KIND,
        image: None,
        executor: None,
        again: false,
        why,
    })
}
