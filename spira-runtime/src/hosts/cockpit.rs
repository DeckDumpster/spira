use runtime::EffectSpec;

use crate::Effects;

impl Effects {
    /// Tells the cockpit's probes that the effect `spec` moved a unit:
    /// a unit verb by the unit it was handed, any other effect of the unit class by its class.
    pub(crate) fn unit_moved(&self, spec: &EffectSpec) {
        use cockpit_collect::probes::inputs;
        use runtime::host::EffectRunner;
        if runtime::units::EFFECTS.contains(&spec.name.as_str()) {
            inputs::unit_effect(&spec.name);
        } else if self.class(spec) == runtime::pools::EffectClass::Unit {
            inputs::units_moved();
        }
    }
}
