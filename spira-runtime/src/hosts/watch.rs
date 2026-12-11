use crate::Effects;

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

    /// What the mail observe was asked with: each mailbox's retained unread mail, under its own
    /// prefix.
    pub(crate) fn mail_track(&self, input: &str) {
        let Ok(asked) = serde_json::from_str::<deciders::mail_answers::ObserveIn>(input) else {
            return;
        };
        for (mailbox, published) in asked.published {
            self.watch_track(&runtime_host::watch_topics::carried_under(
                &deciders::mail_answers::mail_prefix(&mailbox),
                published,
            ));
        }
    }

    pub(crate) fn watch_publish(&self, input: &str) -> Result<String, String> {
        self.watch_topics().map_or_else(
            || Ok("not published: no broker configured".into()),
            |t| t.publish(input),
        )
    }
}
