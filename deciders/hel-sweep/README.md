# hel.sweep

Each `spira/*` branch's fate, one repository at a time. A wake asks for the observe of the first
registered repository, handed the resume cursor of each; its snapshot is judged branch by branch
with the rules of `src/rules.rs` (which the `hel` binary's own sweep reads too) against the live rows holding an ask, which the store lists for the
decider. A branch whose content is on the base, or that another PR landed, is sent (and its row
closed once the leg ends clean); a superseded one is reaped or has its worktree freed; one with no
bead or a terminal row is archived under `refs/archive/` and then sent; an orphaned worktree is
freed. A failed act is not asked again while the branch's tip, row state and land ref stand. A
pass walks the repositories in turn, prunes each when its acts are in, and stops issuing effects
at its budget end. `src/decide.rs` is the contract's side; `src/lib.rs` is the machine.
