#!/usr/bin/env bash
# target-clean.sh — make a reused cargo target safe for the tree at <root>: the ONE selective
# clean (sp-ke0uk8), called by spira/unit-tests.sh and by a dwarf's build-directory lease
# (spira-config build_dir). The target is ${CARGO_TARGET_DIR:-<root>/target}.
#
#   target-clean.sh <root>            clean what differs from the recorded tree, then record <root>
#   target-clean.sh --release <root>  a lease's release: drop each unit since the last release
#                                     that another checkout compiled; for what differs from the
#                                     record or was modified since it was written, keep each unit
#                                     built after the edit, clean the rest, then record <root>
#   target-clean.sh --stamp <root>    mark the target's units as built from the recorded tree:
#                                     hashes nothing, cleans nothing
#
# A target is shared by every tree built in it and cargo trusts mtimes across them, so a
# workspace crate whose bytes differ from the tree it was last built from is cleaned;
# dependencies stay warm. ONLY THOSE CRATES (sp-ipwlic, over-broad-scopes #8): the record is a
# manifest of per-file hashes over the workspace crates' own files, the workspace-wide build
# inputs, and every file outside a crate that a crate's dep-info names (include_str! targets),
# so an amend that edits a doc cleans nothing and one that edits a crate cleans that crate
# (cargo rebuilds its dependents from the changed fingerprint). A changed build input, a missing
# record, or a tree that cannot be hashed cleans the whole workspace. Outside a release the only
# such inputs are .cargo/config.toml, .cargo/config and a root Cargo.toml holding a [package]:
# cargo keys or fingerprints every unit by the rest (root manifest, lockfile, toolchain pin). A
# tree with no Cargo.toml is no cargo workspace: nothing to clean or record.
#
# A .cargo config is judged without its [target.*] runner, which runs a binary and compiles none:
# testenv's sandbox binds a runner-less overlay over it, and both views must record one hash.
#
# Every run but a stamp writes .target-clean-report.json in the target at exit: what it removed,
# and for a failed run the step that failed and its error text. A failure that leaves the
# workspace units in doubt drops every member's units and keeps the dependencies.
#
# The record cannot name a build made without this script, and cargo can call such a unit fresh
# for a different tree. So every run but a release first drops each workspace unit built after
# the stamp. A release judges them instead: the lease holder's own are judged by edit time, and
# any other checkout's goes, because cargo names a unit the same in every checkout. The mark of
# the last release bounds what is judged, and only a release moves it: a build in another checkout
# can re-record and stamp the target, and a unit re-pointed since still names where it was built.
set -uo pipefail
release=""
stamp_only=""
case "${1:-}" in
  --release) release=1; shift ;;
  --stamp) stamp_only=1; shift ;;
