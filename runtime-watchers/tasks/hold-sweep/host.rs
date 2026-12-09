use crate::Effects;
use runtime_watchers::hold_sweep::HostBinding;

impl HostBinding for Effects {
    fn hold_sweep_observe(&self, input: &str) -> Result<String, String> {
        self.standing().hold_sweep_observe(input)
    }

    fn hold_sweep_record(&self, input: &str) -> Result<String, String> {
        self.standing().hold_sweep_record(input)
    }
}
