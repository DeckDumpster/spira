use crate::world::Watched;

impl Watched<'_> {
    /// Whether the release component records an activation under way, as `true` or `false`.
    pub fn writer_grants_activating(&self) -> Result<String, String> {
        let waiting = release::waiting::query(&self.run_dir.join("release"))?;
        Ok(waiting.is_some().to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use task_kernel::world::World;

    #[test_id(tk3mtyi)]
    #[test]
    fn an_activation_under_way_is_answered_true_and_none_false() {
        let dir = testkit::TempDir::new("writer-grants-activating");
        let state = dir.path().join("release");
        std::fs::create_dir_all(&state).unwrap();
        let world = World {
            run_dir: dir.path().to_path_buf(),
            ..Default::default()
        };
        assert_eq!(Watched(&world).writer_grants_activating(), Ok("false".into()));
        let held = release::waiting::begin(&state, "abc", &[]).expect("the record is taken");
        assert_eq!(Watched(&world).writer_grants_activating(), Ok("true".into()));
        drop(held);
        assert_eq!(Watched(&world).writer_grants_activating(), Ok("false".into()));
    }
}
