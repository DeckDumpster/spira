//! One client at a time on the test-only docker daemon: an exclusive `flock` on the directory
//! holding its socket, which a read-only bind of that directory still allows.

/// How long a waiter waits before it fails: one round's integration phase.
#[macro_export]
macro_rules! test_daemon_wait_secs {
    () => {
        "1200"
    };
}

/// Shell functions. `test_daemon_lock <endpoint> <holder> <wait-secs>` holds the daemon on fd 9
/// until `test_daemon_unlock`, and returns 75, saying why in `test_daemon_refusal`, when it cannot. `ROUND_TEST_DOCKER_LOCKED` tells
/// the holder's processes they are covered, so they never wait on it. A holder whose socket
/// directory is read-only records no name. `test_daemon_waiting`, when set, names a file that
/// exists while the caller waits, so a bound over the caller's work can leave the wait out.
#[macro_export]
macro_rules! test_daemon_lock_fns {
    () => {
        r#"test_daemon_holder() {
    local h=
    { IFS= read -r h < "$1/.lock-holder"; } 2>/dev/null || true
    echo "${h:-a holder that could not record its name (a test run by hand in the sandbox)}"
}
test_daemon_lock() {
    local endpoint="$1" who="$2" wait="$3" dir t0=$SECONDS
    dir="${endpoint#unix://}"; dir="${dir%/*}"
    test_daemon_dir=
    [ "${ROUND_TEST_DOCKER_LOCKED:-}" != "$dir" ] && [ -d "$dir" ] || return 0
    exec 9<"$dir" || { test_daemon_refusal="test-daemon-lock: cannot open $dir, so $endpoint cannot be held"; echo "$test_daemon_refusal" >&2; return 75; }
    if ! flock -n 9; then
        local got=0
        [ -z "${test_daemon_waiting:-}" ] || : > "$test_daemon_waiting"
        echo "test-daemon-lock: waiting for $endpoint, held by $(test_daemon_holder "$dir")" >&2
        flock -w "$wait" 9 || got=$?
        [ -z "${test_daemon_waiting:-}" ] || rm -f "$test_daemon_waiting"
        [ "$got" -eq 0 ] || {
            test_daemon_refusal="test-daemon-lock: gave up on $endpoint (socket directory $dir) after $(( SECONDS - t0 ))s, held by $(test_daemon_holder "$dir")"
            echo "$test_daemon_refusal" >&2
            exec 9<&-
            return 75
        }
    fi
    test_daemon_dir="$dir"
    export ROUND_TEST_DOCKER_LOCKED="$dir"
    { echo "$who (pid $BASHPID)" > "$dir/.lock-holder"; } 2>/dev/null || true
}
test_daemon_unlock() {
    [ -n "${test_daemon_dir:-}" ] || return 0
    { : > "$test_daemon_dir/.lock-holder"; } 2>/dev/null || true
    flock -u 9
    exec 9<&-
    unset ROUND_TEST_DOCKER_LOCKED
    test_daemon_dir=
}
"#
    };
}
