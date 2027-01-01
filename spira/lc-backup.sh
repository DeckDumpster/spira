#!/usr/bin/env bash
#
# lc-backup.sh — off-box backup of every database the harness owns, its age alarm and its restore drill.
#
#   lc-backup.sh run                 per database: sync the local backup dir, upload its new table files and a new manifest, stamp it
#   lc-backup.sh age [--now EPOCH]   exit 0 when every database's newest good backup is younger than SPIRA_LC_BACKUP_MAX_AGE
#   lc-backup.sh drill [--db NAME [--manifest FILE]]   per database: restore the newest uploaded manifest's file set into a scratch dir; row counts must equal live; exit 1 with a recorded DEFERRED verdict when the store stays busy past the wait cap (once a week, no second slot). With SPIRA_LC_STORE_PATH set, the control store (--db control) first: spira-lc admin-drill
#   lc-backup.sh restore --from DIR --db DB --into DATA_DIR   restore one database from a downloaded copy of the bucket (DIR/DB/{manifests,files}) as DATA_DIR/DB, and require the newest manifest's head in its history
# `run` and `drill` end by pushing each store's stamp times to SPIRA_METRICS_ENDPOINT.
#   lc-backup.sh watch [--interval S] [--ticks N]   watchd daemon: mails the crossing into and out of stale
#   lc-backup.sh health              exit non-zero when the watch loop has stopped polling
#   lc-backup.sh complete            exit 0 when every database's last upload holds its newest commit and nothing is uncommitted
#   lc-backup.sh heads [DB...]       per database (default: every one): "<db> <head commit> <uncommitted tables>"
#   lc-backup.sh explain             after a failed run: put the log's last error line on stderr and in the journal
#   lc-backup.sh explain-drill       after a failed drill: journal each database's drill.verdict and mail it to the operator
#
# SPIRA_LC_BACKUP_URL is s3://bucket/prefix/ (credentials and region from the environment, which
# the service loads from the operator's env file) or file://dir. The key is write-only: every
# upload is an s3:PutObject through `spira-lc admin-dolt-ship`, and nothing here lists, reads or
# deletes the bucket. Table files are content-addressed, so each goes up once, under
# <db>/files/<name>; each run's manifest goes under a new key, <db>/manifests/<stamp>-<head>.
# Downloading from the bucket is the operator's, under their own identity (docs/operating.md);
# `restore` reads the downloaded files.
#
# A live database is reached only through the running server (SPIRA_BEADS_SQL_HOST/PORT, with the
# local secret the server writes beside its data), so a sync is one consistent commit however busy
# the store is. With no server, a run fails and a drill defers: nothing opens the database's files,
# which would take the lock a starting server needs. Only committed history syncs, so the working
# set is committed first.
#
# SPIRA_LC_BACKUP_DB is a space-separated list of databases. Each has its own stamp
# (lc-backup.<db>.ok), backup dir and ledger, so one database's fresh backup cannot mask another's.
#
# A stamp is written only after the manifest's upload exits clean, and names a commit the backup
# holds; the sync may hold later ones. The drill restores the newest uploaded manifest's file set,
# requires the stamped commit in its history and compares every table's count AS OF that commit,
# live and restored alike, so writes landing meanwhile cannot move either side.
#
# No destination, an unreadable stamp or an age beyond the limit is red, never a skip — a
# store that was never backed up must look different from one that is.
#
# The test registry's SQLite file is copied by `test-registry backup` and put once to
# <url>/archive/test-registry-<stamp>.sqlite by `spira-lc admin-archive-put`; its stamp and age
# are read like a database's. A restore is one file copied back (docs/operating.md).
#
# The control store is not shipped here: lc-serve stages it and lc.ship uploads it to the same
# bucket, its kind ahead of the URL's prefix, and the drill restores its local copies with
# `spira-lc admin-drill`. Retention is the bucket's lifecycle rule (tools/backup-retention/),
# which must never reach <db>/files/: a file is uploaded once and every later manifest may name it.
#
# The stamp's third field is bd's planning watermark when it was synced (`-` when unstamped).

# covers: spira/lc-backup.sh spira/watchers spira/conf.d/SPIRA_LC_BACKUP_* systemd/lc-backup.service systemd/lc-backup.timer systemd/lc-backup-drill.*
set -uo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
. "$HERE/lib.sh"

STATE_FILE="$SPIRA_RUN/watchd/lc-backup.state"
HEALTH_FILE="$SPIRA_RUN/watchd/lc-backup.health"

_lcb_dbs() { printf '%s\n' $SPIRA_LC_BACKUP_DB; }
_lcb_db_dir() { printf '%s/%s' "$SPIRA_DOLT_DATA" "$1"; }
_lcb_stamp() { printf '%s/lc-backup.%s.ok' "$SPIRA_RUN" "$1"; }

_lcb_refuse_unconfigured() {
    [ -n "$SPIRA_LC_BACKUP_URL" ] || { echo "lc-backup: SPIRA_LC_BACKUP_URL is empty — the stores have no backup destination" >&2; return 1; }
    [ -n "$(_lcb_dbs)" ] || { echo "lc-backup: SPIRA_LC_BACKUP_DB names no database" >&2; return 1; }
    [ -n "$SPIRA_LC_BACKUP_SYNC_DIR" ] || { echo "lc-backup: SPIRA_LC_BACKUP_SYNC_DIR is empty — no disk is named for the local backup dirs" >&2; return 1; }
}

_lcb_require_db() {
    [ -n "$SPIRA_DOLT_DATA" ] && [ -d "$(_lcb_db_dir "$1")/.dolt" ] \
        || { echo "lc-backup: no dolt database at $(_lcb_db_dir "$1")" >&2; return 1; }
}

# A file:// destination on the data directory's own filesystem dies with the disk it protects.
_lcb_refuse_same_disk() {
    local path dev_dest dev_data
    case "$SPIRA_LC_BACKUP_URL" in file://*) path="${SPIRA_LC_BACKUP_URL#file://}" ;; *) return 0 ;; esac
    case "$SPIRA_LC_BACKUP_ALLOW_LOCAL" in 1|true|yes|on) return 0 ;; esac
    mkdir -p "$path" 2>/dev/null
    dev_dest="$(stat -c %d "$path" 2>/dev/null)"
    dev_data="$(stat -c %d "$SPIRA_DOLT_DATA" 2>/dev/null)"
    if [ -z "$dev_dest" ] || [ -z "$dev_data" ] || [ "$dev_dest" = "$dev_data" ]; then
        echo "lc-backup: $SPIRA_LC_BACKUP_URL is not off-box: same filesystem as $SPIRA_DOLT_DATA (SPIRA_LC_BACKUP_ALLOW_LOCAL=1 accepts it)" >&2
        return 1
    fi
}

