use crate::finding::Class;

/// Verbs that mutate lifecycle state outright, regardless of any flag.
pub const FORBIDDEN_BARE_VERBS: &[&str] = &[
    "close",
    "reopen",
    "claim",
    "reclaim",
    "unclaim",
    "supersede",
];

/// `update` is otherwise a metadata edit (title, body, assignee, ...) bd still owns; it only
/// becomes a lifecycle write when paired with one of these flags.
pub const FORBIDDEN_UPDATE_FLAGS: &[&str] = &["--status", "--claim"];

/// `ready` is a read, except `ready --claim`, which claims the bead it picks (sp-voip5).
pub const FORBIDDEN_READY_FLAGS: &[&str] = &["--claim"];

/// bd's global flags that take a separate value word (`bd --help`): `-C <dir>`, `--db <path>`,
/// … . Every other leading word that starts with `-` is a boolean global (`--json`, `-q`,
/// `--readonly`, …) or carries its value joined (`--db=…`, `-Cdir`), and is one word. The verb
/// is the first word after these, so `bd -C "$DB" close …` is judged as `close` (sp-voip5).
pub const BD_GLOBAL_VALUE_FLAGS: &[&str] = &[
    "-C",
    "--directory",
    "--db",
    "--database",
    "--actor",
    "--dolt-auto-commit",
    "--mem-profile",
];

/// Subcommands whose output is a lifecycle read, not a write.
pub const READ_VERBS: &[&str] = &["show", "list", "status"];

/// The finding classes the landing gate refuses (`lifecycle-guard --gate`, gate.steps): every
/// way around the lifecycle machine to a bead's state (sp-hyo5e) — a bd/bdq lifecycle write,
/// directly or through a wrapper, a verb the analyser cannot resolve, and a bd status read
/// feeding a decision.
///
/// For the Rust bd-status read (`bd-status-read`, sp-mve9i, design §3.4: bd holds content,
/// spira-lc holds state; `bd_status.rs`), every Rust decision on a work bead reads
/// `spira_store::lc_state`; a bead that is not a work bead names its kind through
/// `spira_config::nonwork`; the rule's named exceptions (the rowless controls) are argued
/// in README.md.
pub const GATE_CLASSES: &[Class] = &[
    Class::DirectWrite,
    Class::WrapperWrite,
    Class::DynamicVerb,
    Class::LifecycleRead,
    Class::BdStatusRead,
    // sp-3fue0j: a bd close from Rust, joined in the commit that routed every caller through
    // `spira-lc close`.
    Class::BdCloseRust,
    // sp-psztcc: a hold kept as a bd label, joined in the commit that moved every claim
    // predicate and writer onto the row's hold.
    Class::HoldLabel,
    // sp-swh8b8: a bd reopen (or claim-clearing assign) from Rust, joined in the commit that
    // routed every caller through `spira-lc reopen`.
    Class::BdReopenRust,
    // bd's status for a bead the control plane owns is written by reconcile-content alone.
    Class::BdStatusWrite,
];
