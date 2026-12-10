# red-tracker-close

Closes a red tracker whose every fix has landed. A bead carrying `SPIRA_RED_TRACKER_LABEL` whose row
is live and that blocks on at least one bead, each of them LANDED, is closed with a reason naming the
fixes. With no label set it does nothing. The rows of the fixes that are not live are read by id; the
ids are asked for from what the last turn saw, so a tracker whose fixes landed is decided one turn
after it first shows. It decides nothing while a read fails.
