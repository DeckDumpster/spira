# The dependency list and the `.sh` program names are gone

- `spira-config deps` is removed; `flake.nix` names the tools. `spira-config require <bin>...` is what `spira_require` now calls.
- `world.sh`, `dwarves.sh`, `slay.sh` and `mail.sh` are no longer in a release. Call `world`, `dwarves`, `slay` and `mail`.
- A dwarf session is refused `slay` and every `world` call except `world`, `world status`, `world --help` and `world -h`.
- `release bind` refuses a tarball packed before this change; bind it with the `release` program it carries.
