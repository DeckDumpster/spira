//! A dwarf's refusal to start for a cause that stays until someone changes its input, as plain
//! data. The scheduler reads it, never the dwarf's log.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// The rune's sign-in directory holds no Claude sign-in; the input is the directory.
    SignIn,
    /// There is no agent program at the configured path; the input is the path.
    Agent,
    /// The registry resolves the repository to no checkout; the input is the repository name.
    Repo,
}

impl Kind {
    pub fn slug(self) -> &'static str {
        match self {
            Kind::SignIn => "sign_in",
            Kind::Agent => "agent",
            Kind::Repo => "repo",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Refusal {
    pub kind: Kind,
    pub rune: String,
    /// What changing would end the refusal: the directory, the program path or the repository name.
    pub input: String,
    /// The refusal's full line, fix included.
    pub text: String,
}
