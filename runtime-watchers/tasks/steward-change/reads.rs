use crate::world::Watched;

impl Watched<'_> {
    pub fn steward_change_act(&self, input: &str) -> Result<String, String> {
        use crate::steward_change::{act, count_landed, Action, Looking, NAME};
        let action: Action =
            serde_json::from_str(input).map_err(|e| format!("steward-change input: {e}"))?;
        let sink =
            spira_otel::metrics::MetricsSink::for_component(self.metrics_endpoint.as_deref(), NAME);
        let client = spira_store::lc_call::LcClient::socket(&self.lc_socket);
        let now_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);
        let at = Looking {
            lc: &client,
            run: &self.run_dir,
            repo_of: &bead::steward::checkout_of,
            git: &super::observe::git,
            allowed_secs: spira_config::process::cfg_parse("SPIRA_STEWARD_DEADLINE_SECS")?,
            now_secs,
        };
        act(&action, &at, &|product, captures| {
            count_landed(&sink, product, captures)
        })
    }
}