_lcb_server() { printf '%s:%s' "$SPIRA_BEADS_SQL_HOST" "$SPIRA_BEADS_SQL_PORT"; }

# Run in the database directory without --host, the client opens the files when no server answers.
# The client also stats every entry of its working directory before a query, so it runs in one
# that nothing writes into: an entry vanishing beside a query fails it.
# batch-job: a sync and a restore run for as long as what changed, or the store, is large
_lcb_sql() {
    local db="$1" info="$SPIRA_DOLT_DATA/.dolt/sql-server.info" cwd="$SPIRA_RUN/lc-backup/.client-cwd" secret; shift
    secret="$(cut -d: -f3 "$info" 2>/dev/null)"
    [ -n "$secret" ] || { echo "no server is running: $info holds no secret" >&2; return 1; }
    mkdir -p "$cwd" || return 1
    ( cd "$cwd" && DOLT_CLI_PASSWORD="$secret" dolt --host "$SPIRA_BEADS_SQL_HOST" --port "$SPIRA_BEADS_SQL_PORT" \
        --no-tls -u __dolt_local_user__ --use-db "$db" sql "$@" )
}

# bd's own planning watermark, or `-` while nothing is stamped or it cannot be read.
_lcb_plan_watermark() {
    local out
    out="$(timeout 5 spira-lc plane-watermarks 2>/dev/null)" || out=""
    out="$(sed -n 's/.*"bd": *\([0-9][0-9]*\).*/\1/p' <<<"$out")"
    printf '%s' "${out:--}"
}

# A child that outlives the script (dolt detaches a telemetry sender) keeps any lock descriptor it
# inherits, so what runs under a lock runs with that descriptor closed.
_lcb_lock() { mkdir -p "$SPIRA_RUN/lc-backup/$1" && printf '%s/lc-backup/%s/.lock' "$SPIRA_RUN" "$1"; }
_lcb_work() { printf '%s/lc-backup/%s' "$SPIRA_RUN" "$1"; }
# The local backup dir dolt syncs into; it persists between runs so each sync writes only new table files.
_lcb_sync_dir() { printf '%s/%s' "$SPIRA_LC_BACKUP_SYNC_DIR" "$1"; }

_lcb_dir_bytes() { du -sb "$1" 2>/dev/null | cut -f1; }
_lcb_built_bytes() { printf '%s/sync.bytes' "$(_lcb_work "$1")"; }

# A sync copies the store's table files whole, unreachable chunks included, and the backup dir
# never drops one; a restore reads all of them. Past twice the size it was built at (or never
# built here), the dir is rebuilt from a collected store, so a restore reads what the data
# holds and not what its churn left.
_lcb_sync_dir_outgrown() {
    local built have
    read -r built < "$(_lcb_built_bytes "$1")" 2>/dev/null || return 0
    have="$(_lcb_dir_bytes "$2")"
    [ "${have:-0}" -gt $(( ${built:-0} * 2 )) ]
}

_lcb_run_db() {
    local db="$1" lock
    lock="$(_lcb_lock "$db")" || return 1
    ( flock -w "${SPIRA_LC_BACKUP_LOCK_WAIT_SECS:-3600}" 9 || { echo "lc-backup: $db: another run or drill holds the lock" >&2; exit 1; }
      _lcb_run_db_locked "$db" 9>&- ) 9>"$lock"
}

_lcb_run_db_locked() {
    local db="$1" out head sync target stamp wm
    _lcb_require_db "$db" || return 1
    wm="$(_lcb_plan_watermark)"
    out="$(_lcb_sql "$db" -q "SELECT 1" 2>&1)" \
        || { echo "lc-backup: $db: the Dolt server at $(_lcb_server) could not be reached: $(tr '\n' ' ' <<<"$out")" >&2; return 1; }
    out="$(_lcb_sql "$db" -q "CALL DOLT_COMMIT('-Am', 'lc-backup $(date -u +%Y-%m-%dT%H:%M:%SZ)')" 2>&1)" \
        || case "$out" in *"nothing to commit"*) ;; *) echo "lc-backup: commit failed: $out" >&2; return 1 ;; esac
    sync="$(_lcb_sync_dir "$db")"
    target="$sync"
    if _lcb_sync_dir_outgrown "$db" "$sync"; then
        out="$(_lcb_sql "$db" -q "CALL DOLT_GC('--archive-level=0')" 2>&1)" || { echo "lc-backup: collecting $db failed: $out" >&2; return 1; }
        target="$sync.new"; rm -rf "$target"
    fi
    mkdir -p "$target" || return 1
    out="$(_lcb_sql "$db" -r csv -q "SELECT commit_hash FROM dolt_log LIMIT 1; CALL DOLT_BACKUP('sync-url', 'file://$target')" 2>&1)" \
        || { echo "lc-backup: local sync of $db failed: $out" >&2; return 1; }
    if [ "$target" != "$sync" ]; then
        rm -rf "$sync.old"
        { [ ! -e "$sync" ] || mv "$sync" "$sync.old"; } && mv "$target" "$sync" && rm -rf "$sync.old" \
            && _lcb_dir_bytes "$sync" > "$(_lcb_built_bytes "$db")" \
            || { echo "lc-backup: $db's rebuilt backup dir cannot replace $sync" >&2; return 1; }
    fi
    head="$(printf '%s\n' "$out" | sed -n '2p')"
    case "$head" in *[!0-9a-v]*|"") head="" ;; esac
    [ -n "$head" ] || { echo "lc-backup: synced but cannot read $db's head commit" >&2; return 1; }
    stamp="$(date -u +%Y%m%dT%H%M%S%3NZ)"
    # batch-job: uploads bounded by what changed since the last run
    out="$(spira-lc admin-dolt-ship --url "$SPIRA_LC_BACKUP_URL" --db "$db" --sync "$sync" \
        --state "$(_lcb_work "$db")" --stamp "$stamp" --head "$head" 2>&1)" \
        || { echo "lc-backup: upload of $db failed: $out" >&2; return 1; }
    { printf '%s %s %s\n' "$(date +%s)" "$head" "$wm" > "$(_lcb_stamp "$db").tmp" && mv "$(_lcb_stamp "$db").tmp" "$(_lcb_stamp "$db")"; } \
        || { echo "lc-backup: $db uploaded as ${out#admin-dolt-ship: } but its stamp cannot be written" >&2; return 1; }
    echo "lc-backup: uploaded $db at $head to $SPIRA_LC_BACKUP_URL: ${out#admin-dolt-ship: }"
}

