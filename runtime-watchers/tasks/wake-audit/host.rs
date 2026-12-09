use crate::Effects;
use runtime_watchers::wake_audit::HostBinding;
use runtime_watchers::world::Watched;

impl HostBinding for Effects {
    fn task_reads_undeclared(&self) -> Result<String, String> {
        Watched(&self.world).task_reads_undeclared(crate::groups::all())
    }
}
