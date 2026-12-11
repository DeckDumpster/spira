use crate::Effects;

impl Effects {
    /// `intake.gh.publish`: the issues that changed, each retained on its own topic by the
    /// scheduler's resident source, since the program that read them ends with its turn.
    pub(crate) fn issues_publish(&self, input: &str) -> Result<String, String> {
        self.issue_topics().map_or_else(
            || Ok("not published: no broker configured".into()),
            |t| t.publish(input),
        )
    }

    /// The publisher, built and connected on first use: the intake observe asks for it, so the
    /// source reads up before any issue moves.
    pub(crate) fn issue_topics(&self) -> Option<&runtime_host::resident_topics::ResidentTopics> {
        self.issues
            .get_or_init(|| {
                runtime_host::pr_topics::source_publisher(&self.dial)
                    .inspect_err(|e| eprintln!("issue topics: nothing will be published: {e}"))
                    .ok()
                    .map(|p| {
                        let topics = runtime_host::resident_topics::ResidentTopics::new(p);
                        topics.connect();
                        topics
                    })
            })
            .as_ref()
    }
}
