//! The store condition a forge batcher raises, under its repository's name, while it cannot
//! open a batch: written by the batcher, read by the ops pane.

pub const OWNER: &str = "batcher";
pub const KIND: &str = "BatchOpenFailed";
