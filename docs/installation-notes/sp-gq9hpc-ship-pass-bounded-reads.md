- **The shipping pass reads only what it decides on, asks the store once, and its counts line gains two figures.**
  - Who: the operator reading `dwarf ship-pass` output, or anything matching its counts line.
  - The line is now `ship-pass: uploaded N, already there N, withheld N[ (cause n, ...)], files read N, bytes read N`.
  - A job whose record is in `ship/shipped` is not opened again. The pass reads the store once for the jobs it
    decides on (`spira-lc list --ids` and `spira-lc content list --id`), not one process per job. The job record
    it uploads is built from the lifecycle row alone, so its `delivery` is `null`.
  - Check: a pass with nothing new prints nothing; one that ships prints `files read` and `bytes read`.
  - If not done: nothing breaks; a matcher that expects the counts line to end after `withheld` fails.
