# sp-owxwhb: answers are classed as law or a one-off

`resolve --ask` takes `--becomes <slug>`, `--one-off "<why>"` or `--was-governed-by <slug>`, on a chat close
or alone on an answer already recorded. New verbs: `spira-lc class-ask <id> --class <json> --actor A` and
`rule.sh case <slug> "<words>"`. An ask record gains an optional `class` field, which an older release
ignores; nothing needs migrating. A new dashboard, "Spira questions and law", is provisioned from
`spira/metrics/grafana/dashboards/asks.json`; `lc-serve` pushes its figures, so it shows nothing until that
service runs this release. A repeat files a bead for `builder` in the harness repo.
