//! An in-memory `Conditions` store whose writes fail on demand.

use std::sync::Mutex;

use crate::conditions::{Condition, Conditions, Failure, R};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Up,
    /// Reads answer, writes fail.
    WriteFails(Failure),
}

pub struct Fake {
    rows: Mutex<Vec<Condition>>,
    mode: Mode,
}

impl Default for Fake {
    fn default() -> Fake {
        Fake::in_mode(Mode::Up)
    }
}

impl Fake {
    pub fn in_mode(mode: Mode) -> Fake {
        Fake { rows: Mutex::default(), mode }
    }
    pub fn row(&self, key: &str) -> Option<Condition> {
        self.rows.lock().unwrap().iter().find(|c| c.key == key).cloned()
    }
    pub fn status(&self, key: &str) -> Option<String> {
        self.row(key).map(|c| c.status)
    }
    fn writable(&self) -> R<()> {
        match self.mode {
            Mode::Up => Ok(()),
            Mode::WriteFails(f) => Err(f),
        }
    }
}

impl Conditions for Fake {
    fn list(&self) -> R<Vec<Condition>> {
        Ok(self.rows.lock().unwrap().clone())
    }
    fn set(&self, key: &str, kind: &str, _reason: &str, _message: &str, firing: bool) -> R<()> {
        self.writable()?;
        let mut rows = self.rows.lock().unwrap();
        let status = if firing { "True" } else { "False" }.to_string();
        match rows.iter_mut().find(|c| c.key == key) {
            Some(c) => {
                c.flaps += u64::from(firing && !c.firing());
                c.status = status;
            }
            None => rows.push(Condition { key: key.into(), kind: kind.into(), status, flaps: u64::from(firing) }),
        }
        Ok(())
    }
    fn clear(&self, key: &str, _reason: &str, _message: &str) -> R<()> {
        self.writable()?;
        if let Some(c) = self.rows.lock().unwrap().iter_mut().find(|c| c.key == key) {
            c.status = "False".into();
        }
        Ok(())
    }
}
