# reconciler-flow fixtures

## `bead-stage-20261127.ndjson`

A recorded slice of the metrics store's `bead-stage` family, heartbeats and refused-to-apply flags included, ending at a morning on which a dwell page was sent while the gate had not slowed. The tests judge it at that page's instant, `1795794263` (2026-11-27T15:44:23Z).

15,896 rows, 2026-11-26T14:44:27Z to 2026-11-27T15:44:05Z.

### Capture

```sh
SPIRA_TSD_NOW=1795794263 SPIRA_METRICS_ENDPOINT=<METRICS_ENDPOINT> SPIRA_RUN=<RUN> tsd-read rows bead-stage 25
```

`tsd-read` is the installed release's; the two values come from `spira-config export --sh`. The command bounds only the start of the slice, so the output was cut to rows with `ts <= 2026-11-27T15:44:05Z`, the last row the store held when the page was replayed.

### Fields and anonymisation

Only `ts, machine, key, event, from_state, to_state, seq, applied` are kept, each as recorded except `key`. The rules are those of `sim/fixtures/replay/MANIFEST.md`, with every key mapped through one table, so equal keys stay equal across machines:

- Bead ids are `b-<n>`, keeping a dotted child's suffix.
- Batch ids are `repo-<x>-<their timestamp>`; `repo-a` is the home repo. The letters are this file's own and need not match the replay slices'.
- Every other key is `k-<n>`.

The real-to-anonymised table is not in this repository.
