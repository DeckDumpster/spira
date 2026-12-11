#!/bin/sh
# Test fixture: an executor adapter whose session runs in a mount, pid and network namespace
# that cannot open the controller's repository or run directory, only the store address and
# the worktree. The worker's own clone lives beside this script. `ready` answers what the file
# `ready-answer` beside it holds (`open` when absent): `open`, `unavailable <why>`, `fail`, `silent`
# or `hang`; a file `without-ready` makes the verb unknown, as for an adapter that lacks it.
verb=$1
req=$2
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
        git -C "$worker/wt" checkout -q -B "$branch" "$(f .commit)"
    ;;
run)
    eval set -- "$(jq -r '["env","-i"] + (.env|to_entries|map("\(.key)=\(.value)")) + [.prog] + .args | @sh' "$req")"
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
    git -C "$wt" fetch -q "$worker/wt" "$branch" && git -C "$wt" merge -q --ff-only FETCH_HEAD
    ;;
ready)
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
    ;;
compiling)
    [ -e "$here/compiling" ]
    ;;
procs)
    ;;
stop)
    touch "$here/stopped"
    ;;
*)
    echo "executor-adapter: unknown verb $verb" >&2
    exit 2
    ;;
esac
