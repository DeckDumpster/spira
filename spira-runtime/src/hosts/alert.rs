use crate::Effects;

impl tasks_alert::Host for Effects {
    fn run_dir(&self) -> &std::path::Path {
        &self.world.run_dir
    }

    fn units(&self) -> Option<&dyn runtime::units::Units> {
        self.units.as_deref()
    }

    fn watch_track(&self, input: &str) {
        Effects::watch_track(self, input)
    }
}
