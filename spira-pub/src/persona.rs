//! The retained `persona/<rune>/pass` value: the latest thing said about a persona's pass.
//! A session's closing verb says it finished; the watchtower says an ops sweep is wanted, or that
//! the host is nominal and none is.

use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::{Class, PubError, Publisher};

pub const GROOM: &str = "groom";
pub const MIMIR: &str = "mimir";
pub const OPS: &str = "ops";

pub const GROOM_TOPIC: &str = "persona/groom/pass";
pub const MIMIR_TOPIC: &str = "persona/mimir/pass";
pub const OPS_TOPIC: &str = "persona/ops/pass";

/// The longest a say waits for the broker to take it.
pub const FLUSH: Duration = Duration::from_secs(1);

pub fn topic(rune: &str) -> String {
    format!("persona/{rune}/pass")
}

/// The rune a persona's pass is said under: the groomer's is `groom`.
pub fn rune_of(persona: &str) -> Option<&'static str> {
    match persona {
        "groomer" => Some(GROOM),
        "mimir" => Some(MIMIR),
        "ops" => Some(OPS),
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "lowercase")]
pub enum Pass {
    Finished { at: u64, session: String },
    Wanted { at: u64, prompt: String },
    Nominal { at: u64 },
}

pub fn parse(payload: &str) -> Option<Pass> {
    serde_json::from_str(payload).ok()
}

/// Says `pass` on `rune`'s topic, returning once the broker has taken it.
pub fn say(publisher: &Publisher, rune: &str, pass: &Pass) -> Result<(), PubError> {
    let value = serde_json::to_value(pass).map_err(|e| PubError::Config(e.to_string()))?;
    publisher.publish(Class::State, &topic(rune), &value)?;
    publisher.flush(FLUSH)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(to5eh90)]
    #[test]
    fn each_persona_with_a_pass_has_the_topic_its_constant_names() {
        for (persona, named) in [
            ("groomer", GROOM_TOPIC),
            ("mimir", MIMIR_TOPIC),
            ("ops", OPS_TOPIC),
        ] {
            assert_eq!(rune_of(persona).map(topic).as_deref(), Some(named));
        }
        assert_eq!(rune_of("builder"), None);
    }
}
