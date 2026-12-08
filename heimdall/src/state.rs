//! One alert key's debounce counters, as `reconcile` steps them.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyState {
    pub state: String, // "clear" or "firing"
    pub seen: i64,
    pub unseen: i64,
    pub since: i64,
    pub first: i64,
    pub flaps: i64,
    pub bead: String,
    pub refreshed: i64,
}

impl Default for KeyState {
    fn default() -> KeyState {
        KeyState {
            state: "clear".to_string(),
            seen: 0,
            unseen: 0,
            since: 0,
            first: 0,
            flaps: 0,
            bead: String::new(),
            refreshed: 0,
        }
    }
}
