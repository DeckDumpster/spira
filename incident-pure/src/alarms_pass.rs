//! What a page the mail path sends is made of.

pub use round_codes::Message;
use serde::{Deserialize, Serialize};

/// The attempt kind of a page.
pub const PAGE: &str = "page";

/// What a page sends.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Send {
    pub reference: String,
    pub kind: String,
    pub message: Message,
}
