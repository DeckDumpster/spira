# The store keeps a week of landings

The landed list now holds seven days of landings, each with its repository, under a new cursor
(`landed/week-cursor`). After the release it fills from the audit log, a few hundred landings at a time.
Until it has caught up, `spira-lc ops-view ops_recent` and `ops_landed` answer "the landed list is filling",
and the ops pane names that source and shows the figures it last read, or `?`. The old `landed/cursor` key is
left behind and nothing reads it.
