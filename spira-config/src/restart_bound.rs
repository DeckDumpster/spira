//! How long a restarted unit may take to answer again: the release judges each restart against
//! it, and a store call waits that long for the content store.

use std::collections::BTreeMap;

pub const BOUND_KEY: &str = "SPIRA_RESTART_DOWNTIME_BOUND_S";
pub const UNIT_BOUNDS_KEY: &str = "SPIRA_RESTART_DOWNTIME_UNIT_BOUNDS_S";

/// The unit that serves the content store, named as the release names it when it restarts it.
pub const STORE_UNIT: &str = "dolt-beads.service";

#[derive(Debug, PartialEq)]
pub struct Bounds {
    default_s: f64,
    per_unit: BTreeMap<String, f64>,
}

impl Bounds {
    /// `per_unit` is `unit=seconds` pairs separated by commas; a unit it omits takes `default_s`.
    pub fn parse(default_s: &str, per_unit: &str) -> Result<Bounds, String> {
        let secs = |what: &str, v: &str| {
            v.trim()
                .parse::<f64>()
                .ok()
                .filter(|s| s.is_finite() && *s > 0.0)
                .ok_or_else(|| format!("{what} must be a positive number of seconds, got {v:?}"))
        };
        let mut map = BTreeMap::new();
        for pair in per_unit.split(',').map(str::trim).filter(|p| !p.is_empty()) {
            let (unit, v) = pair
                .split_once('=')
                .ok_or_else(|| format!("{UNIT_BOUNDS_KEY}: {pair:?} is not unit=seconds"))?;
            map.insert(
                unit.trim().to_string(),
                secs(&format!("{UNIT_BOUNDS_KEY} for {}", unit.trim()), v)?,
            );
        }
        Ok(Bounds {
            default_s: secs(BOUND_KEY, default_s)?,
            per_unit: map,
        })
    }

    /// Both keys through `get`; one `get` cannot give is refused by name.
    pub fn read(get: impl Fn(&str) -> Result<String, String>) -> Result<Bounds, String> {
        let value = |key: &str| get(key).map_err(|e| format!("{key}: {e}"));
        Bounds::parse(&value(BOUND_KEY)?, &value(UNIT_BOUNDS_KEY)?)
    }

    pub fn of(&self, unit: &str) -> f64 {
        self.per_unit.get(unit).copied().unwrap_or(self.default_s)
    }

    /// How long the content store may take to answer again after a restart.
    pub fn store(&self) -> std::time::Duration {
        std::time::Duration::from_secs_f64(self.of(STORE_UNIT))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tbn5k3x)]
    #[test]
    fn a_unit_the_per_unit_key_omits_takes_the_default_and_one_it_names_takes_its_own() {
        let b = Bounds::parse("60", "dolt-beads.service=20, a.service=7").unwrap();
        assert_eq!((b.of(STORE_UNIT), b.of("b.service")), (20.0, 60.0));
        assert_eq!(b.store(), std::time::Duration::from_secs(20));
        let b = Bounds::parse("60", "").unwrap();
        assert_eq!(b.store(), std::time::Duration::from_secs(60));
    }

    #[test_id(tq2w9ce)]
    #[test]
    fn a_key_that_cannot_be_read_is_refused_naming_it() {
        let got = Bounds::read(|k| {
            if k == UNIT_BOUNDS_KEY {
                Err("missing".into())
            } else {
                Ok("60".into())
            }
        });
        assert!(got.unwrap_err().contains(UNIT_BOUNDS_KEY));
        assert!(Bounds::parse("0", "").unwrap_err().contains(BOUND_KEY));
    }
}
