# Upgrade items pass lockfile-lint

A new configuration key, `SPIRA_UPGRADE_LABEL` (default `upgrade`), names the label of a weekly upgrade item. The gate's lint step now reads the gated item's labels and passes `--upgrade-item` to `spira-lint` when it carries that label; `lockfile-lint` then accepts locked-version bumps on a branch that edits no `Cargo.toml`, and says so in its output. Any other branch is refused as before. The upgrade job text also now says the fix-ups an update needs ride the item.

If your weekly job label is not `upgrade`, set the key to match.
