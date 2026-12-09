use crate::effects::Standing;

impl Standing<'_> {
    pub fn suspension_reminders_observe(&self, input: &str) -> Result<String, String> {
        self.standing_observe(input, |cfg, input| {
            ::reconciler::observe_reminders(cfg, &input.reminded)
        })
    }

    pub fn suspension_reminder_mail(&self, key: &str, input: &str) -> Result<String, String> {
        let job: crate::suspension_reminders::MailJob =
            serde_json::from_str(input).map_err(|e| e.to_string())?;
        self.once(key, || {
            crate::reconcile_host::send_mail(self.mail.as_deref(), &job.mail)
                .inspect_err(|e| self.log_line(&format!("reconciler: {} failed: {e}", job.what)))?;
            self.log_line(&format!("suspension-reminders: {}", job.what));
            Ok(job.what.clone())
        })
    }
}
