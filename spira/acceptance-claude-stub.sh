#!/bin/sh
# The `claude` the acceptance harnesses install: it answers the plugin commands install runs and
# the list doctor reads, from what it was asked. Every other call exits 127.
state="${HOME:?}/.acceptance-claude-stub"
mkdir -p "$state" && printf '%s\n' "$*" >> "$state/calls" || exit 1
case "$*" in
    "plugin marketplace add "*" --scope user") printf '%s\n' "$4" > "$state/marketplace" ;;
    "plugin install spira-sub@spira --scope user")
        [ -s "$state/marketplace" ] || exit 1
        : > "$state/installed" ;;
    "plugin disable spira-sub@spira --scope user") [ -e "$state/installed" ] ;;
    "plugin list --json")
        if [ -e "$state/installed" ]; then
            printf '[{"id": "spira-sub@spira", "scope": "user", "enabled": false, "readFromFolder": "%s/spira-sub"}]\n' "$(cat "$state/marketplace")"
        else
            printf '[]\n'
        fi ;;
    *) exit 127 ;;
esac
