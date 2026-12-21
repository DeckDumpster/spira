# sp-kf7rlw: builders are spread by room, and a used-up quota is a reading

- The pick of a sign-in ranks by sessions of room (free share of the tighter window divided by what a session of that kind has used), less the builders running on it. A sign-in with less than a session of room is not picked; with none able to carry a builder no session starts and no item is claimed.
- New run-directory state: `builders-running.d/` (one file per live builder process per sign-in) and `builder-use.d/<tool>` (the measured use per session). Both are rebuilt by use; until a kind has been measured a seed share is used.
- A session that ends on a tool's own "quota reached" line after making calls no longer takes the 30-minute no-progress hold. The item goes back unchanged, no attempt charged, and the sign-in's reading says it is used up until the reset (`account-reading.d/<key>`, or `tool-usage.d/<tool>` for a tool with a `usage_command`). A listed Claude sign-in is recorded the same way instead of a capacity pause.
- A used-up tool's `usage_command` is not run until its reset.
- New optional `[tool.<name>].quota_window_secs` (default 18000): the quota's length when the message gives no reset time.
- The ops pane's and Loom's CAPACITY rows show a used-up sign-in as `USED UP · probe <time>`; a tool with no usage command shows a reading once one is recorded.
