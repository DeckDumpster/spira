# sp-xqkime: the next session goes to the account whose capacity is worth most, by how soon it expires

- The pick scores each sign-in: the share of the week left (after the sessions running on it, at its average cost) over the hours until the week resets, times `1 - exp(-room/near)` for a 5h window when its own reading has one. A sign-in whose reading has a week and no 5h window is scored on the week alone; one with no current reading gets nothing, as before. The pick's log line gives every sign-in's score and the figures behind it.
- A sign-in with no seen cost takes one session until it has one. With a session out it takes no second one when within the near-cap share of its 5h cap, or when it cannot pay for one more by its averages.
- New keys `SPIRA_ACCOUNT_WEEK_COST_PCT` (1), `SPIRA_ACCOUNT_FIVE_COST_PCT` (7), `SPIRA_ACCOUNT_NEAR_CAP_PCT` (10) and `SPIRA_ACCOUNT_AVG_SAMPLES` (20), declared in `spira.toml`'s `[spira]` table as `account_week_cost_pct` and so on.
- Stored format: `builder-use.d/<tool>` (an average per kind of session) is replaced by one file per sign-in, named for it (`<tool>:<dir>` with `/` as `%`), holding its averages and the last reading they were taken against. The old files are ignored; averages start again, which is one session per sign-in.
- The ops pane and Loom show a sign-in's average cost per session once seen. The collector publishes it as `SP_RATELIM<i>_COSTS`.
- The first ten pick lines after each activation are mailed once to the Concierge (kept in `account-picks.d/<release>`).
