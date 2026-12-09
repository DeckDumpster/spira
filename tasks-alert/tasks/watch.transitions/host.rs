use crate::Effects;

impl tasks_alert::watch_transitions::Needs for Effects {
    fn transitions_snapshot(&self, input: &str) -> Result<String, String> {
        self.alerted.transitions_snapshot(input)
    }
}
