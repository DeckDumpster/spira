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
