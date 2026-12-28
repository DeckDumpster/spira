# Three settings and verdicts that could hold an item for good

- An empty `round_vm_state_dir` now means `<run>/round-vm`, as `doctor` already read it. Before, a landing
  round kept its state relative to the working directory of the scheduler's service. An installation that ran
  with it empty can delete `.pulled-*`, `executor-owed*` and `host-round.lock` from that directory.
- `doctor` fails when two or more repositories are registered and `identity_projects` or `wiki` is not set, or
  names no directory. The pre-landing screen holds every item then; it now logs why.
- An item submitted with no change is settled by the next cut: landed when a commit on the landing ref names
  it, else returned to its dwarf. Items already waiting that way are settled on the first cut after the upgrade.
