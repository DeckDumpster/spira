#!/usr/bin/env bash
#
# bead.sh — file a bead through the contract; never call bd create directly.
#
#   bead.sh file "<title>" --for <persona> --repo <name> [--priority N] [--body-file F] [--submitted --tip <sha>] [--json] [--parent <id>] [--drafted-by <request>] [--depends-on <id>]... [--target "<metric> <op> <value>"]
#   bead.sh file "<title>" --kind <kind> [--repo <name>] [--priority N] [--body-file F] [--submitted --tip <sha>] [--json] [--parent <id>] [--target "<metric> <op> <value>"]
#                                     --submitted --tip <sha> files the item SUBMITTED at <sha> and
#                                     creates refs/heads/spira/<id> there in the repo's checkout;
#                                     a tip that is no commit there files nothing
#   bead.sh file ... --stack-after <id>
#                                     stack the new bead on <id> (same repo, live work): a blocks
#                                     edge, so the claim cuts its branch from <id>'s tip and a
#                                     stack lands bottom first
#   bead.sh file ... --for <persona> --repo <name> --contract-fix
#                                     file the repair of a repo that breaks its landing contract
#                                     (`repo-contract check`); without it that filing is refused
#   bead.sh file ... --flip-test <test>
#                                     record the flipped test the item fixes on it, in the create
#   bead.sh owed-done --request <id> --title "<title>" --did "<what was done>"
#                                     record that the steps a Skuld draft owes before filing are done
#   bead.sh decline-draft --request <id> --title "<title>" --reason "<why>"
#   bead.sh withdraw-decline --request <id> --title "<title>" --reason "<why>"
#                                     record that a Skuld draft is not filed (no filing files it),
#                                     or withdraw that record
#   bead.sh lint [--all|<id>...]     check that beads in the store satisfy the contract
#   bead.sh contract                 legal personas, repos and kinds, read from source
#   bead.sh amend <id> [--note "<text>"] [--body-file F --replace | --append-body F] [--express] [--priority N]
#   bead.sh amend <id> --replace --drafted-by <request> [--body-file F]
#                                     apply the request's `### Replace <id>:` note while the item
#                                     is READY or REWORK
#   bead.sh amend <id> --live --note "<text>" | --append-body F [--ack-within <dur>]
#                                     block the live dwarf until `work ack <amend-id>`; default 10m
#   bead.sh amend <id> --ack <amend-id> --accept | --decline "<why>"
#   bead.sh amend --settle <bead-id>  merge every unanswered amendment into the body (the session ended)
#   bead.sh amend --enforce <amend-id>
#                                     after a decline or the deadline: slay, requeue, amendment merged
#   bead.sh label add|remove <id> <label>
#                                     set or drop a label through the contract; refuses the
#                                     partition labels (and rune:*) that `file --for` derives
#   bead.sh external-ref <id> --set github:<owner>/<repo>#<n> --why "<why>"
#   bead.sh external-ref <id> --clear --why "<why>"
#                                     set, correct or clear a bead's GitHub issue reference; the
#                                     closeout follows it, and a note records who and why
#   bead.sh dep add <id> <depends-on-id> [--type <type>]
#                                     add the edge through the content door, refusing a blocks edge
#                                     onto an epic or an incident-labelled bead, and each edge the
#                                     store cannot hold with the reason. Onto <id>'s own parent a
#                                     blocks edge is the `split-child` label: <id> waits for the
#                                     parent to land and the parent link stays
#   bead.sh dep remove <id> <depends-on-id>
#                                     drop an existing edge (onto the own parent: the label);
#                                     refuses unknown ids and a missing edge, prints the removed edge
#
# WHY THIS EXISTS AND NOT bd create DIRECTLY
# ------------------------------------------
# The partition labels a bead carries come from the persona's own predicate; writing them by
# hand means they can disagree, and a bead with wrong labels is either invisible (the persona
# cannot find it) or misrouted (a different persona claims it). `--for <persona>` reads the
# label set from the rune file, so the filing tool and the claim predicate cannot disagree.
#
# For non-work kinds (event, escalation, proposal, insight) no persona claims the bead, so
# --for is not valid. The label set carries the scope label and, if --repo is given, repo:<name>;
# no partition label is added, making the bead deliberately unclaimable rather than accidentally
# invisible. insight beads are created closed at P4 per the schema declaration.
#
# `bead.sh contract` asks the live source — runes for personas, schema.sh for kinds, the
# repo-map for repos — so the set it prints is exactly the set it can accept.
#
# THIS FILE IS NOW A SHIM (sp-g9mhe, rewrite wave 5f): the logic above lives in the Rust
# `bead` binary (bead/DESIGN.md). This stays the one entry point every caller names —
# batcher-cut, every runes brief, concierge.sh, the suites — the same shim pattern
# `gate/DESIGN.md` established for `gate.sh`: source `conf.sh` for its side effects (PATH,
# and every derived default — SPIRA_REPO_MAP's own default is conf.sh's, not bead.sh's own
# "${VAR:-default}" — exactly as the original bead.sh got them, by sourcing `lib.sh`, which
# sources `conf.sh`, inline in the same process before its own logic ran). `: "${VAR:=...}"`
# is conf.sh's own idiom throughout, so an already-exported override (every suite's
# `env -i ... SPIRA_REPO_MAP=... bead.sh ...` fixture) is never replaced.
#
# `exec -a "$0"` keeps this script's path in the process's argv.
#
# THE RE-EXPORT THIS COMMENT ONCE DESCRIBED IS RETIRED (wave 4.9, sp-k80sa). This file used
# to `export SPIRA_HOME SPIRA_REPO_MAP SPIRA_GROOMER_LABEL SPIRA_MIMIR_LABEL
# SPIRA_CZAR_LABEL` here, because conf.sh's own `export` list leaves those plain-shell-
# variable derivations unexported, and only the environment table crosses the `exec`
# boundary below. The `bead` binary now resolves all five itself: `SPIRA_HOME` is simply
# the `--home` argument already on its own argv (bead/src/main.rs's `runes_dir`/
# `rune_names` read that parameter, not `$SPIRA_HOME`); `SPIRA_REPO_MAP` and the three
# rune labels (needed only for `rune_get`'s bash subshell, which sources a `.rune` file
# that references them by parameter expansion) are resolved in-process via
# `spira_config::resolve::resolve_for_process` (see `load_resolved`/`rune_get` there).
. "$(dirname "$0")/conf.sh" || exit 75
if ! command -v bead >/dev/null 2>&1; then
    printf 'bead: bead is not on PATH (the launcher sets PATH to a release) — refusing.\n' >&2
    exit 75
fi
exec -a "$0" bead --home "$(dirname "$0")" "$@"
