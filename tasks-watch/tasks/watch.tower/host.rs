use crate::{Effects, Settings};

impl tasks_watch::watch_tower::Needs for Effects {
    fn publisher(&self, name: &str) -> Result<spira_pub::Publisher, spira_pub::PubError> {
        self.dial.publisher(name)
    }
}

impl tasks_watch::watch_tower::SettingsNeeds for Settings {
    fn cockpit_view_dir(&self) -> &std::path::Path {
        &self.world.cockpit_view_dir
    }
}
