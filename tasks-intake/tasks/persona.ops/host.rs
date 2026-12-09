use crate::Effects;

impl tasks_intake::persona_ops::Needs for Effects {
    fn units(&self) -> Option<&dyn runtime::units::Units> {
        self.units.as_deref()
    }
}
