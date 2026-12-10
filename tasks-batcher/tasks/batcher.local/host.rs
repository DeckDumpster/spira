use crate::Effects;

impl tasks_batcher::batcher_local::Needs for Effects {
    fn units(&self) -> Option<&dyn runtime::units::Units> {
        self.units.as_deref()
    }

    fn raise_alarm(&self, input: &str) -> Result<String, String> {
        tasks_batcher::batcher_local::edge::alarm(input)
    }

    fn clear_alarm(&self, reference: &str) -> Result<String, String> {
        tasks_batcher::batcher_local::edge::clear(reference)
    }
}
