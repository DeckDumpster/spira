use crate::hosts::landing::Landed;
use crate::Effects;
use runtime_watchers::publish_backlog::HostBinding;
use runtime_watchers::world::Watched;

impl HostBinding for Effects {
    fn publish_backlog_snapshot(&self) -> Result<String, String> {
        Watched(&self.world).publish_backlog_snapshot(&Landed, &self.refs)
    }
}
