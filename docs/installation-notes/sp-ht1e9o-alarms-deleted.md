# sp-ht1e9o: in-code alarms with no rule are deleted

These checks raise nothing and have no rule in their place: batched-too-long, gate-silent, hotfix,
queue-starved, session-leftover, release-skew, release-store, lock-holders, content-drift,
untagged-images, ci-spill, cold-overlap, the inbox backlog, health and mail checks, and the checkout
and dirty-cap classes of drift-check. The sccache-wedge, stranded-runs, tmp pressure and strand
checks still repair and raise nothing.

The `source-watchers` program and the `watchd` verbs `notify` and `condition` are gone. Activation
clears the held alarms these left, from `spira/retired-alarms`.

Configuration keys no longer read: `spira.notify_age`, `spira.mail_unread_age`,
`spira.release_store_slack`, `spira.untagged_images_max`, `spira.tmpfs_held_max_pct`,
`spira.psi_full_avg60`, `spira.psi_sustain_secs`, `spira.bdi_capped`, `spira.bdi_max_ratio` and
`spira.bdi_sysfs`.

`pressure-check` now asks `source-disk.series.push` for the series the alert rules read.
