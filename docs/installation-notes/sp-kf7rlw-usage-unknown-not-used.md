# sp-kf7rlw: a sign-in with no usage reading takes no builder

- A tool listed in `sign_ins` must declare `usage_command` in its `[tool.<name>]` section. Without one, or when the call fails or answers something unreadable, the sign-in is not used, even when it is the only one listed. The pick's log line and the ops pane say `usage unknown, not used`, with the reason.
- A start with no current reading for a tool waits for its first usage call (up to 25 seconds) before picking.
- A Claude sign-in's last reading stays in use until its window resets; an account that has never run may start one session.
- A builder cut off by a used-up quota goes back to the queue with no hold and no attempt charged; the sign-in's reading records the reset and one probe follows it.
