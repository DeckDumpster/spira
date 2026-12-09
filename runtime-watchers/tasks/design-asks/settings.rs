use crate::Settings;
use runtime_watchers::design_asks::SettingsBinding;
use std::path::Path;

impl SettingsBinding for Settings {
    fn mail_root(&self) -> &Path {
        &self.world.mail
    }
}
