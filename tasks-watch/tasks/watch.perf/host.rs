use crate::Effects;

impl tasks_watch::watch_perf::Needs for Effects {
    fn watch_track(&self, input: &str) {
        Effects::watch_track(self, input)
    }
}
