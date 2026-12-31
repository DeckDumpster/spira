- **A mender of a GitHub batch is given the run's failed steps, and `work mender rerun` refuses there at once.**
  The failure spec gains a `github` key (`tests`, `sent_back`).
  - Who: nobody has to act.
  - Check: the spec a mender's item names holds `Failed step:` in its `output`.
  - If not done: nothing breaks; a spec written before has no `github` key and reads as a local round's.
