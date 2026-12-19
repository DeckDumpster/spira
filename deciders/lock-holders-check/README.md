# lock-holders-check

Names what a stalled queue is blocked on. The queue is stalled when certified beads are waiting
and the later of the oldest waiting bead's certification and the last landing is
`SPIRA_QUEUE_THROTTLE_STALL_MINS` minutes old. It then files one incident
naming each held landing, gate or queue lock with the holder its locker recorded; a held lock whose
recorded holder is dead, or that has no record, is marked a leaked-lock suspect. A stall in which
every held lock is an open round's own is that round's to cut, and files nothing. The incident
stands until the stall ends, whatever later passes find held.

The certified rows, the newest landing and the open rounds are the store's facts. The branches, the
lock files and their holders and the held alarms come from `source-disk`, asked with the rows.
