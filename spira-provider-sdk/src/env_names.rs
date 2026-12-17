//! The variables a registered executor finds in the `env` of the request it is given.

pub const RELEASE: &str = "SPIRA_RELEASE";
pub const TOML: &str = "SPIRA_TOML";
pub const LC_SOCKET: &str = "SPIRA_LC_SOCKET";
pub const WORK_BEAD_ID: &str = "SPIRA_WORK_BEAD_ID";
pub const BEAD_ID: &str = "BEAD_ID";
pub const RUNE: &str = "SPIRA_RUNE";
pub const DWARF: &str = "SPIRA_DWARF";
pub const WORK: &str = "SPIRA_WORK";
pub const MAIL: &str = "SPIRA_MAIL";
/// The directory holding what `work` prints for a session that takes mail on its commands.
pub const WORK_MAIL: &str = "SPIRA_WORK_MAIL";
/// Present when the session has a deadline: the directory of its compile marks.
pub const COMPILE_MARKS: &str = "WORK_COMPILE_MARKS";

/// Every published name.
pub const ALL: &[&str] = &[
    RELEASE,
    TOML,
    LC_SOCKET,
    WORK_BEAD_ID,
    BEAD_ID,
    RUNE,
    DWARF,
    WORK,
    MAIL,
    WORK_MAIL,
    COMPILE_MARKS,
];
