//! Every effect the intake has outside its own arguments, as a trait (DESIGN.md §5):
//! `bd`, `mail`, the incident rows, the repository map and the clock. `real.rs` implements them against the
//! host; unit tests implement them as fakes so the orchestration in `run.rs` is testable
//! without a database.

use crate::decide::{BeadRow, Scope};
use spira_config::fact_kind::{self, FactKind};
use spira_store::incident::{Payload, Recorded, Row};

/// The control store's unfiled incidents (`spira-lc incidents`). Each call is one store call.
pub trait Rows {
    /// Upserts the payload's row and answers its key.
    fn raise(&self, payload: &Payload) -> Result<String, String>;
    /// Takes the row to file it; `Err` names the state that refused the claim.
    fn claim(&self, key: &str, by: &str, for_secs: i64) -> Result<Row, String>;
    fn record(&self, key: &str, outcome: &Recorded) -> Result<(), String>;
    /// Makes refused and unread rows pending, only `key`'s when named; answers how many.
    fn retry(&self, key: Option<&str>) -> Result<usize, String>;
    /// Every unfiled incident with its key, oldest first.
    fn list(&self) -> Result<Vec<(String, Row)>, String>;
}

pub trait Bd {
    /// The unfiled incidents of the store this `Bd` writes to.
    fn incident_rows(&self) -> Box<dyn Rows + '_>;

    /// The incident beads in `scope` — bd's `list --all [--label <label>] [--closed-after
    /// <date>] --json` for the content, each bead's state from its lifecycle row (sp-jgjvh:
    /// incident beads are work beads; bd status is never read). Err when bd or the lifecycle
    /// machine could not be reached (distinct from an empty Ok(vec![]), a real "nothing").
    /// `external_ref` keeps only beads whose `external_ref` equals it.
    fn list(
        &self,
        db: &str,
        scope: Scope,
        label: Option<&str>,
        closed_after: Option<&str>,
        external_ref: Option<&str>,
    ) -> Result<Vec<BeadRow>, String>;

    /// Drops `id`, whose condition has ended; `evidence`'s first line names the outcome. Refused
    /// for one a session holds.
    fn close(&self, db: &str, id: &str, evidence: &str) -> Result<(), String>;

    /// `bd -C db create <title> --type T --priority P --labels L --external-ref R
    /// --body-file -` (payload on stdin) -> the new bead id.
    #[allow(clippy::too_many_arguments)]
    fn create(
        &self,
        db: &str,
        title: &str,
        kind: &str,
        priority: &str,
        labels: &str,
        external_ref: &str,
        body: &str,
        actor: Option<&str>,
    ) -> Result<String, String>;

    fn label_add(&self, db: &str, id: &str, label: &str) -> bool;
    /// Puts a persona's partition label on an existing item; `Err` is what the refusal said.
    fn label_owner(&self, db: &str, id: &str, label: &str) -> Result<(), String>;
    fn label_remove(&self, db: &str, id: &str, label: &str) -> bool;
    fn label_list(&self, db: &str, id: &str) -> Vec<String>;
    fn note(&self, db: &str, id: &str, text: &str) -> bool;
    /// `spira-lc reopen <id> <cause>`: the machine's return-to-rework.
    fn reopen(&self, db: &str, id: &str, cause: &str) -> bool;
    /// `bd -C db dep relate <a> <b>`: a bidirectional see-also link (sp-nmlna: a fresh
    /// incident to the terminal one it recurs).
    fn relate(&self, db: &str, a: &str, b: &str) -> bool;
    /// `bd -C db duplicate <id> --of <survivor>`.
    fn duplicate(&self, db: &str, id: &str, survivor: &str) -> bool;
    /// The non-terminal bead a terminal `id` was superseded by (its `supersedes` dependency),
    /// None when it names none or the successor's row is terminal or absent.
    fn live_successor(&self, db: &str, id: &str) -> Option<String>;
    fn show_closed_at(&self, db: &str, id: &str) -> Option<String>;
    fn show_created_at(&self, db: &str, id: &str) -> Option<String>;
    /// A cheap reachability probe (`bd list --limit 1`) — used to distinguish "no open
    /// incident" from "the database could not be reached" when the dedup scan is empty.
    fn reachable(&self, db: &str) -> bool;
    /// One attempt-history fact in the lifecycle event log (`spira-lc fact add`), true when written.
    fn fact(&self, id: &str, kind: FactKind, cause: &str) -> bool;
    /// How many facts of `kind` the log holds for `id`; None when it could not be read.
    fn fact_count(&self, id: &str, kind: &str) -> Option<usize>;
}

/// The recurrence counter (`bump_recur`/`recurs_of`): `recurred` facts in the lifecycle event log.
pub fn bump_recur(bd: &dyn Bd, id: &str, cause: &str) -> bool {
    bd.fact(id, fact_kind::RECURRED, cause)
}

/// `None` means the log could not be read and the count is genuinely unknown (blind), never 0 —
/// law-absence-needs-a-positive-control (sp-39yd3).
pub fn recurs_of(bd: &dyn Bd, id: &str) -> Option<u32> {
    bd.fact_count(id, fact_kind::RECURRED.as_str())
        .map(|n| n as u32)
}

pub trait Mailer {
    /// `mail send operator --from "Incident <incident@spira>" --subject S --kind
    /// question --default D`, body on stdin. True on success.
    fn send_operator_question(&self, subject: &str, default: &str, body: &str) -> bool;
}

pub trait Clock {
    fn now(&self) -> i64;
}
