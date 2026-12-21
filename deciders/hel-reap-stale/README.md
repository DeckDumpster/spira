# hel.reap_stale

Removes the worktrees whose bead is finished, and those no bead names once idle past the window. A wake asks the
host program for a listing of the trees that have no holder; the next turn is handed the lifecycle
rows of those trees as a fact and asks for the scan with them. Each tree `src/rules.rs` judges stale
is asked to be removed, and a repository that lost one is pruned once. A tree with a live holder, or
whose holders cannot be read, is never asked. The program's side is `worker-housekeeping`'s `hel_reap`.
