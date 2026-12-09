use crate::Settings;
use runtime_watchers::reconciler::SettingsBinding;
use std::path::PathBuf;

impl SettingsBinding for Settings {
    fn reconciler_reads(&self) -> Vec<reconciler_engine::table::Reads> {
        self.reconciler_rows.reads()
    }

    fn reconciler_row_files(&self) -> Vec<PathBuf> {
        runtime_watchers::row_host::files(&self.reconciler_rows)
    }

    fn reconciler_wake(&self, base: runtime::Wake) -> runtime::Wake {
        runtime_watchers::row_host::wake_of(&self.reconciler_rows, base)
    }
}
