use crate::Effects;
use runtime_watchers::margin_comments::{reads, HostBinding};

impl HostBinding for Effects {
    fn margin_deliver(&self, input: &str) -> Result<String, String> {
        self.margin(reads::COMMENT, input)
    }

    fn margin_publish(&self, input: &str) -> Result<String, String> {
        self.margin(reads::UNSEAL, input)
    }
}

impl Effects {
    fn margin(&self, read: &str, input: &str) -> Result<String, String> {
        let ask = |effect: &str, input: &str| {
            let spec =
                runtime::EffectSpec::keyed(effect, effect, input, reads::PROGRAM_DEADLINE_MS);
            runtime_host::programs::ask(self.programs.as_deref(), &spec)
        };
        reads::run(&ask, &|t, v| self.say_review(t, v), read, input)
    }

    fn say_review(&self, topic: &str, value: &serde_json::Value) -> Result<(), String> {
        runtime_watchers::margin_comments::review_topics::say(
            &|n| self.dial.publisher(n),
            topic,
            value,
        )
    }
}
