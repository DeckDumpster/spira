`incident supersede-red` (run after a green round) no longer closes every open round-red item. One whose
mender judged it flaky stays open until someone finishes or closes it, and one a builder holds (`WORKING`)
is left untouched. `spira-lc close --actor incident` now refuses a `WORKING` work bead. A filing that carries a flaky verdict adds the label `mender-flaky`. No
configuration changes.
