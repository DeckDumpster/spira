use crate::Effects;

impl tasks_intake::duties::Needs for Effects {
    fn home_repo_root(&self) -> Result<String, String> {
        tasks_alert::watch_transitions::repo_root(&self.world.repo_map, &self.world.home_repo)
    }

    fn git_read(dir: &std::path::Path, args: &[&str]) -> Result<Vec<u8>, String> {
        runtime_watchers::wiki_git::git_ok(dir, args)
    }
}
