//! What the pilgrimage-close runner hands an epic's subscribers: the close reason, the note left
//! on a held-open epic, and where an address delivers.

/// The close reason the script handed `spira-lc close-epic`.
pub fn close_reason(total: usize, subscribers: &[String]) -> String {
    let subs = if subscribers.is_empty() {
        "none".to_string()
    } else {
        subscribers.join(",")
    };
    format!("Pilgrimage complete: all {total} child beads closed. Subscribers notified: {subs}.")
}

/// The note left on an epic held open because a subscriber could not be reached.
pub const UNDELIVERED_NOTE: &str = "Pilgrimage complete, but a subscriber could not be notified. Left open deliberately; the next sentinel pass retries.";

/// Where one address delivers, as `deliver` read it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Address {
    Operator,
    Bead(String),
    Log,
    Unknown(String),
}

pub fn address(addr: &str, operator_actor: &str) -> Address {
    match addr {
        a if a == operator_actor || a == "operator" || a == "cockpit" => Address::Operator,
        a if a.starts_with("bead:") => Address::Bead(a.trim_start_matches("bead:").to_string()),
        "log" => Address::Log,
        a => Address::Unknown(a.to_string()),
    }
}

/// The operator notice's body, as the script's heredoc wrote it.
pub fn note_body(subject: &str, id: &str, body: &str) -> String {
    format!("## Note\n{subject}\n\ntarget: {id}\n\n{body}\n")
}
