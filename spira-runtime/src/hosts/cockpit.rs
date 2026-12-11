use runtime::EffectSpec;

use crate::Effects;

impl Effects {
    /// Tells the cockpit's probes that the effect `spec`, which answered `answer`, moved a unit:
    /// a unit verb by the unit it was handed, any other effect of the unit class by the unit
    /// handle its answer is.
    pub(crate) fn unit_moved(&self, spec: &EffectSpec, answer: &str) {
        use cockpit_collect::probes::inputs;
        use runtime::host::EffectRunner;
        if runtime::units::EFFECTS.contains(&spec.name.as_str()) {
            inputs::unit_effect(&spec.name, &spec.input);
        } else if self.class(spec) == runtime::pools::EffectClass::Unit {
            match serde_json::from_str::<runtime::units::UnitHandle>(answer) {
                Ok(h) if runtime::units::is_dwarf_unit(&h.name) => {
                    inputs::dwarf_started(cockpit_collect::io::now())
                }
                _ => inputs::units_moved(),
            }
        }
    }
}
