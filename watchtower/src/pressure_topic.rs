//! `host/pressure`: the host's PSI cpu `some avg300` and io `full avg300` against their
//! configured lines, published when either crosses its line. The band last published is kept in one file, so a
//! pass on the same side says nothing and a reconnect republishes it.

use std::path::{Path, PathBuf};
use std::time::Duration;

use spira_config::holds::Consumer;
use spira_pub::{Class, Publisher};

pub const TOPIC: &str = "host/pressure";
pub const CPU_LINE_KEY: &str = "SPIRA_PRESSURE_CPU_AVG300";
pub const IO_LINE_KEY: &str = "SPIRA_PRESSURE_IO_AVG300";
const FLUSH: Duration = Duration::from_secs(1);
const TOP_CONSUMERS: usize = 5;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Lines {
    pub cpu: f64,
    pub io: f64,
}

pub use spira_config::holds::Band;

/// Both lines from `cfg`; refused, naming the key, when either is absent or not a number.
pub fn lines(cfg: &dyn Fn(&str) -> Result<String, String>) -> Result<Lines, String> {
    let line = |key: &str| {
        let text = cfg(key).map_err(|e| format!("{key}: {e}"))?;
        text.trim()
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite())
            .ok_or_else(|| format!("{key}: {text:?} is not a number"))
    };
    Ok(Lines {
        cpu: line(CPU_LINE_KEY)?,
        io: line(IO_LINE_KEY)?,
    })
}

/// The payload to publish, when the side either reading is on differs from `last`'s. Nothing
/// published yet counts as both under.
pub fn crossing(last: Option<&Band>, cpu: f64, io: f64, lines: &Lines, at: u64) -> Option<Band> {
    let now = Band {
        cpu,
        io,
        cpu_over: cpu >= lines.cpu,
        io_over: io >= lines.io,
        at,
        ..Band::default()
    };
    let was = last.map_or((false, false), |b| (b.cpu_over, b.io_over));
    (was != (now.cpu_over, now.io_over)).then_some(now)
}

pub fn record_path(run: &Path) -> PathBuf {
    spira_config::holds::band_path(run)
}

fn recorded(path: &Path) -> Option<Band> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

fn record(path: &Path, band: &Band) -> Result<(), String> {
    let text = serde_json::to_string(band).map_err(|e| e.to_string())?;
    path.parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| spira_config::write_atomic(path, &text))
        .map_err(|e| format!("cannot record the band in {}: {e}", path.display()))
}

/// The pressure file of the resource whose side changed (io first), so a fall names who stopped.
fn resource_of(now: &Band, was: Option<&Band>) -> &'static str {
    let (was_cpu, was_io) = was.map_or((false, false), |w| (w.cpu_over, w.io_over));
    if now.io_over != was_io || now.cpu_over == was_cpu {
        "io.pressure"
    } else {
        "cpu.pressure"
    }
}

fn some_avgs(text: &str) -> Option<(f64, f64)> {
    let line = text.lines().find(|l| l.starts_with("some "))?;
    let get = |key: &str| {
        line.split_whitespace()
            .find_map(|w| w.strip_prefix(key))?
            .parse::<f64>()
            .ok()
    };
    Some((get("avg10=")?, get("avg60=")?))
}

/// The item id in a unit name, after undoing the systemd `_xx` escaping.
fn item_of(unit: &str) -> Option<String> {
    let b = unit.as_bytes();
    let mut plain = String::new();
    let mut i = 0;
    while i < b.len() {
        let escaped = (b[i] == b'_')
            .then(|| b.get(i + 1..i + 3))
            .flatten()
            .and_then(|h| u8::from_str_radix(std::str::from_utf8(h).ok()?, 16).ok());
        match escaped {
            Some(c) => (plain.push(c as char), i += 3),
            None => (plain.push(b[i] as char), i += 1),
        };
    }
    let at = plain
        .match_indices("sp-")
        .map(|(i, _)| i)
        .find(|&i| i == 0 || !plain.as_bytes()[i - 1].is_ascii_alphanumeric())?;
    let id: String = plain[at..]
        .chars()
        .take_while(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '-')
        .collect();
    let tail = id
        .strip_prefix("sp-")?
        .split('-')
        .next()
        .filter(|t| !t.is_empty())?;
    Some(format!("sp-{tail}"))
}

