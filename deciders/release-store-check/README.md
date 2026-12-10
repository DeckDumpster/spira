# release-store-check

Raises `incident:release-store-growth` while the release store holds more release trees than
`SPIRA_RELEASES_KEEP` plus `SPIRA_RELEASE_STORE_SLACK`: prune is not keeping up. The condition
clears, and the beads it filed close, once the count is back within the limit.

`source-disk` counts the store's release trees (forty-hex directories under `SPIRA_RELEASES`). A
store it cannot read, or none configured, raises and clears nothing.
