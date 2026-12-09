use crate::Effects;

impl tasks_alert::Host for Effects {
    fn run_dir(&self) -> &std::path::Path {
        &self.world.run_dir
    }

    fn repo_map(&self) -> &std::path::Path {
        &self.world.repo_map
    }

    fn home_repo(&self) -> &str {
        &self.world.home_repo
    }

    fn metrics_endpoint(&self) -> Option<&str> {
        self.world.metrics_endpoint.as_deref()
    }

    fn units(&self) -> Option<&dyn runtime::units::Units> {
        self.units.as_deref()
    }

    fn concierge_mail(&self) -> Option<&mail::env::Env> {
        self.concierge_mail.as_deref()
    }

    fn base_mail(&self) -> Option<&mail::env::Env> {
        self.base_mail.as_deref()
    }

    fn watch_track(&self, input: &str) {
        Effects::watch_track(self, input)
    }

    fn ship_head(&self) -> Result<tasks_alert::watch_off_box::ShipHead, String> {
        self.alerted.ship_head()
    }

    fn throughput_snapshot(&self, input: &str) -> Result<String, String> {
        self.alerted.throughput_snapshot(input)
    }

    fn clear_round_records(&self, input: &str) -> Result<String, String> {
        self.alerted.clear_round_records(input)
    }

    fn transitions_snapshot(&self, input: &str) -> Result<String, String> {
        self.alerted.transitions_snapshot(input)
    }
}