fn units_under(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut subs: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    subs.sort();
    for sub in subs {
        let name = sub.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        if name.ends_with(".service") || name.ends_with(".scope") {
            out.push(sub.clone());
        }
        units_under(&sub, out);
    }
}

/// The top consumers of `file` among the units under `root`, and how many units had no readable reading.
pub fn top_consumers(root: &Path, file: &str) -> (Vec<Consumer>, u32) {
    let mut dirs = Vec::new();
    units_under(root, &mut dirs);
    let (mut read, mut unread) = (Vec::new(), 0);
    for dir in dirs {
        let unit = dir
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_string();
        match std::fs::read_to_string(dir.join(file))
            .ok()
            .as_deref()
            .and_then(some_avgs)
        {
            Some((avg10, avg60)) => read.push(Consumer {
                item: item_of(&unit),
                unit,
                avg10,
                avg60,
            }),
            None => unread += 1,
        }
    }
    read.sort_by(|a, b| {
        b.avg60
            .total_cmp(&a.avg60)
            .then_with(|| a.unit.cmp(&b.unit))
    });
    read.truncate(TOP_CONSUMERS);
    (read, unread)
}

/// The `user@<uid>.service` cgroup under `cgroup_root` that the cgroup file `own` (a `/proc/self/cgroup`) sits in.
pub fn manager_cgroup(own: &Path, cgroup_root: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(own).ok()?;
    let rel = text
        .lines()
        .find_map(|l| l.strip_prefix("0::"))?
        .trim()
        .trim_start_matches('/');
    let mut path = cgroup_root.to_path_buf();
    for part in rel.split('/') {
        path.push(part);
        if part.starts_with("user@") && part.ends_with(".service") {
            return Some(path);
        }
    }
    None
}

pub struct Pressure {
    publisher: Publisher,
    record: PathBuf,
    flush: Duration,
    units: Option<PathBuf>,
}

impl Pressure {
    pub fn new(publisher: Publisher, run: &Path) -> Pressure {
        let path = record_path(run);
        let held = path.clone();
        publisher.resident();
        publisher.on_connect(move |again| {
            if let Some(band) = recorded(&held) {
                // A refusal is the publisher's to log; nothing here can mend it.
                let _ = again.publish(Class::State, TOPIC, &serde_json::json!(band));
            }
        });
        Pressure {
            publisher,
            record: path,
            flush: FLUSH,
            units: None,
        }
    }

    /// Replaces the most [`pass`](Pressure::pass) waits for the broker to take a crossing.
    pub fn flush_within(self, flush: Duration) -> Pressure {
        Pressure { flush, ..self }
    }

    /// Names the cgroup the user's units are read from for a crossing's consumers.
    pub fn units_in(self, root: PathBuf) -> Pressure {
        Pressure {
            units: Some(root),
            ..self
        }
    }

    /// On the broker the configuration names.
    pub fn configured(run: &Path, cgroup_root: &str) -> Result<Pressure, String> {
        let p = Publisher::new("watchtower")
            .map(|p| Pressure::new(p, run))
            .map_err(|e| e.to_string())?;
        Ok(
            match manager_cgroup(
                &Path::new(system_paths::PROC_SELF).join("cgroup"),
                Path::new(cgroup_root),
            ) {
                Some(root) => p.units_in(root),
                None => {
                    crate::log::log(&format!("watchtower: pressure topic — no user@ cgroup under {cgroup_root}; {TOPIC} carries no consumers"));
                    p
                }
            },
        )
    }

    /// Connects now when a band is recorded, so a long-lived process republishes it rather than
    /// waiting for the next crossing.
    pub fn reconnect_recorded(&self) {
        if recorded(&self.record).is_some() {
            // A failure is logged by the publisher, which connects when the broker returns.
            let _ = self.publisher.connect();
        }
    }

