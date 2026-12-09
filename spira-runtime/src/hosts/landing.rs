use std::path::PathBuf;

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

    fn batches_on_store(&self) -> bool {
        self.world.batches_on_store
    }

    fn refs(&self) -> &spira_pub::refs::RefBus {
        &self.refs
    }

    fn mail(&self) -> Option<&mail::env::Env> {
        self.mail.as_deref()
    }

    fn concierge_mail(&self) -> Option<&mail::env::Env> {
        self.concierge_mail.as_deref()
    }

    fn pr_track(&self, task: &str, open: task_kernel::pr_told::Topics) {
        self.pr_topics.track(task, open)
    }

    fn pr_publish(&self, task: &str, input: &str) -> Result<String, String> {
        self.pr_topics.publish(task, input)
    }

    fn publish_kept(&self) -> &tasks_landing::publish::edge::Kept {
        &self.publish_kept
    }

    fn start_unit(
        &self,
        task: &str,
        key: &str,
        argv: Vec<String>,
        vars: Vec<(String, String)>,
        cwd: Option<PathBuf>,
    ) -> Result<String, String> {
        tasks_batcher::batcher_local::edge::start_unit(self, task, key, argv, vars, cwd)
    }
}

/// What the watchers read of the landing group: how far the forge trails each landing ref.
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

    fn fetch(
        &self,
        git: &std::path::Path,
        dir: &std::path::Path,
        args: &[&str],
        deadline: std::time::Duration,
    ) -> Result<String, String> {
        tasks_landing::queue_step::edge::git_through(
            &runtime::ports::SysProc,
            git,
            dir,
            args,
            deadline,
        )
    }

    fn measure(
        &self,
        git: &std::path::Path,
        name: &str,
        now: u64,
    ) -> Result<runtime_watchers::world::Measurement, String> {
        use tasks_landing::unpublished::{measure, Measurement};
        let measured = measure(git, name, now)?;
        Ok(runtime_watchers::world::Measurement {
            record: measured.record(name),
            measured: match measured {
                Measurement::Declared => None,
                Measurement::Measured(m) => Some(runtime_watchers::world::Measured {
                    count: m.count,
                    oldest_arrival: m.oldest_arrival,
                    read_at: m.read_at,
                }),
            },
        })
    }
}
