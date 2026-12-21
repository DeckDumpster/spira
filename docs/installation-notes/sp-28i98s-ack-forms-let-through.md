# sp-28i98s — the amendment hook lets through more forms of `work ack`

While an amendment is pending, `dwarf-amend-block.sh` now also lets through `work ack` with its flag before or after the id, with output redirected (`2>&1`, `>/dev/null`) or piped to `tail`, `head`, `cat` or `wc`, and `work help ack`. Everything else is still refused; a refused `work ack` says what to remove and the command to run alone. No action needed beyond updating the harness.
