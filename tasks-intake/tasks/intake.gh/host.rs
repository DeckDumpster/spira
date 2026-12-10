use crate::Effects;

impl tasks_intake::intake_gh::Needs for Effects {
    fn issue_connect(&self) {
        Effects::issue_connect(self)
    }

    fn issue_publish(&self, input: &str) -> Result<String, String> {
        Effects::issue_publish(self, input)
    }
}
