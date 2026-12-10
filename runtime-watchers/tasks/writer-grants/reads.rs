use crate::world::Watched;

impl Watched<'_> {
    /// Whether the release component records an activation under way, as `true` or `false`.
    pub fn writer_grants_activating(&self) -> Result<String, String> {
        let waiting = release::waiting::query(&self.run_dir.join("release"))?;
        Ok(waiting.is_some().to_string())
    }
}
