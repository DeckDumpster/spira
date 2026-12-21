#!/bin/sh
# Test fixture: an executor adapter whose session runs in a mount, pid and network namespace
# that cannot open the controller's repository or run directory, only the store address and
# the worktree. The worker's own clone lives beside this script. `ready` answers what the file
# `ready-answer` beside it holds (`open` when absent): `open`, `unavailable <why>`, `fail`, `silent`
# or `hang`; a file `without-ready` makes the verb unknown, as for an adapter that lacks it.
# `ready` is answered before the request is read, so the verb spawns nothing a loaded box can starve.
# `status` answers what the file `status-answer` holds (`running` when absent): `ended`,
# `ended:<attempt>` (ended for that attempt only), `fail`, `twice`, `silent` or `held`
# (fails, and the caller does not get that answer until a file `release` exists); a file
# `without-status` makes the verb unknown. A file `fail-stop` makes `stop` exit non-zero; each
# `stop` appends the attempt its request names to `stops`. `sync` answers what the file
# `sync-answer` holds when present: `unreachable` (exit 3, Home cannot be reached), `signal`
# (ended by a signal) or `invalid` (exit 3 stating invalid output); otherwise it syncs. `tip`
# answers what the file `tip-answer` holds, and fails when absent.
# A file `placement` beside it is copied to the request's `placement_file` during `prepare`.
verb=$1
req=$2
if [ "$verb" = ready ]; then
    here=${0%/*}
    echo ready >> "$here/verbs"
    if [ -e "$here/without-ready" ]; then
        echo "executor-adapter: unknown verb $verb" >&2
        exit 2
    fi
    answer=open
    [ -e "$here/ready-answer" ] && answer=$(cat "$here/ready-answer")
    case "$answer" in
    fail)
        echo "worker unreachable" >&2
        exit 3
        ;;
    silent) ;;
    hang) sleep 600 ;;
    *) echo "$answer" ;;
    esac
    exit 0
fi
here=$(cd "$(dirname "$0")" && pwd)
worker=$here/worker
f() { jq -r "$1" "$req"; }
wt=$(f .worktree)
repo=$(f .repo)
branch=$(f .branch)
door=$(f .store_address)
run=$(f .run_dir)
echo "$verb" >> "$here/verbs"
case "$verb" in
prepare)
    if [ -e "$here/fail-prepare" ]; then
        echo "worker zone is full" >&2
        exit 3
    fi
    rm -rf "$worker/wt"
    git clone -q "$repo" "$worker/wt" &&
        git -C "$worker/wt" checkout -q -B "$branch" "$(f .commit)" &&
        if [ -e "$here/placement" ]; then cp "$here/placement" "$(f .placement_file)"; fi
    ;;
run)
    # the shipped adapter program runs the tool; its stdout is the saga, its stderr the raw output
    # a file `without-adapter` runs the tool bare, so that stdout is its own output
    [ -e "$here/without-adapter" ] && : > "$here/program"
    eval set -- "$(jq -r --arg adapter "$(cat "$here/program")" '["env","-i"] + (.env|to_entries|map("\(.key)=\(.value)")) + (if $adapter == "" then [] else [$adapter] + .adapter end) + [.prog] + .args | @sh' "$req")"
    if ! bwrap --bind / / true 2>/dev/null; then
        echo shared >> "$here/verbs"
        set -- sh -c 'cd "$0" && exec "$@"' "$wt" "$@"
    else
        echo isolated >> "$here/verbs"
        set -- bwrap --bind / / --dev-bind /dev /dev --proc /proc --unshare-pid --unshare-net --die-with-parent \
            --tmpfs "$run" --tmpfs "$repo" --bind "$door" "$door" --bind "$worker/wt" "$wt" \
            --chdir "$wt" "$@"
    fi
    if [ -e "$here/lose-midway" ]; then
        sh -c 'echo $$ > "$0"; exec "$@"' "$here/session.pid" "$@" | {
            IFS= read -r first
            echo "$first"
            echo "worker vanished" > "$(f .failure_file)"
            kill -TERM "$(cat "$here/session.pid")"
            exit 255
        }
        exit $?
    fi
    exec "$@"
    ;;
sync)
    case "$(cat "$here/sync-answer" 2>/dev/null)" in
    unreachable)
        echo "home unreachable" >&2
        exit 3
        ;;
    signal) kill -KILL $$ ;;
    invalid)
        echo "invalid the branch holds no loadable commit"
        exit 3
        ;;
    esac
    git -C "$wt" fetch -q "$worker/wt" "$branch" && git -C "$wt" merge -q --ff-only FETCH_HEAD
    ;;
tip)
    [ -e "$here/tip-answer" ] || exit 3
    cat "$here/tip-answer"
    ;;
compiling)
    [ -e "$here/compiling" ]
    ;;
procs)
    ;;
status)
    if [ -e "$here/without-status" ]; then
        echo "executor-adapter: unknown verb $verb" >&2
        exit 2
    fi
    answer=running
    [ -e "$here/status-answer" ] && answer=$(cat "$here/status-answer")
    case "$answer" in
    fail)
        echo "worker unreachable" >&2
        exit 3
        ;;
    twice)
        echo ended
        echo ended
        ;;
    silent) ;;
    held)
        # the holder keeps the caller's pipes open from a session of its own, so no cut ends it
        setsid timeout 600 sh -c 'while [ -d "$0" ] && [ ! -e "$0/release" ]; do sleep 0.05; done' "$here" &
        echo "worker unreachable" >&2
        exit 3
        ;;
    ended:*)
        if [ "$(f .attempt)" = "${answer#ended:}" ]; then echo ended; else echo running; fi
        ;;
    *) echo "$answer" ;;
    esac
    ;;
stop)
    echo "$(f .attempt)" >> "$here/stops"
    # a file `hang-stop` makes `stop` give no answer until the caller's cut
    [ -e "$here/hang-stop" ] && sleep 600
    if [ -e "$here/fail-stop" ]; then
        echo "worker unreachable" >&2
        exit 3
    fi
    touch "$here/stopped"
    ;;
*)
    echo "executor-adapter: unknown verb $verb" >&2
    exit 2
    ;;
esac
