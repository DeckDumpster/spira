use crate::Settings;
use runtime_watchers::overrides::SettingsBinding;
use std::path::{Path, PathBuf};

impl SettingsBinding for Settings {
    fn overrides_dir(&self) -> &Path {
        &self.world.overrides_dir
    }

    fn config_layers(&self) -> Vec<PathBuf> {
        runtime_watchers::wiki_git::layers()
            .unwrap_or_default()
            .into_iter()
            .map(PathBuf::from)
            .collect()
    }
}
