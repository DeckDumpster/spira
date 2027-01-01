# sp-4lopmh: a machine that handed Spira over can receive it again

- New verbs: `spira-move handover` and `lc-backup.sh heads`. The failover runbook's step 1 now runs
  `spira-move handover` after the two uploads.
- A machine left before this release has no record of a handover, and `spira-move arrive` refuses it. The
  runbook's "To go back" says what to run on it.
