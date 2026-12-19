#!/usr/bin/env bash
#
# lake-query.sh — the session lake's five tables, as DuckDB views over the bucket. Every query
# lists the files again, so an attempt or job record uploaded since is in the next answer. The
# tables only read; nothing here writes to the bucket or to a local file.
#
# usage:
#   lake-query.sh <sessions|entries|thinking|fences|jobs> [<where-clause>]   rows, as JSON
#   lake-query.sh sql <query>                                                 any query over the tables
#
# Runs on the Spira machine with the reader's stored key, never in a builder session.
# covers: spira/conf.sh spira/deps.toml
set -uo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
. "$HERE/conf.sh"

die() { printf 'lake-query: %s\n' "$*" >&2; exit "${2:-1}"; }
sqlstr() { printf "'%s'" "${1//\'/\'\'}"; }

cmd="${1:-}"; shift || true
case "$cmd" in
    sessions|entries|thinking|fences|jobs) query="SELECT * FROM $cmd${1:+ WHERE $1}" ;;
    sql) query="${1:?query required}" ;;
    *) die "usage: lake-query.sh <sessions|entries|thinking|fences|jobs> [<where>] | sql <query>" 2 ;;
esac

[ -n "${SPIRA_LAKE_READ_URL:-}" ] || die "SPIRA_LAKE_READ_URL is not set, so there is no lake to read"
spira_require duckdb || exit 1

base="${SPIRA_LAKE_READ_URL%/}"
setup=""
case "$base" in
    file://*) base="${base#file://}" ;;
    s3://*)
        [ -n "${SPIRA_LAKE_READ_REGION:-}" ] || die "SPIRA_LAKE_READ_REGION is not set; an s3:// lake needs it"
        [ -n "${SPIRA_LAKE_READ_KEY_FILE:-}" ] || die "SPIRA_LAKE_READ_KEY_FILE is not set; an s3:// lake needs the reader's key"
        keyline() { sed -n "s/^[[:space:]]*$1=//p" "$SPIRA_LAKE_READ_KEY_FILE" | head -n1; }
        id="$(keyline AWS_ACCESS_KEY_ID)" || die "SPIRA_LAKE_READ_KEY_FILE: unreadable"
        secret="$(keyline AWS_SECRET_ACCESS_KEY)"
        [ -n "$id" ] && [ -n "$secret" ] || die "SPIRA_LAKE_READ_KEY_FILE holds no AWS_ACCESS_KEY_ID and AWS_SECRET_ACCESS_KEY"
        setup="INSTALL httpfs; LOAD httpfs;
CREATE SECRET lake (TYPE s3, KEY_ID $(sqlstr "$id"), SECRET $(sqlstr "$secret"), REGION $(sqlstr "$SPIRA_LAKE_READ_REGION"));"
        ;;
    *) die "SPIRA_LAKE_READ_URL must be s3://bucket/prefix or file://dir" ;;
esac
b="$(sqlstr "$base")"

# A group of views is defined only when the query names one of its tables, so a lake that holds
# no job records yet still answers a question about sessions.
mentions() { local t; for t in "$@"; do [[ "$query" == *"$t"* ]] && return 0; done; return 1; }
views=""
if mentions saga_lines entries sessions thinking; then views+="$(cat <<SQL
CREATE VIEW saga_lines AS
SELECT regexp_extract(filename, '([^/]+)/([^/]+)\.saga\.zst\$', 1) AS job,
       regexp_extract(filename, '([^/]+)/([^/]+)\.saga\.zst\$', 2) AS attempt,
       regexp_extract(filename, 'repo=([^/]*)/', 1) AS repo,
       regexp_extract(filename, 'date=([^/]*)/', 1) AS day,
       row_number() OVER (PARTITION BY filename) AS seq,
       line::JSON AS j
FROM read_csv($b || '/sessions/repo=*/date=*/*/*.saga.zst', columns={'line': 'VARCHAR'},
              delim=chr(1), quote='', escape='', header=false, filename=true, compression='zstd')
WHERE line LIKE '{%';

CREATE VIEW entries AS
SELECT job, attempt, repo, day, seq,
       epoch_ms((j->>'\$.at')::BIGINT) AS ts,
       j->>'\$.entry' AS entry,
       j->>'\$.sort' AS sort,
       j->>'\$.speaker' AS speaker,
       j->>'\$.id' AS call_id,
       j->>'\$.name' AS call_name,
       j->>'\$.kind' AS call_kind,
       j->>'\$.outcome' AS outcome,
       coalesce(j->>'\$.text', j->>'\$.detail.value', j->>'\$.output.value') AS text,
       j AS body
