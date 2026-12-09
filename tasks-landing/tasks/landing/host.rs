use crate::Effects;

impl tasks_landing::landing::Needs for Effects {
    fn concierge_mail(&self) -> Option<&mail::env::Env> {
        self.concierge_mail.as_deref()
    }
}
