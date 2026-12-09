//! The world's work-plane halt as a watcher sees it: a declared state, so a condition of "nothing
//! is cutting or landing" is held by it rather than paged.

use serde::{Deserialize, Serialize};

use task_kernel::time::iso8601;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Halt {
    pub since: u64,
    pub why: String,
}

impl Halt {
    pub fn held_text(&self, now: u64) -> String {
        format!(
            "held by world halt since {} ({}s), why: {}",
            iso8601(self.since),
            now.saturating_sub(self.since),
            self.why
        )
    }
}

/// The work plane's stamp, if the plane is halted. Its age is its mtime; the present stands in
/// when the filesystem will not say.
pub fn read_halt(run_dir: &std::path::Path) -> Option<Halt> {
    let stamp = run_dir.join("world.halted");
    let meta = std::fs::metadata(&stamp).ok()?;
    let now = || {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs())
    };
    let since = meta
        .modified()
        .ok()
        .and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or_else(now, |d| d.as_secs());
    let text = std::fs::read_to_string(&stamp).unwrap_or_default();
    let why = text
        .lines()
        .find_map(|l| l.strip_prefix("why: "))
        .unwrap_or("unstated")
        .to_string();
    Some(Halt { since, why })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(twd8oji)]
    #[test]
    fn a_stamp_with_a_why_line_reads_as_a_halt_and_one_without_says_unstated() {
        let tmp = testkit::TempDir::new("halt-read");
        let dir = tmp.path().to_path_buf();
        assert_eq!(read_halt(&dir), None);
        std::fs::write(dir.join("world.halted"), "why: disk full\n").unwrap();
        assert_eq!(read_halt(&dir).unwrap().why, "disk full");
        std::fs::write(dir.join("world.halted"), "").unwrap();
        assert_eq!(read_halt(&dir).unwrap().why, "unstated");
    }

    #[test_id(t4m614k)]
    #[test]
    fn the_held_text_names_the_halt_time_and_reason() {
        let h = Halt {
            since: 0,
            why: "x".into(),
        };
        assert_eq!(
            h.held_text(5),
            "held by world halt since 1970-01-01T00:00:00Z (5s), why: x"
        );
    }
}
