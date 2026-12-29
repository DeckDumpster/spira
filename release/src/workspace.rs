//! The workspace's own `[[bin]]` targets. `release build` copies exactly these into `bin/`;
//! `queue`'s deploy checks a round's build against the same list.

pub use spira_config::reach::expected_bins;
