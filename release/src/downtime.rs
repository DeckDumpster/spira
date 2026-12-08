//! Each restarted unit's downtime at an activation or rollback, pushed as OTLP gauges beside
//! the bound it is judged against, so the Grafana panel and alert read both from the store.

use spira_otel::metrics::{MetricsSink, Series};
use std::collections::BTreeMap;
use std::time::{Duration, Instant, SystemTime};

pub const DOWNTIME: &str = "spira_release_restart_downtime_seconds";
pub const BOUND: &str = "spira_release_restart_bound_seconds";
pub const BOUND_KEY: &str = "SPIRA_RESTART_DOWNTIME_BOUND_S";
pub const UNIT_BOUNDS_KEY: &str = "SPIRA_RESTART_DOWNTIME_UNIT_BOUNDS_S";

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

    pub fn of(&self, unit: &str) -> f64 {
        self.per_unit.get(unit).copied().unwrap_or(self.default_s)
    }
}

/// Where downtime goes: the sink, and the bounds when the configuration resolved them.
pub struct Downtime {
    pub sink: MetricsSink,
    pub bounds: Option<Bounds>,
}

impl Downtime {
    pub fn resolve(sink: MetricsSink) -> Downtime {
        Downtime::resolve_with(sink, spira_config::process::cfg)
    }

    /// Without bounds the downtime is still pushed: the alert group pages a unit that has a
    /// downtime and no bound, so an unresolved key is never a silent unbounded unit.
    pub fn resolve_with(
        sink: MetricsSink,
        cfg: impl Fn(&str) -> Result<String, String>,
    ) -> Downtime {
        let bounds = (|| Bounds::parse(&cfg(BOUND_KEY)?, &cfg(UNIT_BOUNDS_KEY)?))();
        let bounds = bounds
            .map_err(|e| {
                eprintln!("release: WARN: restart downtime is pushed without its bound: {e}")
            })
            .ok();
        Downtime { sink, bounds }
    }

    fn series(&self, took: &BTreeMap<String, Duration>) -> Vec<Series> {
        let at = SystemTime::now();
        let one = |name: &str, unit: &str, value: f64| Series {
            name: name.into(),
            value,
            labels: vec![("unit".into(), unit.into())],
            at,
        };
        let mut out = Vec::new();
        for (unit, d) in took {
            out.push(one(DOWNTIME, unit, d.as_secs_f64()));
            if let Some(b) = &self.bounds {
                out.push(one(BOUND, unit, b.of(unit)));
            }
        }
        out
    }
}

/// The downtime of every unit one switch restarted. Pushes on drop, so every way out of the
/// switch, a rollback included, reports what was measured; a push that fails is only counted.
pub struct Timings<'a> {
    to: Option<&'a Downtime>,
    now: &'a dyn Fn() -> Instant,
    issued: BTreeMap<String, Instant>,
    returned: BTreeMap<String, Instant>,
    took: BTreeMap<String, Duration>,
}

impl<'a> Timings<'a> {
    pub fn new(to: Option<&'a Downtime>, now: &'a dyn Fn() -> Instant) -> Timings<'a> {
        Timings {
            to,
            now,
            issued: BTreeMap::new(),
            returned: BTreeMap::new(),
            took: BTreeMap::new(),
        }
    }

    pub fn issue(&mut self, unit: &str) {
        self.returned.remove(unit);
        self.took.remove(unit);
        self.issued.insert(unit.to_string(), (self.now)());
    }

    /// The restart command came back successfully.
    pub fn returned(&mut self, unit: &str) {
        self.returned.insert(unit.to_string(), (self.now)());
    }

    /// A restart that blocked until the unit was up answered when it returned; otherwise the
    /// unit answered when it was seen settled, or when the wait for it ended.
    pub fn settled(&mut self, s: &crate::systemctl::Settled) {
        let end = if s.up_at_first_look {
            self.returned.get(&s.unit).copied().unwrap_or(s.at)
        } else {
            s.at
        };
        self.finish(&s.unit, end);
    }

    /// The unit answered its first read at `at`, which supersedes when it is merely seen `active`:
    /// that look can come long after, once every later unit has been restarted.
    pub fn answered(&mut self, unit: &str, at: Instant) {
        self.finish(unit, at);
        self.issued.remove(unit);
    }

    fn finish(&mut self, unit: &str, end: Instant) {
        if let Some(issued) = self.issued.get(unit) {
            self.took
                .insert(unit.to_string(), end.saturating_duration_since(*issued));
        }
    }

    /// A restart that is not awaited answered when its command returned.
    pub fn settled_on_return(&mut self, unit: &str) {
        let at = self.returned.get(unit).copied().unwrap_or_else(self.now);
        self.finish(unit, at);
    }
}

impl Drop for Timings<'_> {
    fn drop(&mut self) {
        let Some(to) = self.to else { return };
        let series = to.series(&self.took);
        if !series.is_empty() {
            let _ = to.sink.try_push_series(&series);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(trq813o)]
    #[test]
    fn a_unit_without_its_own_bound_takes_the_default() {
        let b = Bounds::parse("60", "lc-serve.service=90, a.service=5.5").unwrap();
        assert_eq!(
            (
                b.of("lc-serve.service"),
                b.of("a.service"),
                b.of("other.service")
            ),
            (90.0, 5.5, 60.0)
        );
    }

    #[test_id(t8kkbgi)]
    #[test]
    fn a_bound_that_is_not_a_positive_number_of_seconds_is_refused_by_name() {
        for (d, u) in [
            ("0", ""),
            ("x", ""),
            ("60", "a.service"),
            ("60", "a.service=-1"),
            ("60", "a.service="),
        ] {
            assert!(Bounds::parse(d, u).is_err(), "{d:?} {u:?}");
        }
    }

    #[test_id(t4xcw8s)]
    #[test]
    fn the_bounds_come_from_the_two_declared_keys() {
        let conf_d = testkit::manifest_dir().join("../spira/conf.d");
        for key in [BOUND_KEY, UNIT_BOUNDS_KEY] {
            assert!(conf_d.join(key).is_file(), "{key} is not a declared key");
        }
        let cfg = |k: &str| match k {
            "SPIRA_RESTART_DOWNTIME_BOUND_S" => Ok("17".to_string()),
            "SPIRA_RESTART_DOWNTIME_UNIT_BOUNDS_S" => Ok("lc-serve.service=33".to_string()),
            other => Err(format!("{other} is not declared")),
        };
        let d = Downtime::resolve_with(MetricsSink::new(None, "x", Duration::from_millis(1)), cfg);
        let b = d.bounds.unwrap();
        assert_eq!(
            (b.of("lc-serve.service"), b.of("other.service")),
            (33.0, 17.0)
        );
    }

    #[test_id(tybpyfw)]
    #[test]
    fn an_unresolvable_key_leaves_the_downtime_without_a_bound() {
        let d =
            Downtime::resolve_with(MetricsSink::new(None, "x", Duration::from_millis(1)), |k| {
                Err(format!("{k} is not declared"))
            });
        assert_eq!(d.bounds, None);
    }
}
