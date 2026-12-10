use crate::Effects;
use runtime_watchers::deploy_verdict::HostBinding;

impl HostBinding for Effects {
    fn operator_note(&self, input: &str) -> Result<String, String> {
        runtime_watchers::deploy_verdict::operator_note(self.mail.as_deref(), input)
    }
}
