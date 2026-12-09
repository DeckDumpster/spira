use crate::Effects;

impl tasks_watch::watch_mend::Needs for Effects {
    fn say_stop(&self, stop: (String, Option<serde_json::Value>)) {
        self.dial.say_stop(stop)
    }
}
