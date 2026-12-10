use crate::Effects;
use runtime_watchers::bead_sweep::HostBinding;
use runtime_watchers::world::Watched;

impl HostBinding for Effects {
    fn sweep_files(&self) -> Result<String, String> {
        Watched(&self.world).sweep_files()
    }

    fn sweep_repair(&self, input: &str) -> Result<String, String> {
        Watched(&self.world).sweep_repair(input)
    }
}
