use crate::Effects;
use runtime_host::sources::margin_changed::record_done;
use runtime_watchers::margin_comments::HostBinding;
use runtime_watchers::world::Watched;

impl HostBinding for Effects {
    fn margin_deliver(&self, input: &str) -> Result<String, String> {
        Watched(&self.world).margin_deliver(&|t, v| self.say_review(t, v), &record_done, input)
    }

    fn margin_publish(&self, input: &str) -> Result<String, String> {
        Watched(&self.world).margin_publish(&|t, v| self.say_review(t, v), &record_done, input)
    }
}

impl Effects {
    fn say_review(&self, topic: &str, value: &serde_json::Value) -> Result<(), String> {
        runtime_watchers::margin_comments::review_topics::say(
            &|n| self.dial.publisher(n),
            topic,
            value,
        )
    }
}
