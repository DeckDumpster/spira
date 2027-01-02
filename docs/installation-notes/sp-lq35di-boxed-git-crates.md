# Boxed sessions mount and supply landed git crates

A boxed session and its checks now mount `$CARGO_HOME/git` read-only beside `$CARGO_HOME/registry`
(creating the directory if absent; check policies that name their own image still use the crates in
that image). Before a box starts, the host fetches into `$CARGO_HOME/git` any git dependency pinned to
a commit in the `Cargo.lock` of the repository's landing ref or where the branch forked from it, so
the host needs to reach those repositories when a pinned commit is not already cached. A git
dependency added or changed by a branch, or not pinned to a commit, is still refused without fetching,
and `work crates --add` still accepts only crates of crates.io.
