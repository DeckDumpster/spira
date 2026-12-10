# throttle-check

The queue's admission gate. It counts the certified beads whose branch still stands and whose tip
is not yet on the land ref, and sets the throttle stamp when the count reaches
`SPIRA_QUEUE_THROTTLE_DEPTH_AT` while landings are still draining (the last one under
`SPIRA_QUEUE_THROTTLE_STALL_MINS` minutes ago). A queue that is deep and not draining is a fault,
not a load: it files an incident and does not throttle. The stamp comes off when the count falls
below `SPIRA_QUEUE_THROTTLE_RELEASE_AT`, and `SPIRA_QUEUE_THROTTLE_OVERRIDE=off` takes it off at once.

The certified rows and the last landing arrive as the store's facts. Which branches exist, whether
each tip is on the land ref, whether the stamp is there and which alarms the intake holds come from
`source-disk`, asked with the rows. The stamp, its topic and the incidents are requests the
scheduler runs; a source that does not answer raises and changes nothing.