esac
ROOT="${1:?usage: target-clean.sh [--release|--stamp] <root>}"
TARGET="${CARGO_TARGET_DIR:-}"
REPORT="$TARGET/.target-clean-report.json"
failed_step=""
failed_error=""
acts=()
# fail <step> <error text>: name the failing step and its error, print it, and exit.
fail() {
  failed_step="$1"
  failed_error="${2:0:2000}"
  [ -z "$failed_error" ] || printf '%s\n' "$failed_error" >&2
  exit 2
}
json_escape() {
  local s
  s="$(printf '%s' "$1" | tr -d '\000-\010\013\014\016-\037')"
  s="${s//\\/\\\\}"
  s="${s//\"/\\\"}"
  s="${s//$'\n'/\\n}"
  s="${s//$'\t'/\\t}"
  s="${s//$'\r'/\\r}"
  printf '%s' "$s"
}
# The arguments as a JSON array of strings; they are package names and build-input paths, which need no escaping.
json_list() {
  local sep="" s
  printf '['
  for s in "$@"; do printf '%s"%s"' "$sep" "$s"; sep=,; done
  printf ']'
}
# add_act <branch> <cause> <inputs json> <crates json> <bytes|null> <files|null>
add_act() {
  acts+=("{\"branch\":\"$1\",\"cause\":\"$2\",\"inputs\":$3,\"crates\":$4,\"bytes\":$5,\"files\":$6}")
}
write_report() {
  local rc=$? IFS=, failed=""
  [ -z "$stamp_only" ] && [ -n "$TARGET" ] && [ -d "$TARGET" ] || return 0
  if [ "$rc" -ne 0 ] && [ -z "$release" ]; then
    case "$failed_step" in
      drop-units-after-stamp|workspace-clean|per-crate-clean|record-write) IFS= drop_workspace_units || true ;;
    esac
  fi
  [ -z "$failed_step" ] || failed=",\"failed\":{\"step\":\"$failed_step\",\"error\":\"$(json_escape "$failed_error")\"}"
  printf '{"at":"%s","rc":%d,"acts":[%s]%s}\n' "$(date -u '+%Y-%m-%dT%H:%M:%S.%NZ')" "$rc" "${acts[*]}" "$failed" > "$REPORT"
}
trap write_report EXIT
cd_error="$(cd "$ROOT" 2>&1 >/dev/null)" || fail root-missing "$cd_error"
cd "$ROOT"
ROOT="$(pwd -P)"
TARGET="${CARGO_TARGET_DIR:-$ROOT/target}"
REPORT="$TARGET/.target-clean-report.json"
# An earlier run's report must not be taken for this one's.
[ -n "$stamp_only" ] || rm -f "$REPORT"
[ -f Cargo.toml ] || exit 0
BUILT="$TARGET/.unit-tests-built-manifest"
STAMP="$TARGET/.unit-tests-built-stamp"
GONE="$TARGET/.unit-tests-built-gone"
RELEASED="$TARGET/.target-clean-released"
# record_gone <why>: why $BUILT was removed and not rewritten, for the next missing-record act.
record_gone() { printf '%s\n' "$1" > "$GONE"; }
if [ -n "$stamp_only" ]; then
  stamp_error="$(mkdir -p "$TARGET" 2>&1 && touch "$STAMP" 2>&1)" || fail target-unwritable "$stamp_error"
  exit 0
fi
unit_bytes=0
unit_files=0
remove_error=""
clean_error=""
# Remove the unit whose fingerprint directory is $1 (the new layout's whole unit with it),
# counting it into unit_bytes and unit_files only once it is gone.
remove_unit() {
  local b f
  case "$1" in */fingerprint) set -- "${1%/fingerprint}" ;; esac
  b="$(du -sb -- "$1" | cut -f1)"
  f="$(find "$1" -type f | wc -l)"
  remove_error="$(rm -rf -- "$1" 2>&1)" || { remove_error="${remove_error:-rm -rf $1 failed}"; return 1; }
  unit_bytes=$((unit_bytes + ${b:-0}))
  unit_files=$((unit_files + f))
}
# add_units_act <branch> [package]...: the units removed, when any package lost one.
add_units_act() {
  local branch="$1"
  shift
  [ "$#" -eq 0 ] || add_act "$branch" "" '[]' "$(json_list "$@")" "$unit_bytes" "$unit_files"
}
# cargo_clean <branch> <cause> <inputs json> <crates json> <cargo clean args>...: print what cargo
# said and record the act with cargo's own count of what it removed; null where it gave none.
cargo_clean() {
  local branch="$1" cause="$2" inputs="$3" crates="$4" out rc bytes=null files=null unit=1
  shift 4
  out="$(CARGO_TERM_COLOR=never cargo clean "$@" 2>&1)"
  rc=$?
  [ "$rc" -eq 0 ] || clean_error="${out:-cargo clean exited $rc}"
  [ -z "$out" ] || printf '%s\n' "$out" >&2
  local summary='Removed ([0-9]+) (files?|director[a-z]+)(, ([0-9.]+)(B|KiB|MiB|GiB|TiB) total)?'
  if [[ "$out" =~ $summary ]]; then
    files="${BASH_REMATCH[1]}"
    case "${BASH_REMATCH[2]}" in director*) files=0 ;; esac
    case "${BASH_REMATCH[5]}" in
      KiB) unit=1024 ;;
      MiB) unit=1048576 ;;
      GiB) unit=1073741824 ;;
      TiB) unit=1099511627776 ;;
    esac
    if [ -n "${BASH_REMATCH[4]}" ]; then
      bytes="$(awk -v n="${BASH_REMATCH[4]}" -v u="$unit" 'BEGIN { printf "%.0f", n * u }')"
    elif [ "${BASH_REMATCH[1]}" = 0 ]; then
      bytes=0
    fi
  fi
  add_act "$branch" "$cause" "$inputs" "$crates" "$bytes" "$files"
  return "$rc"
}
DEPS_DIR="$TARGET/debug/deps"
rm -f "$TARGET/.unit-tests-built-tree"
roots=(Cargo.toml Cargo.lock rust-toolchain.toml rust-toolchain .cargo/config.toml .cargo/config)
# The strings of the root manifest's array $1, one per line.
manifest_list() {
  awk -v key="^$1[[:space:]]*=" '$0 ~ key {on=1} on{line=$0; sub(/#.*/,"",line); while (match(line, /"[^"]*"/)) { print substr(line, RSTART+1, RLENGTH-2); line=substr(line, RSTART+RLENGTH) } if (line ~ /\]/) exit}' Cargo.toml
}
mapfile -t excluded < <(manifest_list exclude)
# The paths member entry $1 names: itself, or what its glob matches less the excluded paths.
member_paths() {
  case "$1" in
    *[*?[]*) ;;
    *) printf '%s\n' "$1"; return ;;
  esac
  local p x
  (shopt -s nullglob; IFS=; for p in ${1%/}; do printf '%s\n' "$p"; done) | LC_ALL=C sort |
    while IFS= read -r p; do
      for x in "${excluded[@]}"; do [ "$p" != "${x%/}" ] || continue 2; done
      printf '%s\n' "$p"
    done
}
# A path two entries name is one member.
members=()
declare -A is_member=()
while IFS= read -r m; do
  [ -n "$m" ] && [ -f "$m/Cargo.toml" ] && [ -z "${is_member[$m]-}" ] || continue
  is_member[$m]=1
  members+=("$m")
