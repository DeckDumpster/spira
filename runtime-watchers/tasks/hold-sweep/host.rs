use crate::Effects;
use runtime_watchers::hold_sweep::HostBinding;

impl HostBinding for Effects {
    fn hold_sweep_observe(&self) -> Result<String, String> {
        self.standing().hold_sweep_observe()
    }

    fn hold_sweep_start(&self, input: &str) -> Result<String, String> {
        self.standing().hold_sweep_start(input)
    }

    fn hold_sweep_case(&self, input: &str) -> Result<String, String> {
        self.standing().hold_sweep_case(input)
    }

    fn hold_sweep_file(&self, input: &str) -> Result<String, String> {
        self.standing().hold_sweep_file(input)
    }

    fn hold_sweep_record(&self, input: &str) -> Result<String, String> {
        self.standing().hold_sweep_record(input)
    }
}
