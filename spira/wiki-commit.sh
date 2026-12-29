#!/usr/bin/env bash
# wiki-commit.sh <wiki-dir> <message>
# Reads filenames (one per line) from stdin. Acquires an exclusive lock on the
# wiki checkout, stages each file, commits, and pushes. Serialises concurrent
# callers; commits only the named paths (--only), leaving anything else staged untouched.
# Exits 0 on success or nothing-to-commit, 1 on lock, stage, commit or push error; a failed
# push undoes the commit (HEAD returns to where it was, the named paths stay modified).
set -uo pipefail
wiki="${1:?wiki-commit.sh: wiki dir required}"
msg="${2:?wiki-commit.sh: commit message required}"
[ -d "$wiki/.git" ] || { printf 'wiki-commit.sh: %s: not a git checkout\n' "$wiki" >&2; exit 1; }

files=""
while IFS= read -r f; do
    [ -n "$f" ] && files="${files:+$files$'\n'}$f"
done
[ -n "$files" ] || exit 0

{ exec {_wc_lockfd}>"$wiki/.git/spira-commit.lock"; } 2>/dev/null \
    || { printf 'wiki-commit.sh: cannot open lock for %s\n' "$wiki" >&2; exit 1; }
flock "${_wc_lockfd}"

paths=()
while IFS= read -r f; do
    [ -n "$f" ] || continue
    # A directory path stages everything beneath it — every file a caller never named,
    # indistinguishable from `git add -A` for that subtree. Callers name files; refuse
    # anything that isn't one rather than silently sweeping it in.
    if [ -d "$wiki/$f" ]; then
        printf 'wiki-commit.sh: refusing directory path %s — name the files, not the directory\n' "$f" >&2
        continue
    fi
    add_deadline=$((SECONDS + ${WIKI_COMMIT_LOCK_WAIT:-10}))
    while :; do
        locked_before=0; [ -e "$wiki/.git/index.lock" ] && locked_before=1
        add_err=$(git -C "$wiki" add -- "$f" 2>&1) && break
        if { [ "$locked_before" -eq 1 ] || [ -e "$wiki/.git/index.lock" ]; } && [ "$SECONDS" -lt "$add_deadline" ]; then
            sleep 0.2; continue
        fi
        printf 'wiki-commit.sh: git add %s failed:\n%s\n' "$f" "$add_err" >&2
        if [ -e "$wiki/.git/index.lock" ]; then
            age=$(( $(date +%s) - $(stat -c %Y "$wiki/.git/index.lock") ))
            holder="holder unknown"; if command -v fuser >/dev/null; then holder=held; fuser "$wiki/.git/index.lock" >/dev/null 2>&1 || holder="held by no process"; fi
            printf 'wiki-commit.sh: %s/.git/index.lock is %ss old, %s; clear it yourself if stale (this tool never removes another process lock)\n' "$wiki" "$age" "$holder" >&2
        fi
        exec {_wc_lockfd}>&-
        exit 1
    done
    if ! git -C "$wiki" ls-files --error-unmatch -- "$f" >/dev/null 2>&1 \
        && ! git -C "$wiki" cat-file -e "HEAD:$f" 2>/dev/null; then
        printf 'wiki-commit.sh: %s is not in the index after add — nothing was staged\n' "$f" >&2
        exec {_wc_lockfd}>&-
        exit 1
    fi
    paths+=("$f")
done <<< "$files"

if [ "${#paths[@]}" -eq 0 ] || git -C "$wiki" diff --cached --quiet -- "${paths[@]}" 2>/dev/null; then
    exec {_wc_lockfd}>&-
    exit 0
fi

rc=0
before=$(git -C "$wiki" rev-parse HEAD 2>/dev/null)
git -C "$wiki" commit --only -m "$msg" -- "${paths[@]}" >/dev/null || rc=$?
if [ "$rc" -eq 0 ]; then
    committed="$(git -C "$wiki" show --name-only --format= HEAD 2>/dev/null | sort)"
    named="$(git -C "$wiki" diff --name-only HEAD~1 HEAD -- "${paths[@]}" 2>/dev/null | sort)"
    if [ "$committed" != "$named" ]; then
        printf 'wiki-commit.sh: HEAD names paths beyond those given:\n%s\n' "$committed" >&2
        rc=1
    fi
fi
if [ "$rc" -eq 0 ]; then
    ours=$(git -C "$wiki" rev-parse HEAD)
    if ! perr=$(spira-config outside --within 30 git -C "$wiki" push 2>&1); then  # batch-job: network push to the brain remote
        rc=1
        if [ "$(git -C "$wiki" rev-parse HEAD)" = "$ours" ]; then
            git -C "$wiki" reset -q --soft "$before" && git -C "$wiki" reset -q -- "${paths[@]}" \
                || printf 'wiki-commit.sh: could not undo the commit %s\n' "$ours" >&2
            printf 'wiki-commit.sh: push failed:\n%s\n' "$perr" >&2
        else
            printf 'wiki-commit.sh: HEAD moved past %s — commit left in place\n' "$ours" >&2
        fi
    fi
fi
exec {_wc_lockfd}>&-
exit "$rc"
