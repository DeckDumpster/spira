# Registered Concierge profiles

A site can run further Concierge sessions in the cockpit, each on a provider program it supplies.

- New config table `[concierge.<name>]` with `provider = ["/absolute/program", ...]`. `concierge` is the built-in Claude profile and cannot be registered. Nothing changes for a site that registers none.
- Spira runs the provider with the verbs `identity`, `status`, `inspect <session>`, `resume [session]`, `start-with-handoff <file>`, `confirm <session> <seconds>` and `stop`, each answering one JSON object on stdout.
- `ensure-cockpit up` gives each profile a window `profile-<name>` of its own (linked into `cockpit`); a live pane is left as it is.
- `ensure-cockpit rotate` and `cockpit-remote rotate` take `--profile <name>` and `--request <key>`; running a rotation again with the same key returns or follows the rotation it started. Rotation records gain `generation` and `request` fields; older records still read.
- A profile keeps its notes, handoff and rotation record under `<run>/concierge-profile-<name>/`.
