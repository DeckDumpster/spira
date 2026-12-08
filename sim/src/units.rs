//! The simulator's unit manager seam.

use std::sync::Arc;

use crate::doubles::Doubles;
use runtime::units::{ScriptedUnits, EFFECTS};

/// `doubles` answering every unit effect (`unit.start`, `unit.stop`, ...) from `units`.
pub fn with_units(mut doubles: Doubles, units: Arc<ScriptedUnits>) -> Doubles {
    for name in EFFECTS {
        let u = units.clone();
        doubles = doubles.double(name, move |input| runtime::units::effect(&*u, name, input));
    }
    doubles
}

#[cfg(test)]
mod unit_double_tests {
    use super::*;
    use runtime::host::EffectRunner;
    use runtime::ports::VirtualClock;
    use runtime::units::{Exit, UnitCompletions, UnitFacts, UnitHandle, UnitState};
    use runtime::EffectSpec;

    #[test_id(t5xnr43)]
    #[test]
    fn unit_effects_reach_the_scripted_units_by_name() {
        let clock = VirtualClock::new(0);
        let units = Arc::new(ScriptedUnits::new(Arc::new(clock.clone())));
        units.script("sweep", 5_000, Exit::Code(0));
        let d = with_units(Doubles::default(), units.clone());
        let spec = r#"{"task":"sweep","key":"k1","argv":["sweep"],"env":[],"cwd":null}"#;
        let h = d
            .run(
                "e1",
                &EffectSpec::keyed("unit.start", "unit.start", spec, 1_000),
            )
            .unwrap();
        assert_eq!(
            serde_json::from_str::<UnitHandle>(&h).unwrap(),
            UnitHandle::of("sweep", "k1").unwrap()
        );
        let f = d
            .run(
                "e2",
                &EffectSpec::keyed("unit.facts", "unit.facts", h.clone(), 1_000),
            )
            .unwrap();
        assert_eq!(
            serde_json::from_str::<UnitFacts>(&f).unwrap().state,
            UnitState::Active
        );
        clock.advance(5_000);
        assert_eq!(units.ran().unwrap().len(), 1);
        assert_eq!(d.asked(), vec!["unit.start", "unit.facts"]);
    }
}
