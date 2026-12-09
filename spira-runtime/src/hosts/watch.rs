use crate::{Effects, Settings};

impl tasks_watch::Host for Effects {
    fn run_dir(&self) -> &std::path::Path {
        &self.world.run_dir
    }

    fn lc_socket(&self) -> &std::path::Path {
        &self.world.lc_socket
    }

    fn metrics_endpoint(&self) -> Option<&str> {
        self.world.metrics_endpoint.as_deref()
    }

    fn publisher(&self, name: &str) -> Result<spira_pub::Publisher, spira_pub::PubError> {
        self.dial.publisher(name)
    }

    fn say_stop(&self, stop: (String, Option<serde_json::Value>)) {
        self.dial.say_stop(stop)
    }

    fn watch_track(&self, input: &str) {
        Effects::watch_track(self, input)
    }

    fn once(
        &self,
        key: &str,
        act: impl FnOnce() -> Result<String, String>,
    ) -> Result<String, String> {
        Effects::once(self, key, act)
    }

    fn exec_program(&self, id: &str, bound_ms: u64) -> (i32, String) {
        runtime_host::broker_host::exec_program(id, bound_ms)
    }
}

impl tasks_watch::WatchSettings for Settings {
    fn cockpit_view_dir(&self) -> &std::path::Path {
        &self.world.cockpit_view_dir
    }
}

impl Effects {
    fn watch_topics(&self) -> Option<&runtime_host::watch_topics::WatchTopics> {
        let build = || {
            runtime_host::pr_topics::source_publisher(&self.dial)
                .inspect_err(|e| eprintln!("watch rows: nothing will be published: {e}"))
                .ok()
                .map(runtime_host::watch_topics::WatchTopics::new)
        };
        self.watch_topics.get_or_init(build).as_ref()
    }

    /// What a watch row's observe was asked with: nothing to say builds no publisher.
    pub(crate) fn watch_track(&self, input: &str) {
        if !runtime_host::watch_topics::carries(input) {
            return;
        }
        if let Some(topics) = self.watch_topics() {
            topics.track(input);
        }
    }

    pub(crate) fn watch_publish(&self, input: &str) -> Result<String, String> {
        self.watch_topics().map_or_else(
            || Ok("not published: no broker configured".into()),
            |t| t.publish(input),
        )
    }
}
