//! The sentinel's verbs on the scheduler's control socket: `scheduler bound|holds|uncalled|fleet`,
//! read from the carry its call task left on the status board.

use runtime::engine::StatusBoard;
use runtime::RuntimeError;

use deciders::sentinel_call::{Carry, NAME};

const NO_PASS: &str = "cannot tell: no call pass has run yet";

/// The answer to `argv` when it is one of the sentinel's verbs; `None` for any other request.
pub fn answer(board: &StatusBoard, argv: &[&str]) -> Option<runtime::Result<String>> {
    match argv {
        ["scheduler", "bound"] => Some(
            carry(board)
                .and_then(|c| c.bound.ok_or_else(|| RuntimeError::new(NO_PASS)))
                .and_then(json),
        ),
        ["scheduler", "holds"] => Some(carry(board).and_then(|c| {
            c.bound.as_ref().ok_or_else(|| RuntimeError::new(NO_PASS))?;
            json(c.holds)
        })),
        ["scheduler", "uncalled"] => Some(
            carry(board)
                .and_then(|c| c.uncalled.ok_or_else(|| RuntimeError::new(NO_PASS)))
                .and_then(json),
        ),
        ["scheduler", "fleet"] => Some(
            carry(board)
                .and_then(|c| c.split.ok_or_else(|| RuntimeError::new(NO_PASS)))
                .and_then(json),
        ),
        _ => None,
    }
}

fn json<T: serde::Serialize>(v: T) -> runtime::Result<String> {
    serde_json::to_string(&v).map_err(|e| RuntimeError::new(e.to_string()))
}

/// The call task's carry as the status board last saw it.
pub fn carry(board: &StatusBoard) -> runtime::Result<Carry> {
    let carried = board
        .with(|s| {
            s.tasks
                .iter()
                .find(|t| t.name == NAME)
                .and_then(|t| t.state.as_ref())
                .map(|c| c.body.clone())
        })
        .ok_or_else(|| RuntimeError::new(NO_PASS))?;
    match carried {
        Some(body) => serde_json::from_str(&body)
            .map_err(|e| RuntimeError::new(format!("the carried call state does not decode: {e}"))),
        None => Ok(Default::default()),
    }
}
