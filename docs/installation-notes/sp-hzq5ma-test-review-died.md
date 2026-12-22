# A test review that died begins again

A review record gains a `sessions` count (absent means 1) and an ended-by of `died`. Records already
saying "running" past `cutoff_secs` plus 60 s are ended as died by the next reader, and their review
begins again, up to 3 sessions per tip. The gate pushes `test_review_seconds`, `test_review_died`,
`test_review_out_of_form` and `test_review_cut`; the gate-tooling dashboard shows them. A tip whose
third session dies is returned to its builder and mailed once to the Concierge, so `mail` must be on
the gate's PATH.
