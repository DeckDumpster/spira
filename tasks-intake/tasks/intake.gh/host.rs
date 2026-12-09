use crate::Effects;

impl tasks_intake::intake_gh::Needs for Effects {
    fn issue_connect(&self) {
        Effects::issue_connect(self)
    }

    fn issue_publish(&self, input: &str) -> Result<String, String> {
        Effects::issue_publish(self, input)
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
