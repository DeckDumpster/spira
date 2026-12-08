//! A value over a trailing window moves with the clock alone. It is computed again only when an
//! input to it moved; until then the last computed value stands, beside the stamp it was
//! computed at.

use super::{push, Kv};
use std::path::Path;
use std::sync::{Mutex, MutexGuard};
use std::time::SystemTime;

/// When each held value was computed, never a change of it.
pub const COMPUTED_AT_KEYS: &[&str] = &["SP_CZAR_AT"];

pub struct Windowed<I> {
    last: Option<(I, Kv)>,
}

impl<I> Default for Windowed<I> {
    fn default() -> Self {
        Windowed::new()
    }
}

impl<I> Windowed<I> {
    pub const fn new() -> Self {
        Windowed { last: None }
    }

    /// `fresh()` stamped `at_key=now` (when one is named) when `moved(last pass's input, input)` or nothing is held,
    /// else what is held. `moved` always compares against the last pass, not the last compute,
    /// so an entry arriving after others aged out is still seen. The input names whatever it
    /// was read from: a value held for one source never answers for another.
    pub fn answer(
        &mut self,
        input: I,
        moved: impl FnOnce(&I, &I) -> bool,
        at_key: Option<&str>,
        now: i64,
        fresh: impl FnOnce() -> Kv,
    ) -> Kv {
        let kv = match self.last.take() {
            Some((was, kv)) if !moved(&was, &input) => kv,
            _ => {
                let mut kv = fresh();
                if let Some(at_key) = at_key {
                    push(&mut kv, at_key, now.to_string());
                }
                kv
            }
        };
        self.last = Some((input, kv.clone()));
        kv
    }
}

pub fn lock<I>(held: &Mutex<Windowed<I>>) -> MutexGuard<'_, Windowed<I>> {
    held.lock().unwrap_or_else(|p| p.into_inner())
}

/// A file as an input: its length and mtime, `None` while it cannot be read.
pub type FileStamp = Option<(u64, Option<SystemTime>)>;

pub fn file_stamp(path: &Path) -> FileStamp {
    std::fs::metadata(path)
        .ok()
        .map(|m| (m.len(), m.modified().ok()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn value(held: &mut Windowed<Vec<u8>>, input: &[u8], now: i64) -> Kv {
        held.answer(
            input.to_vec(),
            |was, is| !is.iter().all(|e| was.contains(e)),
            Some("SP_X_AT"),
            now,
            || vec![("SP_X".into(), input.len().to_string())],
        )
    }

    #[test_id(tmjpxba)]
    #[test]
    fn a_held_value_and_its_stamp_stand_until_an_input_moves() {
        let mut held = Windowed::new();
        let first = value(&mut held, &[1, 2], 10);
        assert_eq!(
            first,
            [
                ("SP_X".to_string(), "2".to_string()),
                ("SP_X_AT".to_string(), "10".to_string())
            ]
        );
        assert_eq!(
            value(&mut held, &[2], 20),
            first,
            "an entry that only left is no change"
        );
        let moved = value(&mut held, &[2, 3], 30);
        assert_eq!(
            moved,
            [
                ("SP_X".to_string(), "2".to_string()),
                ("SP_X_AT".to_string(), "30".to_string())
            ]
        );
    }
}
