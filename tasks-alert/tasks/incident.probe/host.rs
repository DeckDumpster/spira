use crate::Effects;

impl tasks_alert::incident_probe::Needs for Effects {
    fn base_mail(&self) -> Option<&mail::env::Env> {
        self.base_mail.as_deref()
    }
}
