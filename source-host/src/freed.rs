//! What a disk prune itself removed, read from what its programs print: never from the change in
//! free space, which new writes hide.

use std::collections::BTreeMap;

const MIB: f64 = 1024.0 * 1024.0;
const UNITS: [(&str, f64); 5] = [
    ("TB", 1e12),
    ("GB", 1e9),
    ("MB", 1e6),
    ("kB", 1e3),
    ("B", 1.0),
];
const DOCKER_TOTAL: &str = "Total reclaimed space:";

/// A size as a container client writes it.
fn size(text: &str) -> Option<f64> {
    UNITS.iter().find_map(|(unit, of)| {
        let number = text.trim().strip_suffix(unit)?;
        number.parse::<f64>().ok().map(|n| n * of)
    })
}

/// Podman prints no sizes when it prunes, so they are listed before: by volume name and by short
/// image id, out of `system df -v`.
pub fn sizes(df: &str) -> BTreeMap<String, f64> {
    let (mut out, mut volumes) = (BTreeMap::new(), false);
    for line in df.lines() {
        if line.ends_with("space usage:") {
            volumes = line.starts_with("Local Volumes");
            continue;
        }
        let words: Vec<&str> = line.split_whitespace().collect();
        let entry = match words[..] {
            [name, _, total] if volumes => size(total).map(|b| (name, b)),
            [_, _, id, .., unique, _] if !volumes && id.len() == 12 => {
                size(unique).map(|b| (id, b))
            }
            _ => None,
        };
        if let Some((name, bytes)) = entry {
            out.insert(name.to_string(), bytes);
        }
    }
    out
}

#[derive(Debug, Default)]
pub struct Freed {
    removed: bool,
    bytes: f64,
    /// Something removed is not, or not wholly, in `bytes`.
    short: bool,
}

impl Freed {
    /// Adds what `target-reap` says it removed.
    pub fn reaped(&mut self, said: &str) {
        for line in said.lines() {
            let Some((_, rest)) = line.split_once("removed ") else {
                continue;
            };
            if rest.starts_with("0 ") {
                continue;
            }
            self.removed = true;
            let mib = line
                .split_once(" MiB")
                .and_then(|(before, _)| before.rsplit([' ', '(']).next())
                .and_then(|n| n.parse::<f64>().ok());
            match mib {
                Some(n) => self.bytes += n * MIB,
                None => self.short = true,
            }
        }
    }

    /// Adds what a client's prune says it removed: Docker gives its total, Podman one name a line,
    /// whose size is in `listed`.
    pub fn pruned(&mut self, said: &str, listed: &BTreeMap<String, f64>) {
        if let Some(total) = said.lines().find_map(|l| l.strip_prefix(DOCKER_TOTAL)) {
            let bytes = size(total);
            self.removed |= bytes != Some(0.0);
            self.short |= bytes.is_none();
            self.bytes += bytes.unwrap_or_default();
            return;
        }
        for name in said.lines().map(str::trim).filter(|l| !l.is_empty()) {
            self.removed = true;
            if let Some(bytes) = listed.get(name) {
                self.bytes += bytes;
                continue;
            }
            let id = name.strip_prefix("sha256:").unwrap_or(name);
            // An image's own layers only: those it shared with another removed one are not counted.
            self.short = true;
            self.bytes += id.get(..12).and_then(|id| listed.get(id)).unwrap_or(&0.0);
        }
    }

    pub fn removed_something(&self) -> bool {
        self.removed
    }

    pub fn said(&self) -> String {
        if !self.removed {
            return "nothing to free".into();
        }
        if self.short && self.bytes == 0.0 {
            return "removed something; amount freed not known".into();
        }
        let (unit, of) = UNITS
            .iter()
            .find(|(_, of)| self.bytes >= *of)
            .unwrap_or(&UNITS[4]);
        let least = if self.short { "at least " } else { "" };
        format!("freed {least}{:.1}{unit}", self.bytes / of)
    }
}