FROM saga_lines;

CREATE VIEW sessions AS
SELECT job, attempt, repo, day,
       count(*) AS entries,
       min(ts) AS started_at,
       max(ts) AS ended_at,
       max(body->>'\$.tool') FILTER (WHERE entry = 'session_opened') AS tool,
       max(body->>'\$.model.value') FILTER (WHERE entry = 'session_opened') AS model,
       count(*) FILTER (WHERE entry = 'call_started') AS calls,
       arg_max(outcome, seq) FILTER (WHERE entry = 'turn_ended') AS last_turn_outcome
FROM entries
GROUP BY job, attempt, repo, day;

CREATE VIEW thinking AS
SELECT job, attempt, repo, day, seq, ts, text, next_call_id, next_call_name, next_call_kind
FROM (
    SELECT *,
           first_value(CASE WHEN entry = 'call_started' THEN call_id END IGNORE NULLS) OVER nxt AS next_call_id,
           first_value(CASE WHEN entry = 'call_started' THEN call_name END IGNORE NULLS) OVER nxt AS next_call_name,
           first_value(CASE WHEN entry = 'call_started' THEN call_kind END IGNORE NULLS) OVER nxt AS next_call_kind
    FROM entries
    WINDOW nxt AS (PARTITION BY job, attempt ORDER BY seq ROWS BETWEEN 1 FOLLOWING AND UNBOUNDED FOLLOWING)
)
WHERE entry = 'message' AND sort = 'thinking';
SQL
)
"; fi
if mentions fences; then views+="$(cat <<SQL
CREATE VIEW fences AS
SELECT regexp_extract(filename, '([^/]+)/([^/]+)\.raw\.zst\$', 1) AS job,
       regexp_extract(filename, '([^/]+)/([^/]+)\.raw\.zst\$', 2) AS attempt,
       regexp_extract(filename, 'repo=([^/]*)/', 1) AS repo,
       regexp_extract(filename, 'date=([^/]*)/', 1) AS day,
       row_number() OVER (PARTITION BY filename) AS seq,
       j->>'\$.hook_id' AS hook_id,
       j->>'\$.hook_name' AS hook_name,
       j->>'\$.hook_event' AS hook_event,
       try_cast(json_extract_string(j, '$.exit_code') AS INTEGER) AS exit_code,
       j->>'\$.outcome' AS outcome,
       j->>'\$.stdout' AS stdout,
       j->>'\$.stderr' AS stderr
FROM (SELECT filename, line::JSON AS j
      FROM read_csv($b || '/sessions/repo=*/date=*/*/*.raw.zst', columns={'line': 'VARCHAR'},
                    delim=chr(1), quote='', escape='', header=false, filename=true, compression='zstd')
      WHERE line LIKE '{%')
WHERE json_extract_string(j, '\$.type') = 'system' AND json_extract_string(j, '\$.subtype') = 'hook_response';
SQL
)
"; fi
if mentions jobs; then views+="$(cat <<SQL
CREATE VIEW jobs AS
SELECT coalesce(j->>'\$.bead.bead_id', regexp_extract(filename, '([^/]+)\.json\$', 1)) AS job,
       try_cast(j->>'\$.bead.builder_claims' AS INTEGER) AS attempt,
       regexp_extract(filename, 'date=([^/]*)/', 1) AS day,
       j->>'\$.bead.repo' AS repo,
       j->>'\$.bead.state' AS state,
       j->>'\$.bead.reason' AS reason,
       j->>'\$.bead.disposition' AS disposition,
       j->>'\$.bead.disposition_note' AS disposition_note,
       j->>'\$.bead.tip' AS tip,
       j->>'\$.delivery.batch_id' AS round,
       j->>'\$.delivery.pr' AS pr,
       j->>'\$.delivery.merge_sha' AS merge_sha,
       j->>'\$.delivery.state' AS delivery_state,
       NULL::VARCHAR AS failed_tests,
       NULL::VARCHAR AS judge_verdict
FROM (SELECT filename, content::JSON AS j
      FROM read_text($b || '/jobs/date=*/*.json'));
SQL
)
"; fi

# The SQL goes in on stdin: a key in a -c argument shows in the process list.
# Setup and view statements answer into /dev/null, so stdout is the query's rows alone.
duckdb -json <<SQL
.output /dev/null
$setup
$views
.output stdout
$query;
SQL
