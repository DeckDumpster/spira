# A test review's cutoff applies to each step

A review record gains `asks` (when each ask started) and `preparations` (seconds each session spent
preparing). `SPIRA_TEST_REVIEW_CUTOFF_SECS` now bounds each ask on its own; preparing has no share in
it and dies only 60 s past the same figure. The process the landing pass starts may run for three
cutoffs plus two minutes. The gate pushes `test_review_preparing_seconds`, `test_review_seconds` no
longer includes preparing, and the gate-tooling dashboard shows both. Existing records stay as they are.
