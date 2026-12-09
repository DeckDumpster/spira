use crate::world::Watched;

impl Watched<'_> {
    fn steward_change<T>(
        &self,
        run: impl FnOnce(&crate::steward_change::Looking) -> Result<T, String>,
    ) -> Result<T, String> {
        let client = spira_store::lc_call::LcClient::socket(&self.lc_socket);
        run(&crate::steward_change::Looking {
            lc: &client,
            run: &self.run_dir,
            repo_of: &bead::steward::checkout_of,
            allowed_secs: spira_config::process::cfg_parse("SPIRA_STEWARD_DEADLINE_SECS")?,
            now_secs: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs() as i64),
        })
    }

    pub fn steward_change_observe(
        &self,
        asked: &crate::steward_change::Asked,
    ) -> Result<String, String> {
        self.steward_change(|at| crate::steward_change::observe(asked, at))
    }

    pub fn steward_change_act(&self, input: &str) -> Result<String, String> {
        use crate::steward_change::{act, count_landed, Action, NAME};
        let action: Action =
            serde_json::from_str(input).map_err(|e| format!("steward-change input: {e}"))?;
        let sink =
            spira_otel::metrics::MetricsSink::for_component(self.metrics_endpoint.as_deref(), NAME);
        self.steward_change(|at| {
            act(&action, at, &|product, captures| {
                count_landed(&sink, product, captures)
            })
        })
    }
}
