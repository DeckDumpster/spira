# lifecycle.section

Keeps the store's `lifecycle` section from going stale. A wake asks the store to publish it, as a
probe: the store gates the write itself, so most answers say it did not, and none is journaled.
The answer says when to ask again: a minute short of the store's maximum age after a publish, or
that far from the section's age when a skip names one, and never sooner than the cadence. A
failed, refused or lost publish is asked again a cadence on. The first publish answered is carried;
a steady store changes nothing after it. `src/lib.rs` is the decision; the row's runner in
the scheduler runs it as a store call.
