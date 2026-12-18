# A weekly upgrade job is filed for each repository and kind switched on in `spira.upgrades`

`spira.upgrades` is whitespace-separated `<repository>:<kind>` entries, where the kind is `nix`
(`nix flake update`) or `rust` (`cargo update`). A pair added to it gets its first job at once, and each
next one seven days after the last job of that kind landed; none is filed while one is open. Activation
sets it to `<spira repository>:nix <spira repository>:rust`, which names the repository `spira`; set it to
the name your registry gives the harness's own repository, or to `""` to file nothing. Switching another
repository on is one more entry: `spira-config set spira.upgrades "spira:nix spira:rust other:nix" <file>`.

- Who: the installation's operator, if the harness's repository is not registered as `spira`.
- Check: `spira-config get spira.upgrades` prints your entries, and a bead titled `upgrade the Nix tools`
  exists for each `nix` entry within one scheduler wake (six hours at most).
- If not done: nothing fails; no upgrade job is filed.
