# sp-qphlyn: builder capacity shows every sign-in

- The ops pane's account lines are now a `CAPACITY` group, one row per entry of `persona.builder.sign_ins`, whatever its tool. A tool that is not in that list is no longer shown, even if it has a `usage_command`.
- `SP_RATELIM<i>_NAME` is the sign-in's last path component (a tool's row was named by the tool), and `_KIND`, `_OUT` and `_NOUSAGE` are new keys. Until `cockpit-collect` has run once from the new release the rows show a `?` kind.
- No configuration change.
