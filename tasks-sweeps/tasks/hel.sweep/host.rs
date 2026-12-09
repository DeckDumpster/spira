use crate::Effects;

impl tasks_sweeps::hel_sweep::Needs for Effects {
    fn refs(&self) -> &spira_pub::refs::RefBus {
        &self.refs
    }

    fn units(&self) -> Option<&dyn runtime::units::Units> {
        self.units.as_deref()
    }
}
