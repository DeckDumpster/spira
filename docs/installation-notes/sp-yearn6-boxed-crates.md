A boxed session can add a crate the host has not downloaded: `work crates --add <name>@<version>`. The
host then runs `cargo fetch` as the operator, against the registry its cargo config names for
crates.io, and writes into the host's cargo home (`CARGO_HOME`, else `~/.cargo`). Starting a box
does the same for crates its branch's `Cargo.lock` names and the host lacks. The host needs to reach
the registry; where it cannot, the session is told so.
