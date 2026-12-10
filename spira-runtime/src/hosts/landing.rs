use crate::Effects;

impl tasks_landing::Host for Effects {
    fn lc_socket(&self) -> &std::path::Path {
        &self.world.lc_socket
    }

    fn mail(&self) -> Option<&mail::env::Env> {
        self.mail.as_deref()
    }

    fn pr_publish(&self, task: &str, input: &str) -> Result<String, String> {
        self.pr_topics.publish(task, input)
    }
}
