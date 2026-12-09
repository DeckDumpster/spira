use std::sync::atomic::Ordering;

use crate::Effects;

impl tasks_intake::Host for Effects {
    fn run_dir(&self) -> &std::path::Path {
        &self.world.run_dir
    }

    fn lc_socket(&self) -> &std::path::Path {
        &self.world.lc_socket
    }

    fn watch_track(&self, input: &str) {
        Effects::watch_track(self, input)
    }
}

impl Effects {
    fn issue_topics(&self) -> Option<&runtime_host::resident_topics::ResidentTopics> {
        let build = || {
            self.dial
                .publisher("intake.gh")
                .inspect_err(|e| eprintln!("intake.gh: nothing will be published: {e}"))
                .ok()
                .map(runtime_host::resident_topics::ResidentTopics::new)
        };
        self.issue_topics.get_or_init(build).as_ref()
    }

    /// The first call connects, so `publisher/intake.gh` reads up before any issue moves; the
    /// publisher reconnects by itself after that.
    pub(crate) fn issue_connect(&self) {
        if let Some(topics) = self.issue_topics() {
            if !self.issue_asked_to_connect.swap(true, Ordering::SeqCst) {
                topics.connect();
            }
        }
    }

    pub(crate) fn issue_publish(&self, input: &str) -> Result<String, String> {
        self.issue_topics().map_or_else(
            || Ok("not published: no broker configured".into()),
            |t| t.publish(input),
        )
    }
}
