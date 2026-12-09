use crate::Effects;
use runtime_watchers::supersede_duty::HostBinding;
use runtime_watchers::world::Watched;

impl HostBinding for Effects {
    fn supersede_snapshot(&self, known: &str) -> Result<String, String> {
        Watched(&self.world).supersede_snapshot(known)
    }

    fn supersede_act(&self, input: &str) -> Result<String, String> {
        Watched(&self.world).supersede_act(input)
    }
}
