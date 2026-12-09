use crate::Effects;
use runtime_watchers::cr_cadence::HostBinding;
use runtime_watchers::world::Watched;

impl HostBinding for Effects {
    fn cr_cadence_snapshot(&self, input: &str) -> Result<String, String> {
        Watched(&self.world).cr_cadence_snapshot(input)
    }

    fn cr_open(&self) -> Result<String, String> {
        Watched(&self.world).cr_open()
    }
}
