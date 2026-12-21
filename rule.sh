#!/usr/bin/env bash
#
# rule.sh — enact, amend, or retire a statute in one command.
#
#   rule.sh enact <slug> "<statute text>" --part <n> [--answers "<the decision>"]... [--case "<the words>"]... [--dry-run]   write it, file it in Part <n> of the book, synthesise the wiki; the book is committed and pushed in the wiki checkout (SPIRA_LAW_BOOK)
#   rule.sh point <slug> --at <path> --words "<his words>" --answers "<the decision>"   enter a ruling that lives elsewhere, by pointer
#   rule.sh case <slug> "<the words>"         store words a ruling in force should have answered
#   rule.sh code [--check] [--texts <dir>]   regenerate (or check) the book in the wiki checkout from its toc.toml
#   rule.sh code --land                      commit and push the book for every statute it lacks
#   rule.sh retire <slug> --reason <why> [--replaced-by <slug> | --merged-into <slug>]
#   rule.sh list                             what is in force
#   rule.sh show <slug>                      one statute's full text
#
# `<slug>` is written without the `law-` prefix; it is added for you.
#
# WHY THIS IS A COMMAND AND NOT A CHECKLIST
# -----------------------------------------
# Enacting a statute is two steps — write it to the statute book, regenerate the wiki
# page that is its only git-backed copy — and a rule that depends on remembering a second
# step is a resolution, not a mechanism. The standing lesson here is that when a rule is
# discovered the deliverable is a guard or a command, never a note.
#
# ONE BOOK. Statutes live in the Spira store and nowhere else; that is the
# store every dwarf reads its memories from at call. There is no propagation step,
# because there is nothing to propagate to. This tool reaches it through `spira-lc`.
#
# WHEN TO REACH FOR IT
# --------------------
# When the operator answers an escalation, that answer is a verdict. Ask whether it
# generalises; if it does, enact it in the same session with the case that produced it
# as the trailing citation, so the rule carries its own history. The escalation queue should
# be producing law, not just draining — a class of question that keeps coming back is a
# missing statute.
#
# Statutes are read by every agent on every session, so write them to be read a thousand
# times: one paragraph, imperative, ~70 words, the scar as a single clause rather than a
# narrative of how we got here.
#
# THIS FILE IS NOW A SHIM (sp-g9mhe, rewrite wave 5f): the logic above lives in the Rust
# `rule` binary (rule/DESIGN.md). This stays the one entry point every caller names —
# concierge.sh, every runes brief, the suites — the same shim pattern `gate/DESIGN.md`
# established for `gate.sh`: source `conf.sh` for its side effects (env, PATH), exactly as
# the original `rule.sh` did, then hand over to the binary by bare name.
#
# `exec -a "$0"` keeps this script's path in the process's argv.
#
# THE RE-EXPORT THIS COMMENT ONCE DESCRIBED IS RETIRED (wave 4.9, sp-k80sa). This file
# used to `export SPIRA_DB SPIRA_MEMORIES_CACHE SPIRA_WIKI SPIRA_WIKI_HOOK` here. Three of
# the four needed no help: `conf.sh`'s own generic export list (`spira-config resolve`'s
# `EXPORT_KEYS`, applied in `conf.sh` after its `eval`) already exports `SPIRA_DB`,
# `SPIRA_WIKI` and `SPIRA_WIKI_HOOK` — this line was redundant for those three the moment
# `conf.sh` became an eval of `spira-config resolve` (wave 4.5). `SPIRA_MEMORIES_CACHE` is
# the one real holdout: its derived default is deliberately NOT in `EXPORT_KEYS` (the same
# "read in-process, never exported to a child" category as `SPIRA_REPO_MAP`/`SPIRA_RUNES`),
# so the `rule` binary now resolves it itself via `spira_config::resolve::resolve_for_process`
# (see `memories_cache_path` there) rather than depending on this shim to carry it.
SPIRA_HOME_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/spira" && pwd -P)"
. "$SPIRA_HOME_DIR/conf.sh"
if ! command -v rule >/dev/null 2>&1; then
    printf 'rule: rule is not on PATH (the launcher sets PATH to a release) — refusing.\n' >&2
    exit 75
fi
exec -a "$0" rule --home "$SPIRA_HOME_DIR" "$@"
