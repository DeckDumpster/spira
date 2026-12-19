# sp-ndigyy: `spira-config unset` removes a key the release does not know

- `spira-config unset <path> <file>` removes any key present in the file, known to the release or
  not, and prints `removed <path>`. Run it for each key that warns "is not known to this release".
- The `batch_judgement_label` line is gone from `spira/testlib/complete.toml`.
