# hel.reap_terminal

Removes the checkouts and scratch directories left under the run directory by finished beads. It
runs at its calendar slot, with a deterministic jitter below the configured bound. A wake asks the
host program for the names it finds; the next turn is handed their lifecycle rows as a fact and asks
for the scan with them. A checkout with a repository is removed through git and the repository
pruned once the last removal answers; one with none is removed as scratch. A checkout with a live
holder, or whose holders cannot be read, is never asked. The program's side is
`worker-housekeeping`'s `hel_reap`.
