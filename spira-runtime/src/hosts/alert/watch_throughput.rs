use crate::Effects;

impl tasks_alert::watch_throughput::Needs for Effects {
    fn throughput_snapshot(&self, input: &str) -> Result<String, String> {
        self.alerted.throughput_snapshot(input)
    }

    fn clear_round_records(&self, input: &str) -> Result<String, String> {
        self.alerted.clear_round_records(input)
    }
}