done < <(manifest_list members | while IFS= read -r e; do member_paths "$e"; done)
package_name() {
  awk '/^\[package\]/{p=1;next} /^\[/{p=0} p && /^name[[:space:]]*=/{gsub(/.*=[[:space:]]*"|".*/,""); print; exit}' "$1/Cargo.toml"
}
# The fingerprint directories of package $1's units in every profile of the folder, one per line;
# with $2 = nested, only those a level below a profile. A unit is .fingerprint/<package>-<hash>
# before cargo 1.100 and build/<package>/<hash>/fingerprint since; a folder can hold both.
units_of() {
  local d hash tops=()
  [ "${2:-}" = nested ] || tops=("$TARGET"/*/.fingerprint/"$1"-* "$TARGET"/*/build/"$1"/*/fingerprint)
  for d in "${tops[@]}" "$TARGET"/*/*/.fingerprint/"$1"-* "$TARGET"/*/*/build/"$1"/*/fingerprint; do
    [ -d "$d" ] || continue
    unit_hash_of "$d"
    case "$hash" in *[!0-9a-f]*|"") continue ;; esac
    printf '%s\n' "$d"
  done
}
# The hash of the unit whose fingerprint directory is $1, left in the caller's hash.
unit_hash_of() {
  case "$1" in
    */fingerprint) hash="${1%/fingerprint}"; hash="${hash##*/}" ;;
    *) hash="${1##*-}" ;;
  esac
}
# remove_member_units [nested]: every member's units that units_of names; the members that lost
# one are left in member_units, and unit_bytes and unit_files count what went.
remove_member_units() {
  local m name u hit depth="${1:-}"
  member_units=()
  unit_bytes=0
  unit_files=0
  for m in "${members[@]}"; do
    name="$(package_name "$m")"
    [ -n "$name" ] || continue
    hit=""
    while IFS= read -r u; do
      [ -n "$u" ] || continue
      remove_unit "$u" || return 1
      hit=1
    done < <(units_of "$name" "$depth")
    [ -z "$hit" ] || member_units+=("$name")
  done
}
# Remove every member's units and the record: the dependencies stay warm.
drop_workspace_units() {
  local m name names=()
  remove_member_units || return 1
  for m in "${members[@]}"; do
    name="$(package_name "$m")"
    [ -z "$name" ] || names+=("$name")
  done
  rm -f "$BUILT" 2>/dev/null && record_gone clean-failed 2>/dev/null || return 1
  add_act failed-clean "" '[]' "$(json_list "${names[@]}")" "$unit_bytes" "$unit_files"
}
# stamps_of <file>...: stamp[<file>] is its mtime in ns, set for the files that exist, by one stat.
declare -A stamp=()
stamps_of() {
  local t f
  stamp=()
  [ "$#" -gt 0 ] || return 0
  while read -r t f; do stamp[$f]="${t/./}"; done < <(stat -c '%.9Y %n' -- "$@" 2>/dev/null)
}
ns() { local t; t="$(stat -c "$1" -- "$2" 2>/dev/null)" || return 1; printf '%s' "${t/./}"; }
# The paths dep-info on stdin names that lie in this tree, relative to it. Cargo writes them
# relative to the workspace or absolute, and a shared target's older units name sibling trees.
siblings="$(dirname -- "$ROOT")"
dep_paths() {
  sed '/^#/d' | tr ' ' '\n' | sed -e "s|^$siblings/[^/]*/|$ROOT/|" -e 's/:$//' -e '/^$/d' | LC_ALL=C sort -u |
    xargs -r -d '\n' realpath -ms --relative-base="$ROOT" -- | sed '/^\//d'
}
# The files outside every member that some crate's last build read. An in-tree target's own
# outputs are named there too and are not sources.
extras() {
  local dirs=() d
  for d in "$TARGET"/*/deps "$TARGET"/*/*/deps; do [ ! -d "$d" ] || dirs+=("$d"); done
  # A build script's run unit has a run/ beside its out/, and what it wrote there is no dep-info.
  for d in "$TARGET"/*/build/*/*/out "$TARGET"/*/*/build/*/*/out; do
    [ ! -d "$d" ] || [ -d "${d%/out}/run" ] || dirs+=("$d")
  done
  [ "${#dirs[@]}" -gt 0 ] || return 0
  find "${dirs[@]}" -maxdepth 1 -name '*.d' -print0 2>/dev/null | xargs -0r cat 2>/dev/null \
    | dep_paths | LC_ALL=C sort -u | while IFS= read -r f; do
      inside=0
      case "$f" in target/*) inside=1 ;; esac
      for m in "${members[@]}"; do case "$f" in "$m"/*) inside=1; break ;; esac; done
      [ "$inside" = 1 ] || [ ! -f "$f" ] || printf '%s\0' "$f"
    done
}
# The settings of cargo config $1 that can change a unit. A file with a multi-line string is
# printed whole: a line inside one is no comment.
canonical_cargo_config() {
  awk -v multiline='"""|\047\047\047' '
    { raw = raw $0 "\n"; sub(/[[:space:]]+$/, "") }
    /^$/ || /^[[:space:]]*#/ { next }
    $0 ~ multiline { whole = 1 }
    /^[[:space:]]*\[/ {
      in_target = /^[[:space:]]*\[[[:space:]]*target[[:space:]]*\./
      header = in_target ? $0 "\n" : ""
      if (!in_target) out = out $0 "\n"
      next
    }
    in_target && /^[[:space:]]*runner[[:space:]]*=/ { next }
    { out = out header $0 "\n"; header = "" }
    END { printf "%s", whole ? raw : out }
  ' "$1"
}
# Rewrite each .cargo config's line of a sha256sum listing to the hash of its canonical text.
hash_cargo_configs_canonically() {
  local line f h
  while IFS= read -r line; do
    f="${line:66}"
    case "$f" in
      .cargo/config.toml|.cargo/config)
        h="$(canonical_cargo_config "$f" | sha256sum)" || return 1
        line="${h%% *}  $f" ;;
    esac
    printf '%s\n' "$line"
  done
}
manifest="$({ for r in "${roots[@]}"; do [ -f "$r" ] && printf '%s\0' "$r"; done
              [ "${#members[@]}" -gt 0 ] && find "${members[@]}" -path '*/target' -prune -o -type f -print0
              extras; } | LC_ALL=C sort -zu | xargs -0r sha256sum | hash_cargo_configs_canonically)" || manifest=""
