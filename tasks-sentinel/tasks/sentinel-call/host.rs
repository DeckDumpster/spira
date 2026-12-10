use crate::Effects;

impl tasks_sentinel::sentinel_call::Needs for Effects {
    fn say_stop(&self, said: (String, Option<serde_json::Value>)) {
        self.dial.say_stop(said)
    }

    fn hold_write(&self, spec: &runtime::EffectSpec) -> Result<String, String> {
        runtime_host::programs::ask(self.programs.as_deref(), spec)
    }
}
