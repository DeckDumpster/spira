# A run that only reads keeps no start

A program started by hand or a timer keeps its first entry in `<run>/<program>.asks` only with its first store call that is kept. `rc get` and `rc list` are reads and no longer count, so a run that only reads leaves no entry. Entries already written read as before.
