# sp-1nxsfc: the czar, groomer, Mimir and warden are retired

The four personas, their binaries, runes, trigger tasks, lanes, keys and displays are gone. Nothing starts them.

## What the operator's `spira.toml` drops

- The `[persona.czar]`, `[persona.groomer]`, `[persona.mimir]` and `[persona.warden]` sections, and the four names in
  `spira.runes` (`spira-config unset persona.<name>` removes a section).
- `groom`, `czar-trigger` and `mimir-sweep` from any repository's `lanes`. An entry naming one loads with a warning
  and is dropped. The lanes left are `plan`, `incident` and `spike`; `develop` and `self` expand to those three, `consume` to `plan`.
- Every key the release's `spira/config-delta.d/sp-1nxsfc.toml` lists under `removed`: the `czar_*`, `czar_stage_*`,
  `groom*`, `mimir_*` and `runtime_trigger_{groom,mimir,warden}_secs` keys, `groomer_label` and `warden_label`. They
  are also recorded in `spira-config/src/retired_keys.rs`. The fixture `spira/testlib/complete.toml` still carries
  their lines; they go in the second step, once a release has run without them.
- The `czar` scoped-stop lane no longer exists; the lanes are `claims, rounds, publish, land, dwarves, heimdall,
  remedies`. A stop already recorded under `czar` names a lane nothing reads, so lift it with `world stop`.
- The release's delta removes only keys, not the persona sections: removing those is the Concierge's step, after this
  lands.

## Executor verbs and commands

- `czar-pass`, `groomer` and `mimir-trigger` are no longer built or installed; `spira/czar-fence.sh` and the
  `czar-fence` verb of `bead` are gone, and so are the queue's fence and the `SPIRA_CZAR_STAGE_*` keys.
- The scheduler's `trigger.groom`, `trigger.mimir` and `trigger.warden` tasks are gone.
- `work` loses `groom`, `groom unpoison`, `groom triage-poison`, `groom deadlocked`, `fence`, `pass-done`,
  `close-other`, `label-add`, `label-remove`, `dep-add`, `relate`, `reopen` and the verbs that only those personas
  held (`incident`, `census`, `queue`, `landing-pass`, `strand`, `hel`). Lift poison with `spira-claim unpoison` or
  `spira-claim deadlocked`; both stay.
- The `persona/<rune>/pass` topic and the dwarf key `RUNE_GROOM_ESCALATION_CHECK` are gone.
- The Supply section kind and `desired-state/examples/supply.toml` are gone. A composite or fragment carrying a
  `Supply` section is refused; drop it from `/etc/spira/desired.d`.
- The default actor of `spira-claim deadlocked` and of the `supersede` verb is now `operator` (was `groomer`). Events and notes written before keep the old name.
- `census` reads `<run>/census.watermark` (was `mimir.watermark`). Nothing writes it now; an old `mimir.watermark` is
  unread and can be deleted, and census ranks all-time counts until an operator writes the new file.
- cockpit-collect no longer has the `czar_triggers` probe, and the cockpit and tower no longer show `SP_CZAR_*`.

## Stuck-item diagnosis belongs to the mender

- strand and the hold sweep file the diagnosis session for the `mender` rune, and the hold sweep labels its bead with
  `SPIRA_MENDER_LABEL`. `SPIRA_WARDEN_LABEL` is retired; a diagnosis bead already open under the old label is not
  picked up and should be closed by hand.
- `work mender hold read` and `work mender hold verdict` name the mender as their actor.
- A `split` verdict now holds the item and mails the Concierge a question with a default; it files no bead and sends
  nothing to the operator.

## For the Concierge, after landing

Retire the statute `law-the-czar-reads-what-the-concierge-reads`, and edit the other statutes that still name a
retired persona (`law-a-lane-runs-only-where-the-repo-admits-it`, `law-a-tool-needs-a-runner`,
`law-dwarves-hold-no-forge-credential`, `law-hand-over-in-four-stages`).
