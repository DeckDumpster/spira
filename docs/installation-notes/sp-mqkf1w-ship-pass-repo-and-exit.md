# sp-mqkf1w: the shipping pass reads an item's repository from its labels, and fails when it can ship nothing

`dwarf ship-pass` reads the repository from the `repo:<name>` label in `spira-lc content show <id> --json`
(an item with no such label ships under `SPIRA_HOME_REPO`). A pass that had candidates, shipped none, and
refused every one for the same reason exits 1, so the scheduler records its `spira-ship-pass-*` unit as failed.
A pass with nothing to ship still exits 0.