[ "${#members[@]}" -gt 0 ] || manifest=""
mkdir_error="$(mkdir -p "$TARGET" 2>&1)" || fail target-unwritable "$mkdir_error"
if [ -z "$release" ] && [ ! -e "$RELEASED" ]; then
  mark_error="$(touch "$RELEASED" 2>&1)" || fail target-unwritable "$mark_error"
fi
if [ -n "$release" ] && [ -z "$manifest" ]; then
  rm -f "$BUILT" 2>/dev/null && record_gone release-unhashable-tree 2>/dev/null || fail record-write "cannot record release-unhashable-tree in $TARGET"
  exit 0
fi
# clean_all <cause> [input]...: the changed build inputs, or why the record is missing.
clean_all() {
  local cause="$1"
  shift
  local had=""
  [ ! -f "$BUILT" ] || { had=1; record_gone clean-failed; }
  rm_error="$(rm -f "$BUILT" 2>&1)" || fail workspace-clean "$rm_error"
  cargo_clean whole-workspace "$cause" "$(json_list "$@")" '[]' --workspace ||
    { record_gone clean-failed; fail workspace-clean "$clean_error"; }
  # cargo clean reaches this target's profiles, not a build directory nested in it.
  remove_member_units nested || { record_gone clean-failed; fail workspace-clean "$remove_error"; }
  add_units_act nested-units "${member_units[@]}"
  # An unhashable tree writes no record to drop the reason, and this clean did not fail.
  [ -n "$manifest" ] || [ -z "$had" ] || rm -f "$GONE"
}
# Which checkout linked output $1 of member directory $2's unit $3: "here", "elsewhere", or
# nothing when the output does not say. A linked output holds a compile directory per compile
# unit, its dependencies' among them: only its own count, known by the unit hash in a split
# unit's dwo name, else by the member's source path. $4, when set, is a mount the tree was
# compiled at: it reads as the tree.
linked_in() {
  local dir="${2%/}" mount="${4-}" info
  [ "$dir" != . ] || dir=src
  info="$(readelf --debug-dump=info --debug-dump=no-follow-links --dwarf-depth=1 "$1" 2>/dev/null)" ||
    { echo elsewhere; return; }
  awk -v root="$ROOT" -v mount="${mount:-$ROOT}" -v dwo="-$3." -v source="$dir/" '
    function value() { sub(/^[^:]*:[[:space:]]*(\([^)]*\):[[:space:]]*)?/, ""); return $0 }
    function ours() { return comp == root || comp == mount }
    function judge() {
      if (index(split_name, dwo)) { if (ours()) here = 1; else other = 1 }
      else if (index(name, source) == 1 && index(name, "/@/")) { if (ours()) named_here = 1; else named_other = 1 }
      comp = name = split_name = ""
    }
    /Compilation Unit @/ { judge() }
    /DW_AT_comp_dir/ { comp = value(); next }
    /DW_AT_(GNU_)?dwo_name/ { split_name = value(); next }
    /DW_AT_name/ { name = value() }
    END {
      judge()
      if (here) print "here"; else if (other || named_other) print "elsewhere"; else if (named_here) print "here"
    }' <<< "$info"
}
# The compiled outputs under <profile>/deps, by <profile>/<unit hash>. A profile's deps holds
# tens of thousands of files, so it is listed once.
declare -A outputs=() listed=()
list_outputs() {
  local f name
  [ -z "${listed[$1]-}" ] || return 0
  listed[$1]=1
  while IFS= read -r f; do
    name="${f##*/}"
    name="${name%.*}"
    outputs[$1/${name##*-}]+="$f"$'\n'
  done < <(find "$1/deps" -maxdepth 1 -type f ! -name '*.d' ! -name '*.o' ! -name '*.dwo' 2>/dev/null)
}
# Which checkout compiled unit $1 of member directory $2, from all its outputs, left in
# origin_of. A library names its sources by absolute path: all of a unit's libraries are read
# by one grep, never one per file, and no step here forks a subshell for its answer.
origin_of=""
unit_origin() {
  local u="$1" hash f said dir="${2%/}" mount="" mark="$1/compiled-at-mount" first="" second=""
  local libs=() linked=() built=() base="${1%/.fingerprint/*}"
  unit_hash_of "$u"
  origin_of=""
  [ "$dir" != . ] || dir=src
  if [ -f "$mark" ] && [ ! "$u/invoked.timestamp" -nt "$mark" ]; then
    { read -r first; read -r second; } < "$mark" || true
    [ "$second" != "$ROOT" ] || mount="$first"
  fi
  case "$u" in
    */fingerprint)
      for f in "${u%/fingerprint}"/out/*; do
        case "$f" in *.d|*.o|*.dwo) ;; *) built+=("$f") ;; esac
      done ;;
    *)
      mapfile -t built < <(printf '%s' "${outputs[$base/$hash]-}"
                           printf '%s\n' "$base/build/${u##*/}"/build_script_*-"$hash") ;;
  esac
  for f in "${built[@]}"; do
    [ -f "$f" ] || continue
    case "$f" in
      *.rlib|*.rmeta) libs+=("$f") ;;
      *) linked+=("$f") ;;
    esac
  done
  for f in "${linked[@]}"; do
    said="$(linked_in "$f" "$2" "$hash" "$mount")"
    [ "$said" != here ] || { origin_of=here; return; }
    [ -z "$said" ] || origin_of="$said"
  done
  [ "${#libs[@]}" -gt 0 ] || return 0
  if grep -qaF -e "$ROOT/$dir/" -e "${mount:-$ROOT}/$dir/" -- "${libs[@]}"; then origin_of=here
  elif grep -qaF -e "/$dir/" -- "${libs[@]}"; then origin_of=elsewhere
  fi
}
# Drop what another checkout compiled since the last release. A member with one such unit also
# loses those of its units that do not say: a check of a test target names no path.
drop_other_checkouts_units() {
  local since=0 m name u built origin other unproven names=()
  command -v readelf >/dev/null || fail readelf-missing "no readelf on PATH to read which checkout linked each unit"
  # With no mark no release has judged anything here, so every unit is judged.
  if [ -e "$RELEASED" ]; then
    since="$(ns '%.9Y' "$RELEASED")" || fail stamp-unreadable "$(stat -c %y -- "$RELEASED" 2>&1)"
  fi
  unit_bytes=0
  unit_files=0
  for m in "${members[@]}"; do
    name="$(package_name "$m")"
    [ -n "$name" ] || continue
    other=()
    unproven=()
    mapfile -t member_units_now < <(units_of "$name")
    stamps_of "${member_units_now[@]/%//invoked.timestamp}"
    for u in "${member_units_now[@]}"; do
      built="${stamp[$u/invoked.timestamp]-}"
      [ -n "$built" ] && [ "$built" -ge "$since" ] || continue
      case "$u" in */fingerprint) ;; *) list_outputs "${u%/.fingerprint/*}" ;; esac
      unit_origin "$u" "$m"
      case "$origin_of" in
        elsewhere) other+=("$u") ;;
        "") unproven+=("$u") ;;
      esac
    done
    [ "${#other[@]}" -gt 0 ] || continue
    for u in "${other[@]}" "${unproven[@]}"; do
      remove_unit "$u" || fail per-crate-clean "removing $name's unit $u failed: $remove_error"
    done
    names+=("$name")
  done
  [ "${#names[@]}" -eq 0 ] || echo "unit-tests: units another checkout compiled — rebuilding: ${names[*]}"
  add_units_act other-checkout-units "${names[@]}"
  unit_bytes=0
  unit_files=0
}
if [ -z "$release" ] && [ -f "$BUILT" ]; then
  since="$STAMP"
  [ -f "$since" ] || since="$BUILT"
  since_file="$since"
  since="$(ns '%.9Y' "$since_file")" || fail stamp-unreadable "$(stat -c %y -- "$since_file" 2>&1)"
  dropped=""
  dropped_names=()
  for m in "${members[@]}"; do
    name="$(package_name "$m")"
    [ -n "$name" ] || continue
    hit=""
    while IFS= read -r d; do
      if built="$(ns '%.9Y' "$d/invoked.timestamp")" && [ "$built" -gt "$since" ]; then
        if ! remove_unit "$d"; then
          [ -z "$hit" ] || dropped_names+=("$name")
          add_units_act units-built-after-stamp "${dropped_names[@]}"
          fail drop-units-after-stamp "$remove_error"
        fi
        hit=1
      fi
    done < <(units_of "$name")
    [ -z "$hit" ] || { dropped+=" $name"; dropped_names+=("$name"); }
  done
  add_units_act units-built-after-stamp "${dropped_names[@]}"
  [ -z "$dropped" ] || echo "unit-tests: units built since the last recorded run, by a build this record does not name — rebuilding:$dropped"
