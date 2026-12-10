//! The words of the two asks and the stamp's fingerprint, as `watchd notify` and the deciders both
//! say them.

/// How many actionable lines of one watcher go into an ask: the evidence is read in a pane.
pub const NOTIFY_MAX: usize = 12;

/// The backlog ask: subject, default and why, as mailed.
pub const BACKLOG_SUBJECT: &str = "Events a watcher produced have reached no reader";
pub const BACKLOG_DEFAULT: &str = "read them below and act on them here — nothing has been marked read, so the next session to latch still gets them; if a line of this kind is never worth waking anyone for, narrow SPIRA_ACTIONABLE rather than lengthening SPIRA_NOTIFY_AGE";
pub const BACKLOG_WHY: &str = "delivery of a watcher's events otherwise depends on a session existing to drain them, and a session hook fires at a session boundary — so an event produced while nothing is running waits for the next session to open, which for a headless agent never comes. Nothing else will surface these.";
/// The health ask: subject, default and why, as mailed.
pub const HEALTH_SUBJECT: &str = "A watcher has stopped producing events";
pub const HEALTH_DEFAULT: &str = "restart the unit named above (`watchd restart <name>` prints the command), then read the last line above. A unit that restarts without ever becoming active is usually a second copy started by hand holding its lock — retiring that copy is the fix. If the watcher is meant to be stopped, take its row out of the manifest.";
pub const HEALTH_WHY: &str = "a watcher that is not running produces no events, and a watcher producing no events is indistinguishable from one with nothing to say. Nothing else escalates this: the other half of `notify` reports events that WERE produced, so the failure that stops production is exactly the one it cannot see.";

/// FNV-1a 64-bit, hex-encoded: the stable fingerprint an ask's dedupe stamp holds.
pub fn fingerprint(s: &str) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{h:016x}")
}

pub fn ask_alert_body(subject: &str, default: &str, why: &str, evidence: &str) -> String {
    format!("## Alert\n{subject}\n\nAction: {default}\n\n{why}\n\n{evidence}\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tkap10r)]
    #[test]
    fn the_fingerprint_is_fnv_1a_in_sixteen_hex_digits() {
        assert_eq!(fingerprint(""), "cbf29ce484222325");
        assert_eq!(fingerprint("a"), "af63dc4c8601ec8c");
        assert_ne!(fingerprint("a\n"), fingerprint("a"));
    }

    #[test_id(t70y0iw)]
    #[test]
    fn an_ask_body_is_the_subject_the_action_the_reason_and_the_evidence() {
        assert_eq!(
            ask_alert_body("S", "D", "W", "E"),
            "## Alert\nS\n\nAction: D\n\nW\n\nE\n"
        );
    }
}
