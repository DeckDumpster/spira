//! CPU-quota throttling of the units the loop's throughput rides on. A unit whose cgroup
//! `cpu.stat` shows `nr_throttled`/`nr_periods` high is being slowed by a quota, and nothing
//! else reports it: the symptom is timeouts elsewhere. The ratio is taken over the interval
//! since the previous pass, never over uptime — a lifetime ratio hides a throttle that
//! began an hour ago and shouts about one fixed yesterday. A unit with no quota never
//! advances `nr_periods`, so it can never read as throttled.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use runtime::units::{UnitHandle, Units};

pub struct Cfg {
    pub units: Vec<String>,
    #[allow(dead_code)]
    pub warn_pct: i64,
    pub min_periods: i64,
    pub cgroup_root: String,
    pub manager: Arc<dyn Units>,
}

pub fn units_of(configured: &str) -> Vec<String> {
    configured.split_whitespace().map(String::from).collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Sample {
    pub periods: i64,
    pub throttled: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reading {
    /// cpu.stat unreadable or the unit has no cgroup: unknown, never clear.
    Unknown,
    /// First sight of this unit (or counters went backwards): no interval yet.
    Baseline,
    /// Too few periods advanced for a ratio to mean anything — the unit is idle or unfenced.
    Idle,
    Measured {
        periods: i64,
        throttled: i64,
    },
}

pub fn parse_cpu_stat(text: &str) -> Option<Sample> {
    let mut periods = None;
    let mut throttled = None;
    for line in text.lines() {
        let mut it = line.split_whitespace();
        match (it.next(), it.next().and_then(|v| v.parse::<i64>().ok())) {
            (Some("nr_periods"), Some(v)) => periods = Some(v),
            (Some("nr_throttled"), Some(v)) => throttled = Some(v),
            _ => {}
        }
    }
    Some(Sample {
        periods: periods?,
        throttled: throttled?,
    })
}

pub fn read(prev: Option<Sample>, now: Option<Sample>, min_periods: i64) -> Reading {
    let Some(n) = now else {
        return Reading::Unknown;
    };
    let Some(p) = prev else {
        return Reading::Baseline;
    };
    let dp = n.periods - p.periods;
    let dt = n.throttled - p.throttled;
    if dp < 0 || dt < 0 {
        return Reading::Baseline;
    }
    if dp < min_periods {
        return Reading::Idle;
    }
    Reading::Measured {
        periods: dp,
        throttled: dt,
    }
}

pub fn breached(r: &Reading, warn_pct: i64) -> bool {
    matches!(r, Reading::Measured { periods, throttled } if throttled * 100 > warn_pct * periods)
}

pub fn disp(r: &Reading, warn_pct: i64) -> String {
    match r {
        Reading::Unknown => "?".into(),
        Reading::Baseline => "baseline".into(),
        Reading::Idle => "idle".into(),
        Reading::Measured { periods, throttled } => {
            let pct = throttled * 100 / periods;
            if breached(r, warn_pct) {
                format!("FAULT ({pct}% of {periods} periods throttled, warn above {warn_pct}%)")
            } else {
                format!("{pct}%")
            }
        }
    }
}

pub fn parse_state(text: &str) -> BTreeMap<String, Sample> {
    let mut m = BTreeMap::new();
    for line in text.lines() {
        let p: Vec<&str> = line.split_whitespace().collect();
        if let [u, a, b] = p[..] {
            if let (Ok(periods), Ok(throttled)) = (a.parse(), b.parse()) {
                m.insert(u.to_string(), Sample { periods, throttled });
            }
        }
    }
    m
}

pub fn render_state(m: &BTreeMap<String, Sample>) -> String {
    m.iter()
        .map(|(u, s)| format!("{u} {} {}\n", s.periods, s.throttled))
        .collect()
}

fn unit_sample(cfg: &Cfg, unit: &str) -> Option<Sample> {
    let cg = cfg
        .manager
        .detail(&UnitHandle::named(unit))
        .ok()?
        .control_group
        .filter(|c| !c.is_empty())?;
    let path = Path::new(&cfg.cgroup_root)
        .join(cg.trim_start_matches('/'))
        .join("cpu.stat");
    parse_cpu_stat(&std::fs::read_to_string(path).ok()?)
}

pub struct Row {
    pub unit: String,
    pub reading: Reading,
}

/// One pass: sample every unit and compare with `prev`, the samples the caller carried from the
/// last pass. Returns the readings and the samples to carry next; a unit that could not be read
/// keeps its previous sample so one failed read does not forfeit the next interval.
pub fn gather(cfg: &Cfg, prev: &BTreeMap<String, Sample>) -> (Vec<Row>, BTreeMap<String, Sample>) {
    let mut next = prev.clone();
    let mut rows = Vec::new();
    for unit in &cfg.units {
        let now = unit_sample(cfg, unit);
        rows.push(Row {
            unit: unit.clone(),
            reading: read(prev.get(unit).copied(), now, cfg.min_periods),
        });
        if let Some(s) = now {
            next.insert(unit.clone(), s);
        }
    }
    (rows, next)
}

pub fn summarize(rows: &[Row], warn_pct: i64) -> (bool, String) {
    let breach = rows.iter().any(|r| breached(&r.reading, warn_pct));
    let line = rows
        .iter()
        .map(|r| {
            format!(
                "{}={}",
                r.unit.trim_end_matches(".service"),
                disp(&r.reading, warn_pct)
            )
        })
        .collect::<Vec<_>>()
        .join(" ");
    (breach, line)
}
