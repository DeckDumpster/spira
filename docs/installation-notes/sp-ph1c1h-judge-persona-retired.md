# sp-ph1c1h: the Judge persona is retired; the mender judges a forge red

- The `batcher` rune and the `batch-judgement` lane are gone, and nothing reads the
  `batch_judgement_label` config key (`SPIRA_BATCH_JUDGEMENT_LABEL`) any more; its declaration is
  removed in a later release, once this one is in effect. Delete `[persona.batcher]` from
  `spira.toml`. Open beads carrying the
  `batch-judgement` label have no persona to claim them: close or relabel them.
- `batcher judgement-ci` is gone. A `queue.forge` red that no member's diff explains files a mender
  bead for each red suite, whatever the number of members.
- A forge batch's open record carries `mender=<bead ids>` where it carried `judgement=<bead id>`.
  A `judgement=` an older release wrote is ignored: the next verdict on that red files menders.
