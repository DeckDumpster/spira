# The `packages` kind of weekly upgrade job, for a repository's Node and Python packages

`spira.upgrades` takes a third kind, `packages`: `<repository>:packages` files one weekly job that runs
the update command the repository itself declares. The declaration is `.spira/upgrade.toml` on the
repository's base ref:

```toml
packages = "uv lock --upgrade"
```

The command above is the one for a repository with a `uv.lock` and no `package.json`. A repository with
both ecosystems names one command that updates both.

Nothing is switched on by this change. For deckdumpster, after its `.spira/upgrade.toml` has landed and
the earlier kinds have landed an upgrade cleanly, add the entry to the ones already set:
`spira-config set spira.upgrades "spira:nix spira:rust deckdumpster:packages" <file>`.

- Who: the installation's operator.
- Check: a bead titled `upgrade the packages` exists for the repository within one scheduler wake (six
  hours at most).
- If not done: nothing fails. An entry whose repository declares no command files nothing and is named in
  `run/runtime-watch.log`.
