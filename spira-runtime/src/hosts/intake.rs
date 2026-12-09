use std::sync::atomic::Ordering;

use crate::Effects;

impl tasks_intake::Host for Effects {
    fn run_dir(&self) -> &std::path::Path {
        &self.world.run_dir
    }

    fn lc_socket(&self) -> &std::path::Path {
        &self.world.lc_socket
    }

    fn units(&self) -> Option<&dyn runtime::units::Units> {
        self.units.as_deref()
    }

    fn home_repo_root(&self) -> Result<String, String> {
        tasks_alert::watch_transitions::repo_root(&self.world.repo_map, &self.world.home_repo)
    }

    fn git_read(dir: &std::path::Path, args: &[&str]) -> Result<Vec<u8>, String> {
        runtime_watchers::wiki_git::git_ok(dir, args)
    }

    fn watch_track(&self, input: &str) {
        Effects::watch_track(self, input)
    }

    fn issue_connect(&self) {
        Effects::issue_connect(self)
    }

    fn issue_publish(&self, input: &str) -> Result<String, String> {
        Effects::issue_publish(self, input)
    }

    fn operator_alert(&self, from: &str, subject: &str, body: &str) -> Result<String, String> {
        runtime_watchers::effects::operator_alert(self.mail.as_deref(), from, subject, body)
    }

    fn report_spend(&self) {
        self.forge.report_spend()
    }

    fn count_api_call(caller: &str, status: Option<u16>) {
        use runtime_watchers::api_budget::{count, CACHED, FAILED, FRESH};
        count(
            caller,
            match status {
                Some(304) => CACHED,
                Some(200..=299) => FRESH,
                _ => FAILED,
            },
        );
    }

    fn held_registry(
        &self,
        run: &std::path::Path,
        who: &str,
        home: &std::path::Path,
    ) -> spira_config::repos::Registry {
        tasks_sentinel::held_inputs::held_registry(run, who, std::env::vars().collect(), home)
    }

    fn stamp_files(files: &[std::path::PathBuf]) -> String {
        tasks_sentinel::held_inputs::stamp(|i| files.iter().for_each(|f| i.file(f)))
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
