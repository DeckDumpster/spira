use crate::Effects;

impl tasks_sentinel::sentinel_pass::Needs for Effects {
    fn tower(&self) -> &sentinel::tower::Carry {
        &self.tower
    }
}
