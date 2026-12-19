# sp-2lc1mm: `batch_judgement_label` is removed; `spira-config unset` removes a whole section

- `spira.batch_judgement_label` is no longer a key. Remove it from `spira.toml` if present.
- `spira-config unset <section> <file>` now removes a whole table, including one this release no
  longer knows (`persona.batcher`, a retired persona's `.lane`), and its writer records. Run it
  through the tool for each leftover section.
