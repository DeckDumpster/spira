use crate::Effects;

impl tasks_alert::watch_ci_spill::Needs for Effects {
    fn repo_map(&self) -> &std::path::Path {
        &self.world.repo_map
    }

    fn home_repo(&self) -> &str {
        &self.world.home_repo
    }
}
