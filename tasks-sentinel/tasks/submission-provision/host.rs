use crate::Effects;

impl tasks_sentinel::submission_provision::Needs for Effects {
    fn watch_track(&self, input: &str) {
        Effects::watch_track(self, input)
    }

    fn reload_source(&self, source: &str) -> Result<String, String> {
        runtime_host::sources::submission::reload(source)
    }
}
