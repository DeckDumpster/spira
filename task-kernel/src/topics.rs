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
    filters_in(t.topics, registry_for(t).as_ref())
}

fn registry_for<S, E>(t: &Task<S, E>) -> Option<spira_config::repos::Registry> {
    t.topics
        .iter()
        .any(|f| [LAND_REF_TOPICS, PUBLISH_REF_TOPICS].contains(f))
        .then(registry)
        .flatten()
}

/// What row `t` subscribes to: its topics, and the end of each unit it declares.
pub fn topics_for<S, E>(t: &Task<S, E>, s: &S) -> Vec<String> {
    topics_in(t, s, registry_for(t).as_ref())
}

/// [`topics_for`] over the registry `reg`.
pub(crate) fn topics_in<S, E>(
    t: &Task<S, E>,
    s: &S,
    reg: Option<&spira_config::repos::Registry>,
) -> Vec<String> {
    let units = (t.units)(s);
    filters_in(t.topics, reg)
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

thread_local! {
    static SCOPED: std::cell::RefCell<Option<spira_config::repos::Registry>> = const { std::cell::RefCell::new(None) };
}

/// While the returned guard lives, this thread's [`registry`] is `reg`, and nothing reads the
/// process's configuration for it. A simulated world holds one for its whole run.
pub fn scoped_registry(reg: spira_config::repos::Registry) -> RegistryScope {
    RegistryScope(SCOPED.with(|s| s.borrow_mut().replace(reg)))
}

/// The registry [`scoped_registry`] put in force, until it drops.
pub struct RegistryScope(Option<spira_config::repos::Registry>);

impl Drop for RegistryScope {
    fn drop(&mut self) {
        SCOPED.with(|s| *s.borrow_mut() = self.0.take());
    }
}

pub fn registry() -> Option<spira_config::repos::Registry> {
    if let Some(scoped) = SCOPED.with(|s| s.borrow().clone()) {
        return Some(scoped);
    }
    let home = spira_config::resolve::locate_home_for_process().ok()?;
    Some(spira_config::repos::Registry::from_env(
        std::env::vars().collect(),
        &home,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture::Pins;
    use crate::row_fixture::row;

    #[test_id(t5xtr3n)]
    #[test]
    fn a_ref_named_outside_refs_is_heard_as_a_branch_and_as_a_remote_tracking_ref() {
        assert_eq!(
            ref_topics("r", "origin/main"),
            [
                spira_pub::refs::topic("r", "refs/heads/origin/main"),
                spira_pub::refs::topic("r", "refs/remotes/origin/main"),
            ]
        );
        assert_eq!(
            ref_topics("r", "refs/heads/main"),
            [spira_pub::refs::topic("r", "refs/heads/main")]
        );
    }

    #[test_id(tw321mf)]
    #[test]
    fn a_declared_topic_that_is_no_registry_shorthand_is_subscribed_as_written() {
        assert_eq!(
            filters_in(&["a/b", ALL_REF_TOPICS, SPIRA_BRANCH_TOPICS], None),
            ["a/b", ALL_REF_TOPICS, SPIRA_BRANCH_TOPICS]
        );
    }

    #[test_id(tqapllu)]
    #[test]
    fn a_registry_shorthand_with_no_registry_subscribes_to_nothing() {
        assert!(filters_in(&[LAND_REF_TOPICS, PUBLISH_REF_TOPICS], None).is_empty());
        assert_eq!(filters_in(&[LAND_REF_TOPICS, "keep"], None), ["keep"]);
    }

    #[test_id(t0kkao5)]
    #[test]
    fn a_row_hears_its_topics_and_the_end_of_each_unit_it_declares() {
        let mut t = row(runtime::Plane::Work, &[]);
        t.topics = HEARS_WORLD_AND_STOPS;
        let heard = topics_for(&t, &Pins::of(&[]));
        assert_eq!(heard[..2], [HEARS_WORLD[0], HEARS_STOPS[0]]);
        assert_eq!(heard[2], spira_pub::units::filter("u"));
        assert_eq!(heard.len(), 3);
        assert_eq!(topic_filters(&t), [HEARS_WORLD[0], HEARS_STOPS[0]]);
    }

    #[test_id(tdb0azk)]
    #[test]
    fn a_scoped_registry_is_the_one_a_row_sees_until_its_guard_drops_and_nothing_is_read_from_the_process(
    ) {
        let _env = testkit::env(&[
            ("SPIRA_TOML", None),
            ("SPIRA_HOME", None),
            ("SPIRA_RELEASE", None),
        ]);
        let env = [("SPIRA_HOME_REPO".to_string(), "alpha".to_string())].into();
        let reg = spira_config::repos::Registry::new(
            Some("alpha|sim/alpha|queue.local\nbeta|sim/beta|queue.forge\n"),
            &env,
            std::path::Path::new("sim/home"),
        );
        assert_eq!(registry().map(|r| r.all()), None);
        {
            let _scope = scoped_registry(reg);
            assert_eq!(
                registry().map(|r| r.all()),
                Some(vec!["alpha".to_string(), "beta".to_string()])
            );
            assert_eq!(
                crate::dirs::repo_dirs(|r| std::path::PathBuf::from(r)),
                [std::path::PathBuf::from("alpha"), "beta".into()]
            );
        }
        assert_eq!(registry().map(|r| r.all()), None);
    }

    #[test_id(t240962)]
    #[test]
    fn the_world_and_stop_topics_are_the_two_the_combined_list_names() {
        assert_eq!(HEARS_WORLD_AND_STOPS, [HEARS_WORLD[0], HEARS_STOPS[0]]);
    }
}
