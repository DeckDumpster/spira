//! `forge-hook.funnel-returned`: the one request the scheduler runs for a decider because it acts
//! on the scheduler itself, telling the listener's catch-up source Funnel is reachable again.

use crate::Effects;

impl Effects {
    pub(crate) fn funnel_returned(&self) -> Result<String, String> {
        let handles = self
            .forge_catchup
            .as_ref()
            .ok_or("no forge.changed source is running here")?;
        handles.funnel_returned();
        Ok("forge.changed told Funnel returned".into())
    }
}

#[cfg(test)]
mod tests {
    use runtime::host::EffectRunner;
    use runtime::EffectSpec;
    use runtime_host::sources::forge_catchup::Handles;

    use crate::Effects;

    fn ask(effects: &Effects) -> Result<String, String> {
        let spec = EffectSpec::keyed(deciders::forge_hook::FUNNEL_RETURNED, "k", "", 1_000);
        effects.run("k", &spec)
    }

    #[test_id(ti7jzyp)]
    #[test]
    fn the_scheduler_tells_the_running_catch_up_source_and_fails_naming_it_when_none_runs() {
        let running = Effects {
            forge_catchup: Some(Handles::default()),
            ..Effects::default()
        };
        assert_eq!(
            ask(&running),
            Ok("forge.changed told Funnel returned".into())
        );
        let none = ask(&Effects::default()).unwrap_err();
        assert!(none.contains("forge.changed source"), "{none}");
    }
}
