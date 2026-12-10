# pressure-check

Raises, each as `incident:pressure-<key>`:

- `tmp-held` while the temp directory is a tmpfs holding more than `SPIRA_TMPFS_HELD_MAX_PCT` of
  memory, its body naming what holds it by owner class;
- `tmp-free` while it has less free than the room testenv slots need (a filesystem smaller than
  that room raises nothing: it can never satisfy it);
- `psi-io` and `psi-memory` once PSI `full avg60` has stood at or above `SPIRA_PSI_FULL_AVG60`
  for `SPIRA_PSI_SUSTAIN_SECS`.

An io stall that progressing build, gate and landing units wrote most of since the last pass (and
at least a MiB) is accounted for: nothing new is raised and one already raised is not cleared.
Counters older than the sustain window explain nothing. Each condition clears once it stops
standing.

`source-disk` reads the temp directory's filesystem (`SPIRA_TMP_PROBE_PATH`), memory total, the
tmpfs's top-level entries when it holds more than the share asked with, the PSI files under
`SPIRA_PSI_DIR`, and each unit cgroup's written bytes against the host's. The room testenv needs
(`SPIRA_TMPFS_SHED_FREE_MIB`, default 6144) is the source's and arrives in the reading. Nothing
readable at all raises and clears nothing.

It carries the last pass's write counters, which `run/conditions/io-writers.state` held. A pass
that only moves the counters is not journaled; one where a unit came or went or a counter started
over is.

Every wake also requests `sentinel-pass.host_section`, which publishes the pressure band and the
host section as the tower's conditions pass did after its checks.
