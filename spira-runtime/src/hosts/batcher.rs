use crate::Effects;

impl tasks_batcher::Host for Effects {
    fn refs(&self) -> &spira_pub::refs::RefBus {
        &self.refs
    }

    fn units(&self) -> Option<&dyn runtime::units::Units> {
        self.units.as_deref()
    }

    fn send_ask(&self, input: &str) -> Result<String, String> {
        use tasks_reconcile::incident_alarms::{send, Delivery};
        send(&Delivery::over(self)?, input)
    }

    fn raise_alarm(&self, input: &str) -> Result<String, String> {
        tasks_watch::watch_tower::alarm(input)
    }

    fn clear_alarm(&self, reference: &str) -> Result<String, String> {
        tasks_watch::watch_tower::clear(reference)
    }
}
