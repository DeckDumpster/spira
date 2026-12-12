//! [`Lifecycle`](super::Lifecycle) over the control store's verbs.

use spira_store::lc_call::LcClient;

use super::Lifecycle;

pub struct LcLifecycle(pub Result<LcClient, String>);

impl LcLifecycle {
    pub fn call(&self, argv: &[&str]) {
        if let Ok(c) = &self.0 {
            let _ = c.call(argv);
        }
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
