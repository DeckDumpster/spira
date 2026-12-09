use crate::Effects;
use runtime_watchers::world::Watched;
use runtime_watchers::writer_grants::HostBinding;

impl HostBinding for Effects {
    fn writer_grants_snapshot(&self) -> Result<String, String> {
        Watched(&self.world).writer_grants_snapshot()
    }
}
