use crate::Effects;

impl tasks_landing::Host for Effects {
    fn run_dir(&self) -> &std::path::Path {
        &self.world.run_dir
    }

    fn queue_dir(&self) -> &std::path::Path {
        &self.world.queue_dir
    }

    fn lc_socket(&self) -> &std::path::Path {
        &self.world.lc_socket
    }

    fn refs(&self) -> &spira_pub::refs::RefBus {
        &self.refs
    }

    fn mail(&self) -> Option<&mail::env::Env> {
        self.mail.as_deref()
    }

    fn pr_track(&self, task: &str, open: task_kernel::pr_told::Topics) {
        self.pr_topics.track(task, open)
    }

    fn pr_publish(&self, task: &str, input: &str) -> Result<String, String> {
        self.pr_topics.publish(task, input)
    }
}

/// What the watchers read of the landing group.
pub struct Landed;

impl runtime_watchers::world::Landing for Landed {
    fn rev(
        &self,
        git: &std::path::Path,
        repo: &std::path::Path,
        name: &str,
    ) -> Result<String, String> {
        tasks_landing::unpublished::rev(git, repo, name)
    }
}
