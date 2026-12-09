# brain-dirty

Holds a condition on `watch/brain-dirty/all` while a path under the wiki checkout has stayed
uncommitted longer than `SPIRA_BRAIN_DIRTY_AGE` seconds. It reads the checkout's dirty paths from
the `source-disk` program, which the scheduler asks each time it wakes, and wakes on a change to
the checkout's directories, its `HEAD` or its index, and at the moment the next young path
crosses the limit.
