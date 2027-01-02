Stored formats gain optional fields: a `forge.changed` event carries an issue's `action`, a saved
owed delivery carries `issues` (number to action), and `intake.gh`'s carry has an `awaiting` map.
Records written before are still read. Restart the scheduler and `worker-github` from the same
release: an issue delivery is held open until GitHub's list of open issues agrees with it.
