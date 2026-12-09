use crate::Effects;

impl tasks_reconcile::incident_alarms::Needs for Effects {
    fn base_mail(&self) -> Option<&mail::env::Env> {
        self.base_mail.as_deref()
    }
}
