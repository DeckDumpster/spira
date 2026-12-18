//! The land effect's own record on its round's progress (`land`): what it is doing, the queue-lock
//! wait it is in, and how long it may stay silent before it counts as gone.

use serde::{Deserialize, Serialize};

pub const KEY: &str = "land";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LandWait {
    pub on: String,
    pub holder: String,
    pub since: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LandProgress {
    pub step: String,
    /// Epoch seconds of the last report.
    pub at: u64,
    /// Seconds after `at` the effect may be silent before it is gone.
    pub due_s: u64,
    #[serde(default)]
    pub wait: Option<LandWait>,
    /// Set when the effect returned without the round landing.
    #[serde(default)]
    pub ended: bool,
}

impl LandProgress {
    pub fn moving(&self, now: u64) -> bool {
        !self.ended && now <= self.at + self.due_s
    }

    /// What the landing was last doing, for a page.
    pub fn last(&self) -> String {
        match &self.wait {
            Some(w) => format!("waiting on {} held by {} since {}", w.on, w.holder, w.since),
            None => format!("step {}", self.step),
        }
    }
}

pub const LOCK: &str = "the queue lock";

/// The wait the lock file's holder record puts a land in: none when the record is empty or names
/// the land's own process or its caller's; the same wait, with its `since`, while the holder is unchanged.
pub fn wait_on(record: &str, mine: &[u32], held: Option<&LandWait>, now: u64) -> Option<LandWait> {
    let holder = record.trim();
    let pid = holder
        .split_whitespace()
        .find_map(|w| w.strip_prefix("pid="))
        .and_then(|p| p.parse::<u32>().ok());
    if holder.is_empty() || pid.is_some_and(|p| mine.contains(&p)) {
        return None;
    }
    let since = held.filter(|w| w.holder == holder).map_or(now, |w| w.since);
    Some(LandWait {
        on: LOCK.into(),
        holder: holder.into(),
        since,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn running() -> LandProgress {
        LandProgress {
            step: "land".into(),
            at: 100,
            due_s: 30,
            ..Default::default()
        }
    }

    #[test_id(t5423qk)]
    #[test]
    fn a_landing_is_moving_until_silent_past_its_due_or_ended() {
        let l = running();
        assert!(l.moving(130));
        assert!(!l.moving(131));
        assert!(!LandProgress { ended: true, ..l }.moving(100));
    }

    #[test_id(tu0agr3)]
    #[test]
    fn the_last_words_name_the_holder_and_since_when() {
        let l = LandProgress {
            wait: Some(LandWait {
                on: "the queue lock".into(),
                holder: "pid=7 verb=publish".into(),
                since: 90,
            }),
            ..running()
        };
        assert_eq!(
            l.last(),
            "waiting on the queue lock held by pid=7 verb=publish since 90"
        );
        assert_eq!(running().last(), "step land");
    }

    #[test_id(tznu7ku)]
    #[test]
    fn a_wait_names_the_holder_and_keeps_its_since_while_the_holder_stands() {
        let w = wait_on("pid=7 verb=publish\n", &[5, 6], None, 50).expect("another pid holds it");
        assert_eq!(
            (w.on.as_str(), w.holder.as_str(), w.since),
            (LOCK, "pid=7 verb=publish", 50)
        );
        assert_eq!(
            wait_on("pid=7 verb=publish", &[5], Some(&w), 80).map(|w| w.since),
            Some(50)
        );
        assert_eq!(
            wait_on("pid=8 verb=eject", &[5], Some(&w), 80).map(|w| w.since),
            Some(80)
        );
    }

    #[test_id(t65gqox)]
    #[test]
    fn the_lands_own_hold_and_an_empty_record_are_no_wait() {
        assert_eq!(wait_on("pid=5 verb=land-local", &[5, 6], None, 1), None);
        assert_eq!(wait_on("", &[5], None, 1), None);
    }
}
