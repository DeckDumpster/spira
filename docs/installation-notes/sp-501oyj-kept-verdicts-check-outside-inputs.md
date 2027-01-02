- **A kept gate verdict is repeated only while what it read outside the tree is unchanged.** A step now
  prints `gate-input` lines, which kept reds, passes and fences passes record; `sop` has a new verb,
  `alert-runbooks --shelf <slug>...`, which the gate runs before it repeats one. See "Outside inputs" in
  `gate/README.md`.
  - Who: nobody. Verdicts kept by the previous release were reached under another harness and are not reused.
  - Check: submit an unchanged red tip twice; the second answers `repeated, not re-run`.
  - If not done: nothing to do.
