# watch.backup_age

Mails the operator once when a store's last good backup, or its weekly restore drill, falls
outside its bound, and once more when every store is fresh again. The stamps are read by
`worker-host`, which the scheduler asks on each wake; the mail is sent by `worker-surfaces`.

It wakes on a change to the run directory or a store's drill directory, at the moment the first
fresh stamp turns stale, and a cadence after its last turn. A failed, late or unreadable read
decides nothing. The carry is `Ok` or `Red`; a mail lost with a failed send is not sent again.
