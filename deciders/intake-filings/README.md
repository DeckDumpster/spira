# intake-filings

Turns the filings product hosts leave in their outbox into builder beads: one bead for each host
and class, filed when none is open and appended to when one is, then the file acknowledged on the
host. A wake asks for the observe (`intake.filings.observe`, a request the host worker answers
over ssh); the store's live items arrive as a declared fact and say which carried beads are open.
From the answer it asks for each filing's `file` or `append`, and for the `ack` of a filing whose
apply is recorded; an apply is carried in flight until it answers, and an ack is asked once, so
no filing is applied twice. A failed apply alarms as a condition on the host's topic and is asked
again a cadence on. `src/lib.rs` is the decision.
