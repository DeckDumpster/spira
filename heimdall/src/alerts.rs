//! Raising, re-raising and clearing one alert against the `Conditions` port. An alert is the
//! control-plane condition `conditions/heimdall/<key>`, never a bd item.

use crate::conditions::{Conditions, Failure, ALERT};

/// The description, REGENERATED WHOLE on every write, never patched
/// (law-regenerate-derived-summaries): a patched alert body accumulates the readings that
/// were true at each past firing, and the reader cannot tell which one is now.
///
/// NO MARKDOWN IN THE TRAILER. It is read in a tmux pane, which renders no emphasis.
pub fn body_with(key: &str, first_seen: &str, flaps: i64, evidence: &str) -> String {
    format!(
        "**Condition:** `{key}`\n**First seen:** {first_seen}  ·  **Fired:** {flaps} time(s)\n\n```\n{}\n```\n\nRaised by Heimdall (the heimdall.watch task), which watches the loop and only\nspeaks - it repairs nothing. It clears this itself when the condition passes,\nso nothing is owed. Clearing it by hand acknowledges it: Heimdall will not raise\nit again until the condition has cleared and returned.\n",
        evidence.trim(),
    )
}

/// The close reason for a cleared alert, with the raise time already rendered as `raised`.
pub fn clear_reason_with(raised: &str, flaps: i64, clear_n: i64) -> String {
    format!(
        "Cleared by Heimdall: the condition stopped holding for {clear_n} consecutive checks.\nRaised {raised}, fired {flaps} time(s).\nNothing was repaired by Heimdall — it only reports. Either the loop recovered on its own\nor something else fixed it.\n",
    )
}

/// What a raise writes: the title is the message's first line, so the pane reads both from one
/// field.
pub fn message_of(title: &str, body: &str) -> String {
    format!("{}\n\n{}", title.lines().next().unwrap_or(""), body)
}

/// Raises or re-raises the alert for `key`. The store counts the flaps and forgets an
/// acknowledgement when the condition returns. Returns the key on success.
pub fn alert_write(
    ops: &dyn Conditions,
    key: &str,
    title: &str,
    body: &str,
) -> Result<String, Failure> {
    ops.set(key, ALERT, "Firing", &message_of(title, body), true)?;
    Ok(key.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(timh041)]
    #[test]
    fn the_message_leads_with_the_title() {
        assert_eq!(
            message_of("Loop stalled\nmore", "evidence"),
            "Loop stalled\n\nevidence"
        );
    }
}
