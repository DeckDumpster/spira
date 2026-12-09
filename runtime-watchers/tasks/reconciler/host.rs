use crate::Effects;
use runtime_watchers::reconciler::HostBinding;

impl HostBinding for Effects {
    fn reconciler_rows_pass(&self, input: &str) -> Result<String, String> {
        self.standing().reconciler_rows_pass(input)
    }
}
