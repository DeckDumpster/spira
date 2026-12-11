//! `writer-grants.observe`: whether the release component records an activation under way.

use std::path::Path;

/// `true` while an activation is under way and `false` otherwise.
pub fn activating(run_dir: &Path) -> Result<String, String> {
    let waiting = release::waiting::query(&run_dir.join("release"))?;
    Ok(waiting.is_some().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tj7rj7j)]
    #[test]
    fn an_activation_under_way_is_answered_true_and_none_false() {
        let dir = testkit::TempDir::new("writer-grants-activating");
        let state = dir.path().join("release");
        std::fs::create_dir_all(&state).unwrap();
        assert_eq!(activating(dir.path()), Ok("false".into()));
        let held = release::waiting::begin(&state, "abc", &[]).expect("the record is taken");
        assert_eq!(activating(dir.path()), Ok("true".into()));
        drop(held);
        assert_eq!(activating(dir.path()), Ok("false".into()));
    }

    #[test_id(tll5xpf)]
    #[test]
    fn the_record_the_decider_watches_is_the_file_the_release_component_takes() {
        let dir = testkit::TempDir::new("writer-grants-record");
        let state = dir.path().join("release");
        std::fs::create_dir_all(&state).unwrap();
        let _held = release::waiting::begin(&state, "abc", &[]).expect("the record is taken");
        assert!(dir
            .path()
            .join(deciders::writer_grants::ACTIVATING_RECORD)
            .is_file());
    }
}