    /// One pass over `psi_dir`'s `cpu` and `io` files; `None` when neither crossed. The band is recorded only once the
    /// broker has taken it, so an undelivered crossing is published by a later pass.
    pub fn pass(&self, psi_dir: &Path, lines: &Lines, at: u64) -> Result<Option<String>, String> {
        let read = |resource: &str, line: &str, parse: fn(&str) -> Option<f64>| {
            let path = psi_dir.join(resource);
            let text = std::fs::read_to_string(&path)
                .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
            parse(&text).ok_or_else(|| format!("{} has no {line} avg300", path.display()))
        };
        // The kernel reports system-wide cpu `full` as zero, so cpu is judged on `some`.
        let cpu = read("cpu", "some", crate::probes::psi_some_avg300)?;
        let io = read("io", "full", crate::probes::psi_full_avg300)?;
        let last = recorded(&self.record);
        let Some(mut band) = crossing(last.as_ref(), cpu, io, lines, at) else {
            return Ok(None);
        };
        if let Some(root) = &self.units {
            (band.consumers, band.unread) = top_consumers(root, resource_of(&band, last.as_ref()));
        }
        self.publisher
            .publish(Class::State, TOPIC, &serde_json::json!(band))
            .and_then(|()| self.publisher.flush(self.flush))
            .map_err(|e| format!("{TOPIC} not published: {e}"))?;
        record(&self.record, &band)?;
        Ok(Some(format!(
            "published {TOPIC} (cpu {cpu} over={}, io {io} over={})",
            band.cpu_over, band.io_over
        )))
    }
}

/// A conditions pass's `host/pressure` step, as its log line when it published or was refused.
/// It never fails the pass.
pub fn run_pass(
    pressure: Result<&Pressure, &String>,
    psi_dir: &Path,
    cfg: &dyn Fn(&str) -> Result<String, String>,
    at: u64,
) -> Option<String> {
    let said = pressure
        .map_err(String::clone)
        .and_then(|p| lines(cfg).and_then(|l| p.pass(psi_dir, &l, at)));
    said.unwrap_or_else(Some)
        .map(|s| format!("watchtower: pressure topic — {s}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const LINES: Lines = Lines {
        cpu: 20.0,
        io: 30.0,
    };

    #[test_id(t5h6t06)]
    #[test]
    fn a_rise_over_a_line_and_a_fall_back_under_it_are_each_published() {
        let rose = crossing(None, 1.0, 31.0, &LINES, 5).expect("a rise");
        assert_eq!(
            rose,
            Band {
                cpu: 1.0,
                io: 31.0,
                io_over: true,
                at: 5,
                ..Band::default()
            }
        );
        let fell = crossing(Some(&rose), 1.0, 29.0, &LINES, 6).expect("a fall");
        assert_eq!((fell.io_over, fell.at), (false, 6));
        let cpu =
            crossing(Some(&fell), 20.0, 29.0, &LINES, 7).expect("reaching the line is over it");
        assert!(cpu.cpu_over && !cpu.io_over);
    }

    #[test_id(ts805mg)]
    #[test]
    fn two_samples_on_the_same_side_publish_nothing() {
        assert_eq!(
            crossing(None, 19.0, 29.0, &LINES, 5),
            None,
            "nothing published yet is under"
        );
        let over = crossing(None, 50.0, 50.0, &LINES, 5).expect("a rise");
        assert_eq!(crossing(Some(&over), 99.0, 31.0, &LINES, 6), None);
    }

    #[test_id(tddoio2)]
    #[test]
    fn a_missing_line_is_refused_naming_its_key() {
        for missing in [CPU_LINE_KEY, IO_LINE_KEY] {
            let e = lines(&|k| {
                if k == missing {
                    Err("not declared".into())
                } else {
                    Ok("10".into())
                }
            })
            .unwrap_err();
            assert!(e.contains(missing), "{e}");
        }
        let e = lines(&|_| Ok("lots".into())).unwrap_err();
        assert!(e.contains(CPU_LINE_KEY), "{e}");
        assert_eq!(
            lines(&|k| Ok(if k == CPU_LINE_KEY {
                "20".into()
            } else {
                "30".into()
            }))
            .unwrap(),
            LINES
        );
    }
}
