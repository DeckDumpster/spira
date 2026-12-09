use crate::Effects;

impl tasks_sentinel::sift::Needs for Effects {
    fn refs(&self) -> &spira_pub::refs::RefBus {
        &self.refs
    }
}
