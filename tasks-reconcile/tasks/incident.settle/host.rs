use crate::Effects;

impl tasks_reconcile::incident_settle::Needs for Effects {
    fn unit_manager(&self) -> Option<std::sync::Arc<dyn runtime::units::Units>> {
        self.units.clone()
    }
}
