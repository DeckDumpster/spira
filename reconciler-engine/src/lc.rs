//! The store's verbs as a section host speaks them: one call, its exit code and its JSON.

use serde_json::Value;

/// One `spira-lc` call: the answer's exit code and its JSON.
pub trait Lc {
    fn call(&self, args: &[String]) -> (i32, Value);
}

/// [`Lc`] over the store's socket client. A non-JSON answer is a cannot-tell value, never a guess.
pub struct Socket(pub spira_store::lc_call::LcClient);

impl Lc for Socket {
    fn call(&self, args: &[String]) -> (i32, Value) {
        match self.0.call(args) {
            Ok(r) => {
                let v = serde_json::from_str(r.out.trim()).unwrap_or_else(|_| serde_json::json!({ "cannot_tell": format!("the lifecycle store answered non-JSON: {}", r.why()) }));
                (r.code, v)
            }
            Err(e) => (-1, serde_json::json!({ "cannot_tell": e.to_string() })),
        }
    }
}

/// The knob a section's action moves: under the section's own `knobs/`, which only its owner applies to.
pub fn knob_key(section: &str, action: &str) -> String {
    format!("knobs/{section}/{action}")
}
