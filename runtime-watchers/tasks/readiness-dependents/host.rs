use crate::Effects;
use runtime_watchers::readiness_dependents::HostBinding;
use runtime_watchers::world::Watched;

impl HostBinding for Effects {
    fn readiness_look(&self, input: &str) -> Result<String, String> {
        Watched(&self.world).readiness_look(input)
    }

    fn readiness_dependents(&self, input: &str) -> Result<String, String> {
        Watched(&self.world).readiness_dependents(input)
    }
}
