use crate::Effects;

impl tasks_landing::publish::Needs for Effects {
    fn publish_kept(&self) -> &tasks_landing::publish::edge::Kept {
        &self.publish_kept
    }
}
