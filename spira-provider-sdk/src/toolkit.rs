//! The Work toolkit: the release directory holding only the programs a model may run.

/// A sibling of a release's `bin/`; each entry is a relative symlink `<name> -> ../bin/<name>`.
pub const MODEL_BIN_DIR: &str = "model-bin";

/// What [`MODEL_BIN_DIR`] holds, and nothing else.
pub const MODEL_BINS: &[&str] = &[
    "work",
    "testenv",
    "repo-contract",
    "test-registry",
    "steward",
];
