# sp-tw63b6: a boxed tool's usage is read in its box, once per window, before a session starts

- Set the usage command of every tool a rune lists in `sign_ins`; `spira-config validate` now refuses a listed tool without one and names the command:

      spira-config set tool.<name>.usage_command '["<program>", "usage", "--json"]' "$SPIRA_TOML"

  For `agy` that is `["agy", "usage", "--json"]`. The command runs inside the tool's box with the sign-in as its `HOME`, with the box's declared addresses as the only network. It is never run on the host.
- Before a boxed session starts its tool, the box makes the call, at most once per `usage_window_secs` across every box. A used-up quota, or a reading that cannot be had (the call failed, was unreadable, or the last reading has run out), starts no tool: the item goes straight back with no hold and no attempt charged, and the item's note and the log give the reason. A used-up or unreadable sign-in is not put out of rotation and sends no mail.
- A failed call keeps the tool's own first line of error with the reading; no other start in that window goes ahead on the older figure, and the host's pick gives that sign-in no builder until a later window's call succeeds.
- New run-directory state: `tool-usage.d/<tool>:<sign-in>` (the reading) and `.attempt` / `.reader` files beside it (the window locks), one per sign-in. A reading kept under the old per-tool name is not read; the first reading is taken again.
- When a pick finds no current reading for a listed tool, it starts `dwarf usage-reader <tool>:<sign-in>` in the background: a box that makes the call and nothing else, at most once per window. Nothing waits for it.
- A registered executor's box makes no usage check; a tool run only there has no reading and gets no builder.