fi
if [ -z "$manifest" ] || [ ! -f "$BUILT" ]; then
  echo "unit-tests: no record of the tree this target was built from — cleaning the workspace crates"
  if [ -z "$manifest" ]; then
    clean_all unhashable-tree
  else
    gone=""
    [ ! -f "$GONE" ] || read -r gone < "$GONE"
    clean_all missing-record "${gone:-never-recorded}"
  fi
else
  # A line only one of the two holds. A comparison that failed must not read as no change.
  changed="$(set -o pipefail; printf '%s\n' "$manifest" | cat -- "$BUILT" - | LC_ALL=C sort | uniq -u |
    sed 's/^[0-9a-f]\{64\}  //' | LC_ALL=C sort -u)" || fail record-compare "cannot compare the tree with $BUILT"
  if [ -n "$release" ]; then
    drop_other_checkouts_units
    # A listing that fails names Cargo.toml: the whole workspace is cleaned.
    # A file touched since the record may have been built at a state the record does not name.
    touched="$({ for r in "${roots[@]}"; do [ "$r" -nt "$BUILT" ] && printf '%s\n' "$r"; done
                 find "${members[@]}" -path '*/target' -prune -o -type f -newer "$BUILT" -print || echo Cargo.toml
                 extras | tr '\0' '\n' | while IFS= read -r f; do [ "$f" -nt "$BUILT" ] && printf '%s\n' "$f"; done; })"
    changed="$(printf '%s\n%s\n' "$changed" "$touched" | sed '/^$/d' | LC_ALL=C sort -u)"
  fi
