//! The Hel's rules (DESIGN.md §2), which the `hel` binary's own sweep reads too: every `spira/*` branch gets exactly one
//! disposition, and only a branch whose every change the base already holds is ever deleted.

/// One branch's disposition: what may happen to it, and why. Decided by reading only —
/// no ref, worktree or label is touched deciding it (UC-landed-audit-reaping-16).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Disp {
    SendContentLanded,
    SendOtherPr,
    ReapSupersededSafe,
    ReapSquashMerged,
    KeepUnlanded,
    OrphanNoBead,
    /// The lifecycle row is terminal and the base lacks the branch's work: nothing will
    /// ever land it, so it is parked under refs/archive, never left to stand or deleted.
    ArchiveTerminal,
}

impl Disp {
    /// The shell's `<VERB> <CODE>` spelling (send_disposition's own output).
    pub fn code(self) -> &'static str {
        match self {
            Disp::SendContentLanded => "SEND content-landed",
            Disp::SendOtherPr => "SEND other-pr",
            Disp::ReapSupersededSafe => "REAP superseded-safe",
            Disp::ReapSquashMerged => "REAP squash-merged",
            Disp::KeepUnlanded => "KEEP unlanded",
            Disp::OrphanNoBead => "ORPHAN no-bead",
            Disp::ArchiveTerminal => "ARCHIVE terminal",
        }
    }
}

/// The facts a disposition reads, each asked only when the rules reach it: the forge is asked
/// after every local check has said no. The live sweep answers from git and the world; the
/// scheduler's `hel.sweep` answers from its snapshot.
pub trait Facts {
    fn content_on_base(&self) -> bool;
    fn has_bead(&self) -> bool;
    fn superseded(&self) -> bool;
    fn ahead(&self) -> Option<u64>;
    fn merges_clean(&self) -> bool;
    fn terminal(&self) -> bool;
    /// The bead carries the submitted label, or its lifecycle row is past the builder.
    fn submitted(&self) -> bool;
    fn tip(&self) -> Option<String>;
    /// The merged PR's head for the branch (the network call).
    fn pr_merged_tip(&self) -> Option<String>;
    fn landed(&self) -> bool;
    fn cherry_unapplied(&self) -> bool;
    fn landed_by_subject(&self) -> bool;
}

/// The rules of send_disposition, in order, over [`Facts`].
pub fn judge(f: &dyn Facts) -> Disp {
    if f.content_on_base() {
        return Disp::SendContentLanded;
    }
    let has_bead = f.has_bead();

    // A SUPERSEDED BEAD'S BRANCH: its work landed under the successor's id. While the item is
    // open it keeps everything. The edge is a claim, not a proof — reap only when merging it
    // would conflict (nothing of its own is missing from the base), or when it carries nothing.
    if has_bead && f.superseded() {
        if !f.terminal() {
            return Disp::KeepUnlanded;
        }
        if f.ahead() != Some(0) && f.merges_clean() {
            return Disp::ArchiveTerminal;
        }
        return Disp::ReapSupersededSafe;
    }

    // SQUASH-MERGED: a merged PR whose head is still the branch tip captured every commit.
    // The network call, reached only here.
    if has_bead && f.submitted() {
        let tip = f.tip();
        if let Some(pr) = f.pr_merged_tip() {
            if !pr.is_empty() && tip.as_deref() == Some(pr.as_str()) {
                return Disp::ReapSquashMerged;
            }
        }
    }

    // LANDED BY OTHER PR: the lifecycle record says the bead LANDED (`spira-lc state`, the one
    // record — never a commit-subject search) — but that landing may be about a PRIOR push of
    // this branch, so every commit unique to it must already be on the base (git cherry), or
    // this would delete work under a LANDED that is true about the past. A branch whose proof
    // fails is archived, not kept: the commits stay reachable at refs/archive.
    if has_bead && f.landed() {
        if f.cherry_unapplied() && !f.landed_by_subject() {
            return Disp::ArchiveTerminal;
        }
        return Disp::SendOtherPr;
    }

    if has_bead {
        if f.terminal() {
            return Disp::ArchiveTerminal;
        }
        return Disp::KeepUnlanded;
    }
    // No bead, and not an ancestor (that one was sent at the first check): real commits
    // with no owner to land them — archived, never plain-deleted.
    Disp::OrphanNoBead
}

/// A merge that only brings another item's tip in: the claim's stacked base, or `work stack-on`.
pub fn is_stack_merge(subject: &str, id: &str) -> bool {
    subject.starts_with("stacked base: merge ")
        || subject
            .strip_prefix(id)
            .and_then(|rest| rest.strip_prefix(": stack on "))
            .and_then(|rest| rest.split_once(" at "))
            .is_some_and(|(sibling, tip)| {
                !sibling.contains(' ')
                    && !tip.is_empty()
                    && tip.chars().all(|c| c.is_ascii_hexdigit())
            })
}

/// `subjects` is non-empty and every line is a stack merge.
pub fn only_stack_merges(subjects: &str, id: &str) -> bool {
    !subjects.trim().is_empty() && subjects.lines().all(|l| is_stack_merge(l, id))
}

/// A content-landed branch with commits, none of them the bead's own work, is kept: an empty
/// diff is not evidence of landing. A terminal row's branch of only stack merges records no
/// landing, so it needs none.
/// Each fact is asked only when the ones before it have not settled the answer.
pub fn needs_evidence(
    ahead: u64,
    terminal: bool,
    has_own_commit: impl FnOnce() -> bool,
    only_stacked_base: impl FnOnce() -> bool,
    base_names: impl FnOnce() -> bool,
) -> bool {
    ahead > 0 && !has_own_commit() && !(terminal && only_stacked_base()) && !base_names()
}

/// Whether the sweep keeps a content-on-base branch. An open item's tip or tree equalling the
/// base is not evidence: the land ref must name it, or hold the commits it was handed on with.
pub fn keeps_content_landed(
    f: &dyn Facts,
    has_own_commit: impl FnOnce() -> bool,
    only_stacked_base: impl FnOnce() -> bool,
    base_names: impl FnOnce() -> bool,
) -> bool {
    let ahead = f.ahead().unwrap_or(0);
    if f.has_bead() && !f.terminal() {
        return !(ahead > 0 && f.submitted() && has_own_commit()) && !base_names();
    }
    needs_evidence(
        ahead,
        f.terminal(),
        has_own_commit,
        only_stacked_base,
        base_names,
    )
}
