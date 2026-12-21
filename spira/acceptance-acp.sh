#!/usr/bin/env bash
# acceptance-acp.sh — a stand-in for a boxed tool's review: it speaks the Agent Client Protocol and
# answers its one prompt "No findings.", so that the box drill needs no sign-in and no model.
set -uo pipefail

id=
say() { printf '{"jsonrpc":"2.0",%s}\n' "$1"; }
reply() { say "\"id\":$id,\"result\":$1"; }

while IFS= read -r line; do
    [[ $line =~ \"id\":([0-9]+) ]] || continue
    id="${BASH_REMATCH[1]}"
    case "$line" in
        *'"method":"initialize"'*) reply '{"protocolVersion":1,"agentCapabilities":{}}' ;;
        *'"method":"session/new"'*) reply '{"sessionId":"s1"}' ;;
        *'"method":"session/prompt"'*)
            say '"method":"session/update","params":{"sessionId":"s1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"No findings."}}}'
            reply '{"stopReason":"end_turn"}' ;;
        *) reply '{}' ;;
    esac
done
