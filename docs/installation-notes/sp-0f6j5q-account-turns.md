# sp-0f6j5q: accounts with plenty left take turns

- Among the sign-ins that may carry a session, one has plenty when, after the sessions running on it, the share of its week left is at least the share of the week still to run, and at least `SPIRA_ACCOUNT_PLENTY_FIVE_PCT` of its 5h window is left, where it has one. Those with plenty take turns: fewest sessions running, then longest since it was last given a session of that rune. With none, the highest score decides, as before.
- New key `SPIRA_ACCOUNT_PLENTY_FIVE_PCT` (25), declared in `spira.toml`'s `[spira]` table as `account_plenty_five_pct`.
- Stored format: `account-turns.d/<rune>` in the run directory, with `.<rune>.lock` beside it.
