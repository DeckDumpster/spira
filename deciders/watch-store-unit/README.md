# watch.store_unit

Whether the bead store unit is up. The unit's end wakes it (`SPIRA_DOLT_UNIT`, declared as a
unit key); the wake asks the observe for the unit's state, and the answer is decided against
the carry: a unit going down from anything but down mails the operator once, urgently, and holds
`watch/store-unit/all`; a unit back from down mails one note and withdraws it. With no store
installed the observe says so and nothing is sent. It arms no wake of its own. The observe is
`worker-host`'s and the mail `worker-surfaces`'s.
