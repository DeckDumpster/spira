use crate::Effects;

impl tasks_batcher::Host for Effects {
    fn refs(&self) -> &spira_pub::refs::RefBus {
        &self.refs
    }
}
