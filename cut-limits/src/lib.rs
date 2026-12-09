//! etcd v3's request limits, and the largest round that fits them.

/// etcd's default `--max-txn-ops`, applied to each branch and to the compares.
pub const MAX_TXN_OPS: usize = 128;
pub const MAX_TXN_COMPARES: usize = 128;
/// etcd's default `--max-request-bytes` (1.5 MiB).
pub const MAX_REQUEST_BYTES: usize = 1_572_864;

/// Ops on the larger branch of a round's cut of `members`: each member's lifecycle and delivery
/// put, its gate when the step moves it, and its history entry; the round, its id index and its
/// history entry; then the events and request keys the contract adds. A landing moves every
/// member's gate, so the bound counts one for each.
pub const fn cut_ops(members: usize) -> usize {
    4 * members + 5
}

/// Compares a cut makes: each member's record, delivery and gate, the round's key and its id
/// index absent, and each blocker gate it re-checks.
pub const fn cut_compares(members: usize, gates: usize) -> usize {
    3 * members + 2 + gates
}

/// Whether a cut of `members` comparing `gates` blocker gates fits both limits.
pub const fn cut_fits(members: usize, gates: usize) -> bool {
    cut_ops(members) <= MAX_TXN_OPS && cut_compares(members, gates) <= MAX_TXN_COMPARES
}

/// The most members one round may hold: every cascade on a round (cut, promote, settle,
/// abandon) writes at most a cut's ops, so a round no larger than this is always writable.
pub const MAX_CUT_MEMBERS: usize = {
    let mut n = 0;
    while cut_fits(n + 1, 0) {
        n += 1;
    }
    n
};

/// The blocker gates a cut at the member cap may still compare.
pub const MAX_CUT_GATES: usize = MAX_TXN_COMPARES - cut_compares(MAX_CUT_MEMBERS, 0);
