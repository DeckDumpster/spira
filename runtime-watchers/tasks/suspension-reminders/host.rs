use crate::Effects;
use runtime_watchers::suspension_reminders::HostBinding;

impl HostBinding for Effects {
    fn suspension_reminders_observe(&self, input: &str) -> Result<String, String> {
        self.standing().suspension_reminders_observe(input)
    }

    fn suspension_reminder_mail(&self, key: &str, input: &str) -> Result<String, String> {
        self.standing().suspension_reminder_mail(key, input)
    }
}
