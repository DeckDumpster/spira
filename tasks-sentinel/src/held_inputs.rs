use std::collections::BTreeMap;

use cockpit_collect::probes::inputs::Inputs;
use spira_config::git_refs;

/// The input key of `build`'s stats and refs, as a string a held answer is compared by.
pub fn stamp(build: impl FnOnce(&mut Inputs)) -> String {
    let mut inputs = Inputs::bare();
    build(&mut inputs);
    inputs.key(0).digest.to_string()
}

/// The registry for `env`, built again only when the map file, the config layers or `env` moved.
pub fn held_registry(
    run: &std::path::Path,
    who: &str,
    env: BTreeMap<String, String>,
    home: &std::path::Path,
) -> spira_config::repos::Registry {
    let key = stamp(|i| {
        i.value(&env);
        i.value(home);
        i.config();
        if let Some(map) = env
            .get("SPIRA_REPO_MAP")
            .cloned()
            .or_else(|| spira_config::process::cfg("SPIRA_REPO_MAP").ok())
        {
            i.file(std::path::Path::new(&map));
        }
    });
    git_refs::held(run, &format!("{who} registry"), &key, || {
        Ok(spira_config::repos::Registry::from_env(env.clone(), home))
    })
    .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tm5sxbs)]
    #[test]
    fn the_same_inputs_stamp_the_same_and_a_moved_input_stamps_differently() {
        let same = |v: u32| stamp(|i| i.value(v));
        assert_eq!(same(1), same(1));
        assert_ne!(same(1), same(2));
    }

    #[test_id(t5reezb)]
    #[test]
    fn the_stamp_depends_on_every_input_and_the_order_they_were_given_in() {
        let one = stamp(|i| i.value("a"));
        let two = stamp(|i| {
            i.value("a");
            i.value("b");
        });
        assert_ne!(one, two);
        let ab = stamp(|i| {
            i.value("a");
            i.value("b");
        });
        let ba = stamp(|i| {
            i.value("b");
            i.value("a");
        });
        assert_ne!(ab, ba);
    }
}
