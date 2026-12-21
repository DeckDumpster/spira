# sp-h9ws2g: the per-item stall rules page

`spira-lifecycle-edge-stalled`, `spira-lifecycle-edge-stalled-no-series` and `spira-landing-stalled`
now carry `spira_page: "true"`. Reload the rules after upgrading.

`watch.transitions`, `landing-stale` and `pr-stall-check` still page beside them, so one stall can
page twice until they are removed.

To switch a rule off, set `isPaused` on it in Grafana, or add a silence on its `spira_rule`.
