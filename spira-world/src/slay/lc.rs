//! [`Lifecycle`](super::Lifecycle) over the control store's verbs.

use serde::Deserialize;
use spira_store::lc_call::LcClient;

use super::Lifecycle;

pub struct LcLifecycle(pub Result<LcClient, String>);

impl LcLifecycle {
    pub fn call(&self, argv: &[&str]) {
        if let Ok(c) = &self.0 {
            let _ = c.call(argv);
        }
    }

    /// The verb's stdout when it applied; otherwise the store's own reason.
    fn ask(&self, argv: &[&str]) -> Result<String, String> {
        let client = self.0.as_ref().map_err(Clone::clone)?;
        client
            .call(argv)
            .and_then(|r| r.into_answer())
            .map_err(|e| format!("spira-lc {}: {e}", argv[0]))
    }
}

impl Lifecycle for LcLifecycle {
    fn state(&self, id: &str) -> Option<String> {
        hel::reap::lc_state_on(self.0.as_ref().ok()?, id)
    }
    fn holder(&self, id: &str) -> Option<String> {
        let shown = self.0.as_ref().ok()?.call(&["show", id]).ok()?;
        spira_store::lc_state::parse_show(&shown.out).ok()??.holder
    }
    fn claim_attempts(&self, id: &str) -> Result<Vec<String>, String> {
        #[derive(Deserialize)]
        struct Bound {
            attempts: Vec<Attempt>,
        }
        #[derive(Deserialize)]
        struct Attempt {
            attempt_id: String,
        }
        let out = self.ask(&["claim-attempts", id])?;
        serde_json::from_str::<Bound>(&out)
            .map(|b| b.attempts.into_iter().map(|a| a.attempt_id).collect())
            .map_err(|e| format!("claim-attempts: {e}"))
    }
    fn cancel_attempt(&self, attempt: &str) -> Result<(), String> {
        self.ask(&["cancel-attempt", attempt]).map(|_| ())
    }
    fn disposition(&self, id: &str, why: &str) {
        self.call(&["disposition", id, "slain", why, "slay"]);
    }
    fn holder_dead(&self, id: &str) {
        self.call(&["holder-dead", id, "slay"]);
    }
    fn drop_bead(&self, id: &str, text: &str) {
        self.call(&["drop", id, text, "slay"]);
    }
}
