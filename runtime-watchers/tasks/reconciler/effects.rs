use crate::effects::Standing;

impl Standing<'_> {
    /// One pass of the row engine, as a serialised `PassOut`.
    pub fn reconciler_rows_pass(&self, input: &str) -> Result<String, String> {
        let host = self.row_host.as_ref().ok_or("no row engine configured")?;
        let input: crate::row_host::PassIn =
            serde_json::from_str(input).map_err(|e| e.to_string())?;
        serde_json::to_string(&host.pass(&input)?).map_err(|e| e.to_string())
    }
}
