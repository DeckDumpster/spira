use runtime::EffectSpec;

use crate::Effects;

impl tasks_cockpit::Host for Effects {
    fn units(&self) -> Option<std::sync::Arc<dyn runtime::units::Units>> {
        self.units.clone()
    }
}

impl Effects {
    /// One `unit.*` effect (`spec.name`) on the configured unit manager, through
    /// `runtime::units::effect`, so the host and the simulator answer it the same way.
    pub(crate) fn unit(&self, spec: &EffectSpec) -> Result<String, String> {
        let units = self.units.as_deref().ok_or("no unit manager configured")?;
        let done = runtime::units::effect(units, &spec.name, &spec.input)?;
        cockpit_collect::probes::inputs::unit_effect(&spec.name, &spec.input);
        Ok(done)
    }
}
