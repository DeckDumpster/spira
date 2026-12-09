use crate::hosts::landing::Landed;
use crate::Effects;
use runtime_watchers::deploy_verdict::HostBinding;
use runtime_watchers::world::Watched;

impl HostBinding for Effects {
    fn pr_snapshot(&self, input: &str) -> Result<String, String> {
        Watched(&self.world).pr_snapshot(&self.forge, &Landed, input)
    }

    fn operator_note(&self, input: &str) -> Result<String, String> {
        runtime_watchers::deploy_verdict::operator_note(self.mail.as_deref(), input)
    }
}
