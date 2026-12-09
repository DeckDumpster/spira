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

/// What the batcher's pause ask delivers outside the process, and how the composition drives it.
pub fn batcher_local_declared() -> Vec<crate::compose::Declared> {
    use crate::compose::{Declared, Delivery};
    vec![Declared {
        delivers: Delivery::Alert {
            mailbox: "operator",
            subject: "composition pause ask",
        },
        drive: |hosted, _| {
            crate::compose::run_with(
                hosted,
                tasks_batcher::batcher_local::PAUSE_ASK,
                &super::reconcile::composition_ask("composition pause ask"),
            )
        },
    }]
}
