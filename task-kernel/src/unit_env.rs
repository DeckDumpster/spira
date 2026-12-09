//! The environment a transient unit leg is started with: it inherits none of the runtime's.

/// The base environment every leg unit needs, as sentinel-call gives a dwarf: the release, a
/// PATH onto it, HOME and the one config spec. A transient unit inherits none of the
/// runtime's environment, so without `SPIRA_TOML` round-vm refuses at once (exit 2) and the
/// round is abandoned before it runs. A variable the leg already set is kept.
pub fn leg_env(
    vars: Vec<(String, String)>,
    release: &str,
    home: &str,
    toml: &str,
    runtime_path: &str,
) -> Vec<(String, String)> {
    let tail = if runtime_path.is_empty() {
        system_paths::SYSTEM_PATH
    } else {
        runtime_path
    };
    let base = [
        ("SPIRA_RELEASE", release.to_string()),
        ("PATH", format!("{release}/bin:{release}/spira:{tail}")),
        ("HOME", home.to_string()),
        ("SPIRA_TOML", toml.to_string()),
    ];
    let base: Vec<(String, String)> = base.into_iter().map(|(k, v)| (k.to_string(), v)).collect();
    with_defaults(vars, &base)
}

pub fn with_defaults(
    mut vars: Vec<(String, String)>,
    base: &[(String, String)],
) -> Vec<(String, String)> {
    for (k, v) in base {
        if !vars.iter().any(|(have, _)| have == k) {
            vars.push((k.clone(), v.clone()));
        }
    }
    vars
}

pub fn base_env(vars: Vec<(String, String)>, toml: &str) -> Vec<(String, String)> {
    let release = std::env::var(spira_config::RELEASE_ENV).unwrap_or_default();
    let home = std::env::var("HOME").unwrap_or_default();
    let path = std::env::var("PATH").unwrap_or_default();
    leg_env(vars, &release, &home, toml, &path)
}
