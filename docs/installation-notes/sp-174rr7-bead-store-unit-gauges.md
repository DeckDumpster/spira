# The unit-run listener reads SPIRA_DOLT_UNIT and pushes the bead store unit's state

`unit-run watch` now needs the config key `SPIRA_DOLT_UNIT` (already shipped under `spira/conf.d`) and pushes
`spira_store_unit_down_since` and `spira_store_unit_stopped`. Three Grafana rules in `bead-store.yaml` read them:
`spira-bead-store-unit-stuck-starting`, `spira-bead-store-unit-stopped` and `spira-bead-store-unit-stopped-no-series`.
Their runbooks are the SOPs `alarm-bead-store-unit-stuck-starting`, `bead-store-unit-stopped` and
`unit-run-listener-silent`; an installation keeps its own shelf and must carry those three.
