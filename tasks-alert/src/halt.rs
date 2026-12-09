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

    #[test_id(tiaf9gi)]
    #[test]
    fn the_held_text_never_counts_a_negative_age_when_the_stamp_is_ahead_of_now() {
        let h = Halt {
            since: 100,
            why: "y".into(),
        };
        assert!(h.held_text(40).contains("(0s)"));
    }

    #[test_id(tzspko4)]
    #[test]
    fn the_held_text_carries_the_age_in_seconds_since_the_stamp() {
        let h = Halt {
            since: 86_400,
            why: "disk full".into(),
        };
        assert_eq!(
            h.held_text(86_400 + 3_600),
            "held by world halt since 1970-01-02T00:00:00Z (3600s), why: disk full"
        );
    }
}
