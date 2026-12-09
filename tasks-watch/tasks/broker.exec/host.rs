use crate::Effects;

impl tasks_watch::broker_exec::Needs for Effects {
    fn once(
        &self,
        key: &str,
        act: impl FnOnce() -> Result<String, String>,
    ) -> Result<String, String> {
        Effects::once(self, key, act)
    }

    fn exec_program(&self, id: &str, bound_ms: u64) -> (i32, String) {
        runtime_host::broker_host::exec_program(id, bound_ms)
    }
}
