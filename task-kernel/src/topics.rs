//! The topic filters a row subscribes to: the world's, the stops', and each repository's refs.

use crate::Task;

/// The topic of the world's halt and drain, for a row that decides from them.
pub const HEARS_WORLD: &[&str] = &[spira_pub::topics::WORLD_STATE];

/// The topics of the scoped stops, overload holds and capacity pauses.
pub const HEARS_STOPS: &[&str] = &[spira_pub::topics::STOPS];

pub const HEARS_WORLD_AND_STOPS: &[&str] =
    &[spira_pub::topics::WORLD_STATE, spira_pub::topics::STOPS];

/// A row topic standing for each registered repository's land ref: [`topic_filters`] spells it out.
pub const LAND_REF_TOPICS: &str = "ref/@land";

/// As [`LAND_REF_TOPICS`], for the remote-tracking ref each repository's landings are published to.
pub const PUBLISH_REF_TOPICS: &str = "ref/@publish";

/// Every `spira/` branch of any repository.
pub const SPIRA_BRANCH_TOPICS: &str = "ref/+/refs/heads/spira/#";

/// Every ref of any repository.
pub const ALL_REF_TOPICS: &str = "ref/#";

/// The MQTT filters row `t` subscribes to. The registry is read when the row is built, so a
/// repository added later is heard from the next restart.
pub fn topic_filters<S, E>(t: &Task<S, E>) -> Vec<String> {
    let reg = t
        .topics
        .iter()
        .any(|f| [LAND_REF_TOPICS, PUBLISH_REF_TOPICS].contains(f))
        .then(registry)
        .flatten();
    filters_in(t.topics, reg.as_ref())
}

/// What row `t` subscribes to: its topics, and the end of each unit it declares.
pub fn topics_for<S, E>(t: &Task<S, E>, s: &S) -> Vec<String> {
    let units = (t.units)(s);
    topic_filters(t)
        .into_iter()
        .chain(units.iter().map(|u| spira_pub::units::filter(u)))
        .collect()
}

pub fn filters_in(declared: &[&str], reg: Option<&spira_config::repos::Registry>) -> Vec<String> {
    let each =
        |refname: fn(&spira_config::repos::Registry, &str) -> Option<String>| -> Vec<String> {
            let Some(reg) = reg else { return vec![] };
            reg.all()
                .iter()
                .filter_map(|name| Some((name, refname(reg, name)?)))
                .flat_map(|(name, r)| ref_topics(name, &r))
                .collect::<Vec<_>>()
        };
    declared
        .iter()
        .flat_map(|f| match *f {
            LAND_REF_TOPICS => each(spira_config::repos::landref),
            PUBLISH_REF_TOPICS => each(publish_ref),
            other => vec![other.to_string()],
        })
        .collect()
}

/// A name outside `refs/` is a branch or a remote-tracking ref, so both topics are heard.
pub fn ref_topics(repo: &str, refname: &str) -> Vec<String> {
    let spellings = if refname.starts_with("refs/") {
        vec![refname.to_string()]
    } else {
        vec![
            format!("refs/heads/{refname}"),
            format!("refs/remotes/{refname}"),
        ]
    };
    spellings
        .iter()
        .map(|r| spira_pub::refs::topic(repo, r))
        .collect()
}

/// The remote-tracking ref a repository's landings are published to, as `remote/branch`.
pub fn publish_ref(reg: &spira_config::repos::Registry, name: &str) -> Option<String> {
    spira_config::repos::publish_forge(reg, name, &std::collections::BTreeMap::new())
        .map(|(remote, branch)| format!("{remote}/{branch}"))
}

pub fn registry() -> Option<spira_config::repos::Registry> {
    let home = spira_config::resolve::locate_home_for_process().ok()?;
    Some(spira_config::repos::Registry::from_env(
        std::env::vars().collect(),
        &home,
    ))
}
