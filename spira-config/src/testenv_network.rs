//! The network profile of the fixture containers Testenv starts, from `SPIRA_TESTENV_NETWORK`.

pub const NETWORK_KEY: &str = "SPIRA_TESTENV_NETWORK";
/// The engine's `--network` argument under [`Network::Offline`]: loopback and nothing else.
pub const OFFLINE_NETWORK: &str = "none";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Network {
    Default,
    Offline,
}

impl Network {
    pub fn name(self) -> &'static str {
        match self {
            Network::Default => "default",
            Network::Offline => "offline",
        }
    }

    pub fn parse(value: &str) -> Result<Network, String> {
        match value.trim() {
            "default" => Ok(Network::Default),
            "offline" => Ok(Network::Offline),
            other => Err(format!(
                "{NETWORK_KEY} = {other:?} is not a fixture network profile: use default or offline"
            )),
        }
    }

    /// What a warm spare booted under this profile is recorded as, so one booted under
    /// another is never claimed.
    pub fn spare_tag(self, image_tag: &str) -> String {
        match self {
            Network::Default => image_tag.to_string(),
            Network::Offline => format!("{image_tag}+offline"),
        }
    }

    /// The profile the config file declares for this process.
    pub fn declared() -> Result<Network, String> {
        Network::parse(&crate::process::cfg(NETWORK_KEY)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use spira_test_id::test_id;

    #[test_id(tnn1tem)]
    #[test]
    fn a_value_other_than_default_or_offline_is_refused_naming_the_key() {
        for p in [Network::Default, Network::Offline] {
            assert_eq!(Network::parse(p.name()), Ok(p));
        }
        for bad in ["", "none", "bridge", "Offline"] {
            let e = Network::parse(bad).unwrap_err();
            assert!(e.contains(NETWORK_KEY), "{bad:?}: {e}");
        }
    }
}
