# readiness-dependents

Keeps the readiness of the records that wait on, or sit under, a record that changed. It is woken
by a change under `lifecycle/`, at most once every `SPIRA_RUNTIME_READINESS_DEPENDENTS_SECS`
seconds, and is given what the store recorded since the revision it carried: the keys that had
an event in the next slice of 10,000 revisions. With no revision yet it takes the store's head as
its baseline and judges nothing.

The records it names are judged again by `spira-lc republish-dependents --changed <ids>`, a store
call of at most 100 ids, one after another. The revision moves past them only once every call
succeeded; a call that failed or timed out leaves it where it was, and the same slice is asked
for again after the interval. A slice that read to its end is followed by another look without
waiting for a change.

A turn that moves only the revision keeps it in memory: journaling it would move the head the
next look reads, and the look would never end. After a restart it resumes from the last
journaled revision, which is the baseline or the end of the last judged slice.
