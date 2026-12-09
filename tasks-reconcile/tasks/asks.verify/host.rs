use crate::Effects;

impl tasks_reconcile::asks_verify::Needs for Effects {
    fn ask_label(&self) -> &str {
        &self.world.ask_label
    }
}
