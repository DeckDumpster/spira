//! The drain stamp: who drained and until what.
//!
//! A drain lifts only on `resume`; no cap or dead owner lifts it.

/// What a drain does and does not stop, as the stamp, `drain` and `status` say it.
pub const REFUSES: &str = "new dwarves are refused; the scheduler runs";

/// The drain stamp: the time, the note, the holds line, then the record.
pub fn stamp_text(when: &str, exe: &str, holds: &str, d: &Drain) -> String {
    format!(
        "{when}\n{REFUSES}. Lift with: {exe} resume\n{holds}\n{}",
        d.render()
    )
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Drain {
    pub owner: String,
    pub until: String,
    pub owner_pid: Option<u32>,
    pub owner_unit: Option<String>,
    pub cap_secs: Option<u64>,
    pub since_epoch: Option<u64>,
}

impl Drain {
    pub fn parse(text: &str) -> Drain {
        let field = |k: &str| {
            text.lines()
                .find_map(|l| l.strip_prefix(k))
                .and_then(|v| v.strip_prefix(' '))
                .map(|v| v.trim().to_string())
        };
        Drain {
            owner: field("owner").unwrap_or_default(),
            until: field("until").unwrap_or_default(),
            owner_pid: field("owner-pid").and_then(|v| v.parse().ok()),
            owner_unit: field("owner-unit").filter(|v| !v.is_empty()),
            cap_secs: field("cap").and_then(|v| v.parse().ok()),
            since_epoch: field("since-epoch").and_then(|v| v.parse().ok()),
        }
    }

    pub fn render(&self) -> String {
        let mut s = format!("owner {}\nuntil {}\n", self.owner, self.until);
        if let Some(p) = self.owner_pid {
            s.push_str(&format!("owner-pid {p}\n"));
        }
        if let Some(u) = &self.owner_unit {
            s.push_str(&format!("owner-unit {u}\n"));
        }
        if let Some(c) = self.cap_secs {
            s.push_str(&format!("cap {c}\n"));
        }
        if let Some(e) = self.since_epoch {
            s.push_str(&format!("since-epoch {e}\n"));
        }
        s
    }

    pub fn age_secs(&self, now: u64) -> Option<u64> {
        self.since_epoch.map(|s| now.saturating_sub(s))
    }

    pub fn has_owner_handle(&self) -> bool {
        self.owner_pid.is_some() || self.owner_unit.is_some()
    }

    pub fn describe(&self, now: u64) -> String {
        let age = self
            .age_secs(now)
            .map(|a| format!("{}m", a / 60))
            .unwrap_or_else(|| "?".into());
        let cap = self
            .cap_secs
            .map(|c| format!("{}m", c / 60))
            .unwrap_or_else(|| "none".into());
        format!(
            "owner {} · until {} · in force {age} · cap {cap}",
            if self.owner.is_empty() {
                "(unrecorded)"
            } else {
                &self.owner
            },
            if self.until.is_empty() {
                "world.sh resume"
            } else {
                &self.until
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn drain() -> Drain {
        Drain {
            owner: "concierge".into(),
            until: "podman storage copy done".into(),
            owner_pid: Some(4242),
            owner_unit: None,
            cap_secs: Some(1800),
            since_epoch: Some(1000),
        }
    }

    #[test_id(tma32yf)]
    #[test]
    fn a_stamp_round_trips_through_render_and_parse() {
        assert_eq!(Drain::parse(&drain().render()), drain());
    }

    #[test_id(tdr4a1k)]
    #[test]
    fn the_drain_stamp_says_new_dwarves_are_refused_and_never_that_effects_are_held() {
        let text = stamp_text("t", "world.sh", "holds until resume", &drain());
        assert!(text.contains("new dwarves are refused"), "{text}");
        assert!(text.contains("the scheduler runs"), "{text}");
        assert!(!text.contains("holds its effects"), "{text}");
        assert_eq!(Drain::parse(&text), drain());
    }
}
