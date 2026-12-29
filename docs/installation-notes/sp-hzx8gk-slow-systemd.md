# A slow systemd no longer rolls a release back

`release activate` waits up to 900 s for each answer from systemd and says on stderr what it is
waiting on. It runs `unit-ensure` with the new `--wait-for-systemd` flag, which gives that step's
`systemctl` calls the same wait; without the flag they keep the 5 s limit.

A watchdog pass that gets no reply fails with "systemd is not answering" and opens no incident.
