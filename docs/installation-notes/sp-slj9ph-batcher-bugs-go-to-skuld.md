- **Bugs the batcher and testenv file now carry Skuld's label (`SPIRA_SKULD_LABEL`), not the incident label.**
  Skuld writes each a cover sheet and a builder takes it.
  - Who: the installation's operator, once, after activating this release.
  - Check: `incident list` for open items the batcher or testenv's repeat-refused filed before; on each, give Skuld's
    label in place of the incident label and remove `delivers:action`. A repeat of the same finding lands on the old item and does not relabel it.
  - If not done: those older items stay unclaimed.
