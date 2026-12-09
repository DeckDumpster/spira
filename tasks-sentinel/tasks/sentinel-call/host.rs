use crate::Effects;

impl tasks_sentinel::sentinel_call::Needs for Effects {
    fn say_stop(&self, said: (String, Option<serde_json::Value>)) {
        self.dial.say_stop(said)
    }
}
