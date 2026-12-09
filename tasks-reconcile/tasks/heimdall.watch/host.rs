use crate::Effects;

impl tasks_reconcile::reconcile_heimdall::Needs for Effects {
    fn mail(&self) -> Option<&mail::env::Env> {
        self.mail.as_deref()
    }

    fn broker(&self) -> &heimdall::broker::Bus {
        &self.broker
    }

    fn heimdall_alarms(&self, input: &str) -> Result<String, String> {
        Effects::heimdall_alarms(self, input)
    }
}
