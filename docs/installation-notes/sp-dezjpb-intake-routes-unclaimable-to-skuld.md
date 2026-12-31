- **An item no rostered persona takes is now filed under Skuld's label (`SPIRA_SKULD_LABEL`), not the incident label.**
  The landing stall files no item; Grafana's `spira-landing-stalled` reports it.
  - Who: the installation's operator, once, after activating this release.
  - Check: `incident list` for open items filed before under the incident label alone (a base red, a gate or landing-pass finding, a
    failed unit, a reviewer removal with no persona's label); on each, give Skuld's label in place of the incident label and remove
    `delivers:action`. A repeat of the same finding lands on the old item and does not relabel it.
  - If not done: those older items stay unclaimed.
