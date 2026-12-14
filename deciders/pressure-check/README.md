# pressure-check

Raises, each as `incident:pressure-<key>`:

- `tmp-held` while the temp directory is a tmpfs holding more than `SPIRA_TMPFS_HELD_MAX_PCT` of
  memory, its body naming what holds it by owner class;
- `tmp-free` while it has less free than the room testenv slots need (a filesystem smaller than
  that room raises nothing: it can never satisfy it).

Each condition clears once it stops standing.

`source-disk` reads the temp directory's filesystem (`SPIRA_TMP_PROBE_PATH`), memory total and
the tmpfs's top-level entries when it holds more than the share asked with. The room testenv needs
(`SPIRA_TMPFS_SHED_FREE_MIB`, default 6144) is the source's and arrives in the reading. A temp
directory that cannot be read raises and clears nothing.

Every wake also requests `sentinel-pass.host_section`, which publishes the pressure band and the
host section as the tower's conditions pass did after its checks.
