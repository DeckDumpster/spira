use crate::Effects;

impl tasks_reconcile::Host for Effects {
    fn run_dir(&self) -> &std::path::Path {
        &self.world.run_dir
    }

    fn lc_socket(&self) -> &std::path::Path {
        &self.world.lc_socket
    }

    fn watch_track(&self, input: &str) {
        Effects::watch_track(self, input)
    }
}
