//! The five topic families the bridge publishes, and nothing else:
//! `two-plane` exempts this file's topic names, so no record key belongs here.

pub(super) use spira_pub::topics::bead_state as state;

pub(super) fn sessions(id: &str) -> String {
    format!("bead/{id}/sessions")
}

pub(super) const INCIDENTS: &str = "incident/";

pub(super) fn incident(seg: &str) -> String {
    format!("{INCIDENTS}{seg}")
}

pub(super) const ASKS: &str = "ask/";

pub(super) const REWORKS: &str = "rework/";

pub(super) fn rework(repo_segment: &str, id: &str) -> String {
    format!("{REWORKS}{repo_segment}/{id}")
}

pub(super) fn ask(id: &str) -> String {
    format!("{ASKS}{id}")
}
