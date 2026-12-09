use std::path::Path;
use task_kernel::world::lc_call;
use crate::world::Watched;

/// `answer` with `activating` set from the release component's activation record. An answer that
/// is no snapshot, or holds no error, is passed on as it is.
fn beside_activation(answer: String, run_dir: &Path) -> Result<String, String> {
    use crate::writer_grants::Snapshot;
    let Some(mut snap) = serde_json::from_str::<Snapshot>(&answer)
        .ok()
        .filter(|s| s.error.is_some())
    else {
        return Ok(answer);
    };
    snap.activating = release::waiting::query(&run_dir.join("release"))?.is_some();
    serde_json::to_string(&snap).map_err(|e| e.to_string())
}

impl Watched<'_> {
    /// lc-serve's kept verdict on the content writer's grants, as the `writer-grants` verb answers it,
    /// and whether an activation is under way when it holds an error.
    pub fn writer_grants_snapshot(&self) -> Result<String, String> {
        let answer = lc_call(&self.lc_socket, &["writer-grants"]).map_err(|e| e.to_string())?;
        beside_activation(answer, &self.run_dir)
    }
}
