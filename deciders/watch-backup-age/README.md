# watch.backup_age

Mails the operator each time a store's last good backup, or its weekly restore drill, newly falls
outside its bound, and once more when every store is fresh again. The mail goes out under a halt. The stamps are read by
`worker-host`, which the scheduler asks on each wake; the mail is sent by `worker-surfaces`.

It wakes on a change to the run directory or a store's drill directory, and at the moment the first
fresh stamp turns stale. A failed, late or unreadable read
decides nothing. The carry is `Ok` or the stores already mailed about; a mail lost with a failed send is not sent again.
