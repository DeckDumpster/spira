use crate::Effects;

impl tasks_cockpit::concierge_ensure::Needs for Effects {
    fn send_alert(&self, input: &str) -> Result<String, String> {
        tasks_alert::alert::send(self, input)
    }
}
