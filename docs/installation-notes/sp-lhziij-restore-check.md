`spira-lc admin-restore` now marks the restored store: nothing of a repository with a live item is claimed, put in a
round or published until its items' recorded commits are looked up. `world start` does that (or
`spira-lc admin-restore check --apply`): an item whose commit is missing, and every item built on it, goes back to
`READY`, and the Concierge gets the list. `spira-lc admin-restore check` reports the same and changes nothing.
