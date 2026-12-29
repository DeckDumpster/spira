//! The words and the settled-bead rules the decision uses, which `gh_intake::logic` holds too:
//! a decider's crate depends on nothing that does input or output, so they are copied here and a
//! test of the group crate holds the two together.

pub const RATE_LIMIT_ALARM_SECS: i64 = 3 * 3600;

/// The states a lifecycle row never leaves.
pub const TERMINAL: [&str; 4] = ["LANDED", "SUPERSEDED", "DROPPED", "DONE"];

/// One bead carrying an issue's ref, as the lifecycle holds it: (id, state, last write in epoch
/// seconds). A bead with no row has an empty state.
pub type BeadFact = (String, String, u64);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reopen {
    /// The issue is already covered by `id`.
    Tracked { id: String },
    /// Every bead settled before the reopen: it is new work, succeeding `earlier`, oldest first.
    Refile { earlier: Vec<String> },
}

/// The first bead not known to be terminal; a state the lifecycle does not name is not.
pub fn in_flight(beads: &[BeadFact]) -> Option<&str> {
    beads
        .iter()
        .find(|(_, state, _)| !TERMINAL.contains(&state.as_str()))
        .map(|b| b.0.as_str())
}

/// Whether an open issue whose ref `beads` carry is new work again. `beads` is not empty.
pub fn reopen_verdict(beads: &[BeadFact], reopened_at: Option<u64>) -> Reopen {
    let tracked = |id: &str| Reopen::Tracked { id: id.to_string() };
    if let Some(id) = in_flight(beads) {
        return tracked(id);
    }
    if !reopened_at.is_some_and(|at| beads.iter().all(|b| at > b.2)) {
        return tracked(beads.first().map_or("", |b| b.0.as_str()));
    }
    let mut oldest_first: Vec<&BeadFact> = beads.iter().collect();
    oldest_first.sort_by(|a, b| (a.2, &a.0).cmp(&(b.2, &b.0)));
    Reopen::Refile {
        earlier: oldest_first.iter().map(|b| b.0.clone()).collect(),
    }
}

/// Why a slug named by `SPIRA_GH_INTAKE_REPO` is refused with no bead repo.
pub fn empty_bead_repo(slug: &str) -> String {
    format!("SPIRA_GH_INTAKE_BEAD_REPO is empty while SPIRA_GH_INTAKE_REPO names {slug} — set it to the registered repository that beads ingested from {slug} are labelled with")
}

/// Why a bead repo with no checkout is refused.
pub fn unresolved_bead_repo(bead_repo: &str) -> String {
    format!("repo:{bead_repo} does not resolve to a checkout through $SPIRA_REPO_MAP — every ingested bead would be parked on first claim; add {bead_repo} to that map, or set SPIRA_GH_INTAKE_BEAD_REPO to a name that resolves")
}

/// The command that records `bead_repo`'s choice.
pub fn set_choice_command(bead_repo: &str) -> String {
    format!("`spira-config repo set {bead_repo} existing-issues <file|from-now>`")
}

/// The note a tracked ref gets when its issue is read again.
pub fn seen_again_note(ext_ref: &str, number: u64) -> String {
    format!("Seen again at intake: {ext_ref} (issue #{number}) was re-ingested. A bead for this external ref already exists here, so no new bead was filed.")
}

/// The close reason of an untrusted record promoted to work.
pub fn promoted_reason(accept_actor: &str) -> String {
    if accept_actor.is_empty() {
        "Promoted: spira:accept applied by trusted login".to_string()
    } else {
        format!("Promoted: spira:accept applied by trusted login ({accept_actor})")
    }
}

/// The close reason of an untrusted record whose issue a trusted login reopened.
pub fn reopened_reason(actor: &str) -> String {
    format!("Promoted: the issue was reopened by a trusted login ({actor})")
}