_LCB_REGISTRY=test-registry

# What only this machine holds, for a move to another: settings, projects, reviews, mail, conversation.
_lcb_run_carried() {
    local out
    out="$(spira-move ship 2>&1)" || { echo "lc-backup: carried: upload failed: $out" >&2; return 1; }
    echo "lc-backup: uploaded carried: ${out#spira-move: }"
}

# A consistent copy of the test registry, put once under archive/; the stamp names the uploaded key.
_lcb_run_registry() {
    local dir stamp file key out f newest
    dir="$(_lcb_sync_dir "$_LCB_REGISTRY")"
    mkdir -p "$dir" || { echo "lc-backup: $_LCB_REGISTRY: cannot make $dir" >&2; return 1; }
    stamp="$(date -u +%Y%m%dT%H%M%S%3NZ)"
    file="$dir/$stamp.sqlite"; key="$_LCB_REGISTRY-$stamp.sqlite"
    out="$(test-registry backup --out "$file" 2>&1)" \
        || { echo "lc-backup: $_LCB_REGISTRY: backup step failed: $out" >&2; return 1; }
    for f in "$dir"/*.sqlite; do
        [ "$f" != "$file" ] && cmp -s "$f" "$file" || continue
        key="$_LCB_REGISTRY-$(basename "$f")"; rm -f "$file"
        printf '%s %s -\n' "$(date +%s)" "$key" > "$(_lcb_stamp "$_LCB_REGISTRY").tmp" \
            && mv "$(_lcb_stamp "$_LCB_REGISTRY").tmp" "$(_lcb_stamp "$_LCB_REGISTRY")" \
            || { echo "lc-backup: $_LCB_REGISTRY: stamp step failed: unchanged since $key but the stamp cannot be written" >&2; return 1; }
        echo "lc-backup: $_LCB_REGISTRY is unchanged since $key"
        return 0
    done
    out="$(spira-lc admin-archive-put --file "$file" --key "$key" 2>&1)" \
        || { echo "lc-backup: $_LCB_REGISTRY: upload step failed: $out" >&2; return 1; }
    { printf '%s %s -\n' "$(date +%s)" "$key" > "$(_lcb_stamp "$_LCB_REGISTRY").tmp" \
        && mv "$(_lcb_stamp "$_LCB_REGISTRY").tmp" "$(_lcb_stamp "$_LCB_REGISTRY")"; } \
        || { echo "lc-backup: $_LCB_REGISTRY: stamp step failed: uploaded as $key but the stamp cannot be written" >&2; return 1; }
    newest="$file"
    for f in "$dir"/*.sqlite "$dir"/*.sqlite.tmp; do [ "$f" = "$newest" ] || rm -f "$f"; done
    echo "lc-backup: uploaded $_LCB_REGISTRY as $key: $out"
}

_lcb_import_drill_stamps() {
    local db v s at
    for db in $(_lcb_dbs) ${SPIRA_LC_STORE_PATH:+control}; do
        v="$(_lcb_verdict "$db")"; s="$(dirname "$v")/drill.ok"
        [ ! -e "$s" ] && [ "$(head -n1 "$v" 2>/dev/null | cut -c1-19)" = "lc-backup: drill ok" ] || continue
        at="$(date -r "$v" +%s)" && [ -n "$at" ] || continue
        echo "$at" > "$s" && echo "lc-backup: drill: imported $db's drill.ok from its passing verdict ($at)"
    done
}

# Tells the metrics store what the stamps say; never changes the caller's exit. A drill tells drills only.
_lcb_tell_times() {
    local args=() db
    if [ "$1" = run ]; then
        for db in $(_lcb_dbs) "$_LCB_REGISTRY"; do args+=(--backup "$db" "$(_lcb_stamp "$db")"); done
        args+=(--max-age "$SPIRA_LC_BACKUP_MAX_AGE")
    fi
    for db in $(_lcb_dbs) ${SPIRA_LC_STORE_PATH:+control}; do args+=(--drill "$db" "$(_lcb_work "$db")/drill.ok"); done
    timeout 10 spira-lc admin-backup-times "${args[@]}" || :
}

# `explain` reads only what follows the last of these: the log is appended across runs.
_LCB_RUN_MARK="lc-backup: run started"

cmd_run() {
    local rc
    _lcb_run_stores; rc=$?
    _lcb_tell_times run 8>&-
    return "$rc"
}

_lcb_run_stores() {
    echo "$_LCB_RUN_MARK $(date -u +%Y-%m-%dT%H:%M:%SZ)"
    _lcb_refuse_unconfigured || return 1
    _lcb_refuse_same_disk || return 1
    local db rc=0 mlock="$SPIRA_RUN/maintenance/lc-backup.lock"
    mkdir -p "$SPIRA_RUN/maintenance" || return 1
    exec 8>"$mlock" && flock -n 8 || { echo "lc-backup: another run holds $mlock" >&2; return 1; }
    _lcb_import_drill_stamps
    for db in $(_lcb_dbs); do _lcb_run_db "$db" 8>&- || rc=1; done
    _lcb_run_registry 8>&- || rc=1
    _lcb_run_carried 8>&- || rc=1
    return "$rc"
}

_lcb_head_and_uncommitted() {
    local now
    now="$(_lcb_sql "$1" -r csv -q "SELECT CONCAT(HASHOF('HEAD'), ' ', (SELECT COUNT(*) FROM dolt_status))" 2>&1)" \
        || { echo "lc-backup: $1 cannot be read: $(tr '\n' ' ' <<<"$now")" >&2; return 1; }
    sed -n '2p' <<<"$now"
}

cmd_heads() {
    local db now
    [ $# -gt 0 ] || set -- $(_lcb_dbs)
    for db; do
        _lcb_require_db "$db" || return 1
        now="$(_lcb_head_and_uncommitted "$db")" || return 1
        printf '%s %s\n' "$db" "$now"
    done
}

cmd_complete() {
    _lcb_refuse_unconfigured || return 1
    local db stamped now rc=0
    for db in $(_lcb_dbs); do
        _lcb_require_db "$db" || return 1
        read -r _ stamped _ < "$(_lcb_stamp "$db")" 2>/dev/null \
            || { echo "lc-backup: $db has never been uploaded" >&2; rc=1; continue; }
        now="$(_lcb_head_and_uncommitted "$db")" || return 1
        [ "$now" = "$stamped 0" ] \
            || { echo "lc-backup: $db has changed since its last upload (lc-backup.sh run)" >&2; rc=1; }
    done
    return "$rc"
}

cmd_explain() {
    [ "${SERVICE_RESULT:-}" != success ] || return 0
    local line
    line="$(awk -v mark="$_LCB_RUN_MARK " '
        index($0, mark) == 1 { line = ""; next }
        /^lc-backup:/ && !/^lc-backup: uploaded / { line = $0 }
        END { print line }' "$SPIRA_RUN/lc-backup.log" 2>/dev/null)"
    [ -n "$line" ] || line="lc-backup: failed with no error line in $SPIRA_RUN/lc-backup.log"
    printf '%s\n' "$line" >&2
    command -v systemd-cat >/dev/null 2>&1 && printf '%s\n' "$line" | systemd-cat -t lc-backup -p err
    return 0
}

cmd_explain_drill() {
    [ "${SERVICE_RESULT:-}" != success ] || return 0
    local db f msg=""
    for db in $(_lcb_dbs) ${SPIRA_LC_STORE_PATH:+control}; do
        f="$(_lcb_verdict "$db")"
        [ -s "$f" ] && ! grep -q 'drill ok' "$f" && msg="$msg$(cat "$f")"$'\n'
    done
    case "${SERVICE_RESULT:-}" in
        timeout) msg="${msg//stopped by the operator during/hit TimeoutStartSec during}" ;;
        signal)
            if [ "${EXIT_STATUS:-}" = TERM ]; then
                [ -n "$msg" ] || msg="lc-backup: drill: stopped by the operator"$'\n'
                printf '%s' "$msg" >&2
                command -v systemd-cat >/dev/null 2>&1 && printf '%s' "$msg" | systemd-cat -t lc-backup-drill -p notice
                return 0
            fi ;;
    esac
    [ -n "$msg" ] || msg="lc-backup: drill: failed with no verdict recorded (see $SPIRA_RUN/lc-backup.log)"
    printf '%s' "$msg" >&2
    command -v systemd-cat >/dev/null 2>&1 && printf '%s' "$msg" | systemd-cat -t lc-backup-drill -p err
    _lcb_report "restore drill FAILED — $(printf '%s' "$msg" | tr '\n' ';' | cut -c1-1500)" >/dev/null
    return 0
}

# _lcb_measure_db db [now] -> "ok <age>" | "stale <age>" | "never"; non-zero when the stamp cannot be read
_lcb_measure_db() {
    local db="$1" now="${2:-$(date +%s)}" t head age stamp
    stamp="$(_lcb_stamp "$db")"
    [ -r "$stamp" ] || { echo "never"; return 0; }
    read -r t head _ < "$stamp" 2>/dev/null
    case "$t" in ''|*[!0-9]*) return 1 ;; esac
    age=$((now - t))
    if [ "$age" -gt "$SPIRA_LC_BACKUP_MAX_AGE" ]; then echo "stale $age"; else echo "ok $age"; fi
}

# _lcb_measure [now] -> one "<db>: <state>" line per database; "no-destination" when unconfigured.
# Non-zero when any stamp cannot be read; the aggregate is ok only when every database is.
_lcb_measure() {
    local now="${1:-}" db out rc=0
    [ -n "$SPIRA_LC_BACKUP_URL" ] || { echo "no-destination"; return 0; }
    [ -n "$(_lcb_dbs)" ] || { echo "no-database"; return 0; }
    for db in $(_lcb_dbs); do
        out="$(_lcb_measure_db "$db" ${now:+"$now"})" || { echo "$db: unreadable"; rc=1; continue; }
        echo "$db: $out"
    done
    out="$(_lcb_measure_db "$_LCB_REGISTRY" ${now:+"$now"})" || { echo "$_LCB_REGISTRY: unreadable"; return 1; }
    echo "$_LCB_REGISTRY: $out"
    [ "$rc" = 0 ] || return 1
    return 0
}

_lcb_all_ok() { ! grep -qv '^[^ ]*: ok ' <<<"$1"; }

cmd_age() {
    local now=""
    while [ $# -gt 0 ]; do
        case "$1" in
            --now) now="${2:?--now needs a value}"; shift 2 ;;
            *) echo "lc-backup.sh: age: unknown argument '$1'" >&2; return 2 ;;
        esac
    done
    local out
    out="$(_lcb_measure "$now")" || { printf '%s\n' "$out"; echo "lc-backup: unreadable stamp under $SPIRA_RUN" >&2; return 2; }
    printf '%s\n' "$out"
    _lcb_all_ok "$out"
}

# Phase clocks: _lcb_lap closes the phase begun at the last lap and names its seconds in _LCB_PHASES.
_lcb_now_ns() { date +%s%N; }
_lcb_lap() {
    local now; now="$(_lcb_now_ns)"
    _LCB_PHASES="${_LCB_PHASES:+$_LCB_PHASES, }$1 $(( (now - ${_LCB_LAP:-$now}) / 1000000000 ))s"
    _LCB_LAP="$now"
}
_lcb_phases_note() { [ -z "${_LCB_PHASES:-}" ] || printf ' (%s)' "$_LCB_PHASES"; }

_lcb_drill_db() {
    local db="$1" manifest="${2:-}" lock left
    lock="$(_lcb_lock "$db")" || return 1
    left=$(( _LCB_DRILL_DEADLINE - $(date +%s) )); [ "$left" -ge 0 ] || left=0
    _LCB_PHASES="${_LCB_QUIET:-}"; _LCB_LAP="$(_lcb_now_ns)"
    ( flock -w "$left" 9 || { _lcb_lap "lock wait"; echo "lc-backup: drill: DEFERRED past ${SPIRA_LC_BACKUP_DRILL_WAIT_SECS}s, never ran — $db: a run holds the lock$(_lcb_phases_note)" | _lcb_record_deferral "$db" >&2; exit 1; }
      _lcb_lap "lock wait"
      _lcb_drill_db_locked "$db" "$manifest" 9>&- ) 9>"$lock"
}

_lcb_verdict() { printf '%s/lc-backup/%s/drill.verdict' "$SPIRA_RUN" "$1"; }

# What a verdict adds once dolt's restore has run; before that, the phase seconds alone.
_lcb_verdict_note() { printf '%s%s' "${_LCB_RESTORED:+; restore set ${_LCB_BYTES:-?} bytes}" "$(_lcb_phases_note)"; }

_lcb_drill_fail() {
    local db="$1"; shift
    echo "lc-backup: drill: $*" >&2
    printf 'lc-backup: drill: %s%s\n' "$*" "$(_lcb_verdict_note)" >> "$(_lcb_verdict "$db")"
    return 1
}

# Runs one query on the restored copy in $data/$db: rows (header dropped) on stdout, exit code and stderr kept under $work/$tag.
_lcb_restored_sql() {
    local work="$1" data="$2" db="$3" tag="$4" out rc
    # batch-job: reads of the restored copy
    out="$( cd "$data/$db" && dolt sql -r csv -q "$5" 2>"$work/$tag.err" )"; rc=$?
    printf '%s\n' "$rc" > "$work/$tag.rc"
    printf '%s\n' "$out" | tail -n +2
    return "$rc"
}

# A file's text on one line, or the fallback when it holds none.
_lcb_text() { local t; t="$(tr '\n' ' ' < "$1" 2>/dev/null)"; t="${t% }"; printf '%s' "${t:-$2}"; }

# What each named restored-copy query answered: its exit code and its stderr, never nothing.
_lcb_query_report() {
    local scratch="$1" tag sep=""; shift
    for tag in "$@"; do
        printf '%s%s: exit %s, stderr %s' "$sep" "$tag" "$(cat "$scratch/$tag.rc" 2>/dev/null || echo '?')" "$(_lcb_text "$scratch/$tag.err" "(no stderr)")"
        sep="; "
    done
}

# The kernel's read and write character counts of this shell and every child it has waited for.
_lcb_io_counts() {
    local k v rd="?" wr="?"
    { while read -r k v; do case "$k" in rchar:) rd="$v" ;; wchar:) wr="$v" ;; esac; done < "/proc/$BASHPID/io"; } 2>/dev/null
    printf 'read %s B, wrote %s B' "$rd" "$wr"
}

# A dolt home of its own at $1, whose user is the harness's git identity.
_lcb_dolt_user() {
    mkdir -p "$1" || return 1
    local pair
    for pair in "user.name $SPIRA_GIT_NAME" "user.email $SPIRA_GIT_EMAIL" "metrics.disabled true"; do
        ( cd "$1" && DOLT_ROOT_PATH="$1" dolt config --global --add "${pair%% *}" "${pair#* }" ) || return 1
    done
}

# The restore an operator runs and the drill proves: assemble a fresh source under $work from what
# the assemble arguments name, restore it as $data/$db, and require the manifest's head in the
# restored history. $admit (a function) may refuse the assembled set before anything is restored.
# Leaves _LCB_HEAD, _LCB_MANIFEST, _LCB_BYTES and _LCB_LIVE_HEAD, and _LCB_RESTORED once dolt's
# restore has run; a failure is told in _LCB_WHY.
_lcb_restore() {
    local work="$1" data="$2" db="$3" admit="$4" set rc held io
    shift 4
    _LCB_WHY=""; _LCB_RESTORED=""
    set="$(spira-lc admin-dolt-assemble "$@" --out "$work/snap" 2>&1)"; rc=$?
    _lcb_lap assemble
    [ "$rc" = 0 ] || { _LCB_WHY="$db: cannot lay down the manifest's file set: ${set:-(no output)}"; return 1; }
    read -r _LCB_HEAD _ _LCB_BYTES _LCB_MANIFEST <<<"$set"
    _LCB_MANIFEST="$(basename "${_LCB_MANIFEST:-?}")"
    "$admit" "$work" || return 1
    # batch-job: restoring the manifest's file set
    # dolt commits as it restores, and a machine that never ran it has no user to commit as.
    _lcb_dolt_user "$work/dolt-user" >"$work/restore.log" 2>&1 \
        || { _LCB_WHY="$db: dolt cannot be told who restores: $(_lcb_text "$work/restore.log" "(no output)")"; return 1; }
    io="$( { cd "$data" && DOLT_ROOT_PATH="$work/dolt-user" \
        dolt backup restore "file://$work/snap" "$db"; } >"$work/restore.log" 2>&1; rc=$?; _lcb_io_counts; exit "$rc" )"; rc=$?
    _lcb_lap restore
    _LCB_PHASES="$_LCB_PHASES (${io:-read ? B, wrote ? B})"
    _LCB_RESTORED=1
    _lcb_drill_mark "$db" "head check" "$work"
    [ "$rc" = 0 ] || { _LCB_WHY="restore of $_LCB_MANIFEST failed: $(_lcb_text "$work/restore.log" "(no output)")"; return 1; }
    _LCB_LIVE_HEAD="$(_lcb_restored_sql "$work" "$data" "$db" head "SELECT commit_hash FROM dolt_log LIMIT 1")"
    held="$(_lcb_restored_sql "$work" "$data" "$db" contains "SELECT COUNT(*) FROM dolt_log WHERE commit_hash = '$_LCB_HEAD'")"
    _lcb_lap "head check"
    if [ "$(cat "$work/head.rc")" != 0 ] || [ -z "$_LCB_LIVE_HEAD" ] || [ "$(cat "$work/contains.rc")" != 0 ] || [ "$held" != 1 ]; then
        _LCB_WHY="head $_LCB_HEAD not shown to be in the history restored from $_LCB_MANIFEST (restored head ${_LCB_LIVE_HEAD:-?}; contains count ${held:-?}): $(_lcb_query_report "$work" head contains)"
        return 1
    fi
}

# The drill's own conditions on the assembled set: the stamped head, and room for the restore.
_lcb_drill_admit() {
    local need have
    [ "$_LCB_HEAD" = "$stamped" ] \
        || { _LCB_WHY="the manifest $_LCB_MANIFEST is at ${_LCB_HEAD:-?}, not the stamped head $stamped"; return 1; }
    need=$(( ${_LCB_BYTES:-0} * 5 / 4 / 1024 ))
    have="$(df -Pk "$1" | awk 'NR==2{print $4}')"
    [ "${have:-0}" -ge "$need" ] \
        || { _LCB_WHY="$SPIRA_LC_BACKUP_DRILL_DIR has ${have:-0}KiB free, the restore needs ~${need}KiB"; return 1; }
}

_lcb_admit_any() { :; }

# Restores one dolt store from a downloaded copy of the bucket: <dir>/<db>/{manifests,files}.
cmd_restore() {
    local from="" db="" into="" work usage="usage: lc-backup.sh restore --from <dir> --db <db> --into <data-dir>"
    while [ $# -gt 0 ]; do
        case "$1" in
            --from) from="${2:-}"; shift 2 || break ;;
            --db)   db="${2:-}"; shift 2 || break ;;
            --into) into="${2:-}"; shift 2 || break ;;
            *) echo "lc-backup.sh: restore: unknown argument '$1'" >&2; return 2 ;;
        esac
    done
    { [ -n "$from" ] && [ -n "$db" ] && [ -n "$into" ]; } || { echo "$usage" >&2; return 2; }
    case "$db" in *[!A-Za-z0-9_-]*) echo "lc-backup.sh: restore: '$db' is not a database name" >&2; return 2 ;; esac
    [ ! -e "$into/$db" ] || { echo "lc-backup: restore: $into/$db exists; a restore never overwrites" >&2; return 1; }
    mkdir -p "$into" && into="$(cd "$into" && pwd)" && work="$(mktemp -d "$into/.lc-restore.XXXXXX")" \
        || { echo "lc-backup: restore: cannot make a work dir under $into" >&2; return 1; }
    _LCB_PHASES=""; _LCB_LAP="$(_lcb_now_ns)"
    if ! _lcb_restore "$work" "$into" "$db" _lcb_admit_any --from "$from" --db "$db"; then
        echo "lc-backup: restore: $_LCB_WHY" >&2
        rm -rf "$work" "${into:?}/${db:?}"
        return 1
    fi
    rm -rf "$work"
    echo "lc-backup: restore ok — $db restored into $into/$db from $_LCB_MANIFEST at head $_LCB_HEAD (restored head $_LCB_LIVE_HEAD)$(_lcb_phases_note)"
}

# The drill restores from the local backup dir: the newest manifest, chosen as `restore` chooses it,
# or the one named.
_lcb_drill_db_locked() {
    local db="$1" named="${2:-}" stamp verdict t head stamped scratch rc=0 tables tbl live restored live_head
    stamp="$(_lcb_stamp "$db")"
    _lcb_require_db "$db" || return 1
    verdict="$(_lcb_verdict "$db")"
    _LCB_RESTORED=""
    mkdir -p "$(dirname "$verdict")" && : > "$verdict" || return 1
    [ -n "$SPIRA_LC_BACKUP_SYNC_DIR" ] || { _lcb_drill_fail "$db" "SPIRA_LC_BACKUP_SYNC_DIR is empty — no local backup dir to restore from"; return 1; }
    if [ -n "$named" ]; then
        head="$(basename "$named")"; head="${head#*-}"
    else
        [ -r "$stamp" ] || { _lcb_drill_fail "$db" "$db: no stamp — nothing has been backed up"; return 1; }
        read -r t head _ < "$stamp"
    fi
    mkdir -p "$SPIRA_LC_BACKUP_DRILL_DIR" && scratch="$(mktemp -d "$SPIRA_LC_BACKUP_DRILL_DIR/$db.XXXXXX")" \
        || { _lcb_drill_fail "$db" "$db: cannot make a scratch dir under $SPIRA_LC_BACKUP_DRILL_DIR"; return 1; }
    _lcb_drill_mark "$db" "restore" "$scratch"
    local which
    if [ -n "$named" ]; then
        which=(--manifest "$named" --files "$(_lcb_sync_dir "$db")")
    else
        which=(--state "$(_lcb_work "$db")" --files "$(_lcb_sync_dir "$db")")
    fi
    local fails=() live_ns=0 restored_ns=0 t1 t2 t3
    _LCB_LAP="$(_lcb_now_ns)"
    stamped="$head"
    _lcb_restore "$scratch" "$scratch" "$db" _lcb_drill_admit "${which[@]}" \
        || { _lcb_drill_fail "$db" "$_LCB_WHY"; rm -rf "$scratch"; return 1; }
    live_head="$_LCB_LIVE_HEAD"
    tables="$(_lcb_sql "$db" -r csv -q "SHOW FULL TABLES AS OF '$head' WHERE Table_type='BASE TABLE'" 2>"$scratch/tables.err" | awk -F, 'NR>1{print $1}')"
    [ -n "$tables" ] || { _lcb_drill_fail "$db" "list tables as of $head: none listed: $(_lcb_text "$scratch/tables.err" "(no stderr)")"; rm -rf "$scratch"; return 1; }
    _lcb_drill_mark "$db" "row counts" "$scratch"
    for tbl in $tables; do
        t1="$(_lcb_now_ns)"
        live="$(_lcb_sql "$db" -r csv -q "SELECT COUNT(*) FROM \`$tbl\` AS OF '$head'" 2>"$scratch/live.err" | tail -n +2)"
        t2="$(_lcb_now_ns)"
        restored="$(_lcb_restored_sql "$scratch" "$scratch" "$db" restored "SELECT COUNT(*) FROM \`$tbl\` AS OF '$head'")"
        t3="$(_lcb_now_ns)"
        live_ns=$(( live_ns + t2 - t1 )); restored_ns=$(( restored_ns + t3 - t2 ))
        if [ -z "$live" ] || [ "$live" != "$restored" ]; then
            fails+=("count $tbl: live ${live:-?} != restored ${restored:-?}: live stderr: $(_lcb_text "$scratch/live.err" "(no stderr)"); $(_lcb_query_report "$scratch" restored)"); rc=1
        fi
    done
    _LCB_PHASES="${_LCB_PHASES:+$_LCB_PHASES, }live counts $(( live_ns / 1000000000 ))s, restored counts $(( restored_ns / 1000000000 ))s"
    [ "${#fails[@]}" = 0 ] || { t1="$(printf '%s\nlc-backup: drill: ' "${fails[@]}")"; _lcb_drill_fail "$db" "${t1%$'\n'lc-backup: drill: }" >/dev/null; }
    rm -rf "$scratch"
    if [ "$rc" = 0 ]; then
        local note="identical at $head, restore set ${_LCB_BYTES:-?} bytes"
        [ "$live_head" = "$head" ] || note="$note; restored head $live_head is newer than the stamped head $head"
        local line="lc-backup: drill ok — $db: $(printf '%s\n' "$tables" | wc -l) table(s) $note$(_lcb_phases_note)"
        printf '%s\n' "$line" > "$verdict"
        printf '%s\n' "$line"
        [ -n "$named" ] || date +%s > "$(dirname "$verdict")/drill.ok"
    fi
    return "$rc"
}

# Prints why the drill must not start now; prints nothing when it may. An unanswered probe defers.
_lcb_drill_busy() {
    local t0 ms db
    db="$(_lcb_dbs | head -1)"
    t0="$(date +%s%N)"
    _lcb_sql "$db" -q "SELECT 1" >/dev/null 2>&1 || { echo "live store did not answer a probe"; return; }
    ms=$(( ($(date +%s%N) - t0) / 1000000 ))
    [ "$ms" -le "$SPIRA_LC_BACKUP_DRILL_BUDGET_MS" ] || echo "live store probe took ${ms}ms, over the ${SPIRA_LC_BACKUP_DRILL_BUDGET_MS}ms budget"
}

_lcb_record_deferral() {
    local line db; line="$(cat)"; echo "$line"
    for db in "$@"; do
        mkdir -p "$(dirname "$(_lcb_verdict "$db")")" || continue
        printf '%s\n' "$line" > "$(dirname "$(_lcb_verdict "$db")")/drill.deferred"
        printf '%s\n' "$line" > "$(_lcb_verdict "$db")"
    done
}

_lcb_drill_wait_quiet() {
    local why t0; t0="$(date +%s)"
    while why="$(_lcb_drill_busy)"; [ -n "$why" ]; do
        if [ "$(date +%s)" -ge "$_LCB_DRILL_DEADLINE" ]; then
            echo "lc-backup: drill: DEFERRED past ${SPIRA_LC_BACKUP_DRILL_WAIT_SECS}s, never ran — $why (quiet wait $(( $(date +%s) - t0 ))s)" | _lcb_record_deferral "$@" >&2
            return 1
        fi
        echo "lc-backup: drill: deferring — $why"
        sleep "$SPIRA_LC_BACKUP_DRILL_POLL_SECS"
    done
}

# The control store's drill: restore the local copy of every uploaded object and prove it by
# fold-and-compare. It reads no live store, so a busy one never defers it.
_lcb_drill_control() {
    local verdict="$SPIRA_RUN/lc-backup/control/drill.verdict" scratch out rc line t0
    mkdir -p "$(dirname "$verdict")" "$SPIRA_LC_BACKUP_DRILL_DIR" || return 1
    scratch="$(mktemp -d "$SPIRA_LC_BACKUP_DRILL_DIR/control.XXXXXX")" \
        || { line="lc-backup: drill: control: cannot make a scratch dir under $SPIRA_LC_BACKUP_DRILL_DIR"; printf '%s\n' "$line" > "$verdict"; printf '%s\n' "$line" >&2; return 1; }
    _lcb_drill_mark control "admin-drill" "$scratch"
    # batch-job: a restore and a full fold of the control store's local copy
    t0="$(_lcb_now_ns)"
    out="$(spira-lc admin-drill --scratch "$scratch/restore" 2>&1)"; rc=$?
    _LCB_LAP="$t0"; _LCB_PHASES=""; _lcb_lap admin-drill
    rm -rf "$scratch"
    printf '%s\n' "$out"
    if [ "$rc" -eq 0 ]; then
        line="$(grep -m1 '^drill ok:' <<<"$out")"
        [ -n "$line" ] || { out="admin-drill printed no drill ok: line: $out"; rc=1; }
    fi
    if [ "$rc" -eq 0 ]; then
        echo "lc-backup: drill ok — control: $line$(_lcb_phases_note)" > "$verdict"
        date +%s > "$SPIRA_RUN/lc-backup/control/drill.ok"
    else
        printf 'lc-backup: drill: control: %s%s\n' "$out" "$(_lcb_phases_note)" > "$verdict"
    fi
    return "$rc"
}

cmd_drill() {
    local only="" db rc=0 manifest=""
    while [ $# -gt 0 ]; do
        case "$1" in
            --db) only="${2:?--db needs a value}"; shift 2 ;;
            --manifest) manifest="${2:?--manifest needs a value}"; shift 2 ;;
            *) echo "lc-backup.sh: drill: unknown argument '$1'" >&2; return 2 ;;
        esac
    done
    if [ -n "$manifest" ]; then
        { [ -n "$only" ] && [ "$only" != control ]; } || { echo "lc-backup.sh: drill: --manifest needs --db <database>" >&2; return 2; }
        [ -r "$manifest" ] || { echo "lc-backup.sh: drill: manifest '$manifest' is not readable" >&2; return 2; }
    fi
    _lcb_import_drill_stamps
    if [ -n "$SPIRA_LC_STORE_PATH" ] && { [ -z "$only" ] || [ "$only" = control ]; }; then
        _lcb_drill_control || rc=1
        [ "$only" = control ] && return "$rc"
        _lcb_drill_mark "" "between drills"
    fi
    _LCB_DRILL_DEADLINE=$(( $(date +%s) + SPIRA_LC_BACKUP_DRILL_WAIT_SECS ))
    _LCB_LAP="$(_lcb_now_ns)"; _LCB_PHASES=""
    _lcb_drill_mark "${only:-$(_lcb_dbs)}" "quiet wait"
    _lcb_drill_wait_quiet ${only:-$(_lcb_dbs)} || return 1
    _lcb_lap "quiet wait"
    _LCB_QUIET="$_LCB_PHASES"
    for db in ${only:-$(_lcb_dbs)}; do _lcb_drill_db "$db" "$manifest" || rc=1; _lcb_drill_mark "" "between drills"; done
    return "$rc"
}

# A stop is handled by the supervisor, not the drill: only it outlives the drill's children and subshells.
_lcb_drill_mark() {
    [ -z "${_LCB_DRILL_MARKS:-}" ] \
        || printf '%s\t%s\t%s\t%s\n' "$1" "$2" "${3:-}" "${_LCB_RESTORED:+$(_lcb_verdict_note)}" >> "$_LCB_DRILL_MARKS"
}

_lcb_drill_stopped() {
    local db phase scratch note last msg
    last="$(tail -n1 "$_LCB_DRILL_MARKS" 2>/dev/null)"
    # Not `IFS=tab read`: it drops an empty first field, and the phase would be taken for a database.
    db="${last%%$'\t'*}"; last="${last#*$'\t'}"
    phase="${last%%$'\t'*}"; note="${last##*$'\t'}"
    while IFS=$'\t' read -r _ _ scratch _; do [ -z "$scratch" ] || rm -rf "$scratch"; done < "$_LCB_DRILL_MARKS" 2>/dev/null
    msg="lc-backup: drill: stopped by the operator during ${phase:-start-up}$note"
    for db in $db; do mkdir -p "$(dirname "$(_lcb_verdict "$db")")" && printf '%s\n' "$msg" > "$(_lcb_verdict "$db")"; done
    printf '%s\n' "$msg" >&2
    command -v systemd-cat >/dev/null 2>&1 && printf '%s\n' "$msg" | systemd-cat -t lc-backup-drill -p notice
}

cmd_drill_supervised() {
    local body rc stopped=0
    mkdir -p "$SPIRA_RUN/lc-backup" || return 1
    _LCB_DRILL_MARKS="$SPIRA_RUN/lc-backup/.drill-marks.$$"
    : > "$_LCB_DRILL_MARKS" || return 1
    set -m
    cmd_drill "$@" &
    body=$!
    set +m
    trap 'stopped=1; kill -TERM -- "-$body" 2>/dev/null' TERM
    while wait "$body"; rc=$?; kill -0 "$body" 2>/dev/null; do :; done
    trap - TERM
    [ "$stopped" = 0 ] || { _lcb_drill_stopped; rc=0; }
    rm -f "$_LCB_DRILL_MARKS"
    _lcb_tell_times drill
    return "$rc"
}

_lcb_report() {
    printf '%s\n' "$1"
    mail send operator \
        --from "LC Backup <lc-backup@spira>" \
        --subject "lc-backup: $1" \
        --kind alert <<MAILEOF >/dev/null || printf 'lc-backup: mail send failed for: %s\n' "$1" >&2
## Alert
$1
MAILEOF
}

_lcb_tick() {
    local out state prev=ok
    out="$(_lcb_measure)" || out="unreadable"
    if _lcb_all_ok "$out"; then state=ok; else state=red; fi
    out="$(printf '%s' "$out" | tr '\n' ';')"
    [ -r "$STATE_FILE" ] && read -r prev < "$STATE_FILE"
    if [ "$state" = red ] && [ "$prev" != red ]; then
        _lcb_report "RED: a store has no good backup within ${SPIRA_LC_BACKUP_MAX_AGE}s ($out) — losing its disk now loses its data and history"
    elif [ "$state" = ok ] && [ "$prev" = red ]; then
        _lcb_report "CLEAR: every store has a fresh backup again ($out)"
    fi
    mkdir -p "$(dirname "$STATE_FILE")"
    printf '%s\n' "$state" > "$STATE_FILE.tmp" && mv "$STATE_FILE.tmp" "$STATE_FILE"
}

cmd_health() {
    [ -r "$HEALTH_FILE" ] || { echo "lc-backup: never polled ($HEALTH_FILE absent)" >&2; return 1; }
    local t iv age
    read -r t iv < "$HEALTH_FILE"
    case "$t" in ''|*[!0-9]*) t=0 ;; esac
    case "$iv" in ''|*[!0-9]*) iv=900 ;; esac
    age=$(( $(date +%s) - t ))
    if [ "$age" -gt $(( 3 * iv )) ]; then
        echo "lc-backup: last poll ${age}s ago (interval ${iv}s) — the watcher is hung or dead" >&2
        return 1
    fi
}

cmd_watch() {
    local interval=900 ticks="" tick=0
    while [ $# -gt 0 ]; do
        case "$1" in
            --interval) interval="${2:?--interval needs a value}"; shift 2 ;;
            --ticks)    ticks="${2:?--ticks needs a value}"; shift 2 ;;
            *) echo "lc-backup.sh: watch: unknown argument '$1'" >&2; return 2 ;;
        esac
    done
    while :; do
        _lcb_tick
        mkdir -p "$(dirname "$HEALTH_FILE")"
        printf '%s %s\n' "$(date +%s)" "$interval" > "$HEALTH_FILE.tmp" && mv "$HEALTH_FILE.tmp" "$HEALTH_FILE"
        tick=$((tick + 1))
        [ -n "$ticks" ] && [ "$tick" -ge "$ticks" ] && return 0
        sleep "$interval"
    done
}

if [ "${BASH_SOURCE[0]}" = "${0}" ]; then
    case "${1:-}" in
        run)    cmd_run; exit $? ;;
        age)    shift; cmd_age "$@"; exit $? ;;
        drill)  shift; cmd_drill_supervised "$@"; exit $? ;;
        restore) shift; cmd_restore "$@"; exit $? ;;
        watch)  shift; cmd_watch "$@" ;;
        health) cmd_health; exit $? ;;
        complete) cmd_complete; exit $? ;;
        heads) shift; cmd_heads "$@"; exit $? ;;
        explain) cmd_explain; exit $? ;;
        explain-drill) cmd_explain_drill; exit $? ;;
        *) echo "usage: lc-backup.sh run | age [--now EPOCH] | drill [--db NAME [--manifest FILE]] | restore --from DIR --db DB --into DATA_DIR | watch [--interval S] [--ticks N] | health | complete | heads [DB...] | explain | explain-drill" >&2
           exit 2 ;;
    esac
fi