fi
# The newest mtime or ctime among the files, in ns; fails when one is gone.
newest_edit() {
  local f t best=0
  for f in "$@"; do
    for t in '%.9Y' '%.9Z'; do
      v="$(ns "$t" "$f")" || return 1
      [ "$v" -gt "$best" ] && best="$v"
    done
  done
  printf '%s' "$best"
}
# rustc's dep-info for every unit of package $1: by crate name, and by each unit's hash, which
# also names its test and binary targets.
dep_info_of() {
  local u
  cat "$DEPS_DIR/${1//-/_}"-*.d 2>/dev/null
  while IFS= read -r u; do
    case "$u" in
      */fingerprint) [ -d "${u%/fingerprint}/run" ] || cat "${u%/fingerprint}"/out/*.d 2>/dev/null ;;
      *) cat "${u%/.fingerprint/*}"/deps/*-"${u##*-}".d 2>/dev/null ;;
    esac
  done < <(units_of "$1")
}
# Drop the units of package $1 stamped before the newest edit in $2; succeeds when one is kept.
keep_built_units() {
  local pkg="$1" edit="$2" d kept=1 stamp
  while IFS= read -r d; do
    if stamp="$(ns '%.9Y' "$d/invoked.timestamp")" && [ "$stamp" -gt "$edit" ]; then
      kept=0
    else
      if remove_unit "$d"; then
        case " ${stale_names[*]-} " in *" $pkg "*) ;; *) stale_names+=("$pkg") ;; esac
      fi
    fi
  done < <(units_of "$pkg")
  return $kept
}
if [ -n "$manifest" ] && [ -f "$BUILT" ] && [ -n "${changed:-}" ]; then
  # Across two trees only sources need this clean, because cargo trusts their mtimes; it keys or
  # fingerprints units by the roots left to it. It may not by .cargo's runner, linker and env, and
  # a root [package] makes the root manifest that package's own. A release counts every root: it
  # changed under units this lease built.
  root_changed=()
  left_to_cargo=()
  for r in "${roots[@]}"; do
    grep -qxF "$r" <<< "$changed" || continue
    if [ -z "$release" ]; then
      case "$r" in
        .cargo/*) ;;
        Cargo.toml) grep -q '^[[:space:]]*\[package\]' Cargo.toml || { left_to_cargo+=("$r"); continue; } ;;
        *) left_to_cargo+=("$r"); continue ;;
      esac
    fi
    root_changed+=("$r")
  done
  if [ "${#root_changed[@]}" -gt 0 ] && [ -z "$release" ]; then
    echo "unit-tests: ${root_changed[*]} changed — cleaning the workspace crates"
    clean_all build-input-changed "${root_changed[@]}"
  else
    to_clean=()
    cleaned=()
    stale_names=()
    any_kept=""
    for m in "${members[@]}"; do
      name="$(package_name "$m")"
      [ -n "$name" ] || continue
      files=()
      while IFS= read -r f; do [ -n "$f" ] && files+=("$f"); done < <(grep "^$m/" <<< "$changed")
      read_by="$(dep_info_of "$name" | dep_paths)"
      while IFS= read -r f; do
        case "$f" in "$m"/*) continue ;; esac
        if grep -xF -- "$f" <<< "$read_by" >/dev/null; then files+=("$f"); fi
      done <<< "$changed"
      [ "${#root_changed[@]}" -gt 0 ] && files+=("${root_changed[@]}")
      [ "${#files[@]}" -gt 0 ] || continue
      if [ -n "$release" ]; then
        if edit="$(newest_edit "${files[@]}")" && keep_built_units "$name" "$edit"; then any_kept=1; continue; fi
      fi
      to_clean+=(-p "$name")
      cleaned+=("$name")
    done
    add_units_act release-units-dropped "${stale_names[@]}"
    if [ "${#root_changed[@]}" -gt 0 ] && [ -z "$any_kept" ]; then
      echo "unit-tests: ${root_changed[*]} changed and no built unit is newer — cleaning the workspace crates"
      clean_all build-input-changed "${root_changed[@]}"
    elif [ "${#to_clean[@]}" -gt 0 ]; then
      echo "unit-tests: cleaning the workspace crates whose bytes changed:${to_clean[*]//-p/}"
      record_gone clean-failed
      rm_error="$(rm -f "$BUILT" 2>&1)" || fail per-crate-clean "$rm_error"
      # Dropping a changed crate's fingerprints makes cargo rebuild it and its dependents. The
      # release's trim takes the outputs still left with no fingerprint.
      unit_bytes=0
      unit_files=0
      for name in "${cleaned[@]}"; do
        while IFS= read -r u; do
          [ -n "$u" ] || continue
          remove_unit "$u" || fail per-crate-clean "removing $name's fingerprint $u failed: $remove_error"
        done < <(units_of "$name")
      done
      add_act per-crate bytes-changed '[]' "$(json_list "${cleaned[@]}")" "$unit_bytes" "$unit_files"
    else
      if [ "${left_to_cargo[*]-}" = Cargo.lock ]; then
        echo "unit-tests: only Cargo.lock changed — cargo keys each unit by its resolved dependencies; nothing cleaned"
      elif [ "${#left_to_cargo[@]}" -gt 0 ]; then
        echo "unit-tests: ${left_to_cargo[*]} changed — cargo keys or fingerprints every unit by these itself; nothing cleaned"
      else
        echo "unit-tests: no workspace crate's bytes changed — nothing cleaned"
      fi
    fi
  fi
fi
if [ -n "$manifest" ]; then
  record_error="$({ printf '%s\n' "$manifest" > "$BUILT" && rm -f "$GONE"; } 2>&1)" || fail record-write "$record_error"
fi
stamp_error="$(touch "$STAMP" 2>&1)" || fail record-write "$stamp_error"
if [ -n "$release" ]; then
  mark_error="$(touch "$RELEASED" 2>&1)" || fail record-write "$mark_error"
fi
