//! How a publisher reaches the broker: the one place a publisher is made, so what a test hands
//! the composition is what every component publishes through.

use std::sync::Arc;

use spira_pub::{PubError, Publisher};

type Dialer = Arc<dyn Fn(&str) -> Result<Publisher, PubError> + Send + Sync>;

#[derive(Clone)]
pub struct Dial(Dialer);

impl std::fmt::Debug for Dial {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Dial")
    }
}

impl Dial {
    pub fn new(dial: impl Fn(&str) -> Result<Publisher, PubError> + Send + Sync + 'static) -> Dial {
        Dial(Arc::new(dial))
    }

    /// The broker the process's configuration names.
    pub fn configured() -> Dial {
        Dial::new(Publisher::new)
    }

    pub fn publisher(&self, name: &str) -> Result<Publisher, PubError> {
        (self.0)(name)
    }
}

impl Dial {
    /// A stop a task lifted, on its `stop/` topic. The file is already changed and stays the
    /// truth, so a publish that fails is only logged.
    pub fn say_stop(&self, (topic, value): (String, Option<serde_json::Value>)) {
        let said = self
            .publisher("spira-runtime-stops")
            .and_then(|p| spira_pub::report::retain_on(&p, &topic, value.as_ref()));
        if let Err(e) = said {
            eprintln!("spira-runtime: {topic} not delivered: {e}");
        }
    }
}

impl Default for Dial {
    fn default() -> Dial {
        Dial::configured()
    }
}
