# sp-5x9h9z — rustls uses the aws-lc-rs provider

rustls 0.23.48 deprecated its ring provider, so Spira's TLS crates now use `aws-lc-rs` and
rustls is no longer held back (Cargo.lock has 0.23.49).

Added: `cmake` to `spira-env` (flake.nix) and to the test image (spira/testenv/Containerfile),
for `aws-lc-sys`; a C compiler was already there. Hosts that build Spira outside the Nix
environment need cmake and a C compiler.

Unchanged: `ureq` 2 still brings its own ring provider; it is not called from Spira's code.
