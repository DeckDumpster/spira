#!/usr/bin/env bash
#
# release-files.sh — the cargo packages a release ships beside its tarball, and the one record
# that names them.
#
#   release-files.sh make --workspace <tree> --tarball <file> --version <v> --commit <sha> --out <dir>
#       the package files and release-record.json in <dir>; the tarball is named in the record
#   release-files.sh verify --dir <dir> [--commit <sha>]
#       every file the record names is in <dir> with the recorded SHA-256, and no other
#       package or tarball is; refuses naming the file
#   release-files.sh describe --dir <dir> [--notes]   the files, versions and checksums
#   release-files.sh pins --dir <dir>                 the provider's pins file for those files
#   release-files.sh executor --from <dir> --files <dir> --work <dir> [--target-dir <dir>]
#       builds and tests an executor source in a directory holding nothing else of Spira
#   release-files.sh prev-executor --prev <tag> --tree <tree> --files <dir> --work <dir> [--target-dir <dir>]
#       the same for the previous release's executor source, when its packages are compatible
#   release-files.sh gate [<tree>] [--base <ref>]
#       red when a package's shipped source changed under a version a release tag carries
#
# A package is the cargo source package of a workspace crate with the two files that vary with
# the commit or the lock (.cargo_vcs_info.json, Cargo.lock) taken out and its entries ordered, so
# the same source gives the same bytes from any commit.
set -uo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"

PACKAGES="spira-provider-sdk spira-test-support spira-test-id"
EXECUTOR_SOURCE="examples/linux-executor"
RECORD="release-record.json"

die() { printf 'release-files: %s\n' "$*" >&2; exit 1; }

sha_of() { sha256sum "$1" | cut -d' ' -f1; }

arg_value() { [ $# -ge 2 ] && [ -n "$2" ] || die "$1 needs a value"; }

# package_of <tree> <package> <out-file>
package_of() {
    local tree="$1" pkg="$2" out="$3" work crate
    work="$(mktemp -d)" || die "no scratch directory"
    if ! (cd "$tree" && cargo package -p "$pkg" --allow-dirty --no-verify --target-dir "$work/target") >"$work/log" 2>&1; then
        cat "$work/log" >&2
        rm -rf "$work"
        die "cargo could not package $pkg from $tree"
    fi
    crate="$(ls "$work"/target/package/"$pkg"-*.crate 2>/dev/null)"
    [ -f "$crate" ] || { rm -rf "$work"; die "cargo made no $pkg package"; }
    mkdir "$work/x"
    tar -xzf "$crate" -C "$work/x" || { rm -rf "$work"; die "cannot read $crate"; }
    rm -f "$work"/x/*/.cargo_vcs_info.json "$work"/x/*/Cargo.lock
    (cd "$work/x" && tar --sort=name --mtime=@0 --owner=0 --group=0 --numeric-owner --format=gnu -cf - -- *) \
        | gzip -n -9 >"$out" || { rm -rf "$work"; die "cannot write $out"; }
    rm -rf "$work"
}

# package_version <package-file> <package> — the version in the file's name.
package_version() {
    local f
    f="$(basename "$1")"
    f="${f#"$2"-}"
    printf '%s\n' "${f%.crate}"
}

# manifest_version <Cargo.toml text on stdin>
manifest_version() { sed -n '/^\[package\]/,/^\[/{s/^version *= *"\([^"]*\)".*/\1/p}' | head -1; }

cmd_make() {
    local ws="" tarball="" version="" commit="" out="" pkg ver file packages="[]"
    while [ $# -gt 0 ]; do
        case "$1" in
            --workspace) arg_value "$@"; ws="$2"; shift 2 ;;
            --tarball) arg_value "$@"; tarball="$2"; shift 2 ;;
            --version) arg_value "$@"; version="$2"; shift 2 ;;
            --commit) arg_value "$@"; commit="$2"; shift 2 ;;
            --out) arg_value "$@"; out="$2"; shift 2 ;;
            *) die "make: unknown argument $1" ;;
        esac
    done
    [ -n "$ws" ] && [ -n "$tarball" ] && [ -n "$version" ] && [ -n "$commit" ] && [ -n "$out" ] \
        || die "make needs --workspace --tarball --version --commit --out"
    [ -f "$tarball" ] || die "make: no tarball $tarball"
    mkdir -p "$out" || die "cannot make $out"
    for pkg in $PACKAGES; do
        ver="$(manifest_version <"$ws/$pkg/Cargo.toml")"
        [ -n "$ver" ] || die "make: $ws/$pkg/Cargo.toml names no version"
        file="$pkg-$ver.crate"
        package_of "$ws" "$pkg" "$out/$file"
        packages="$(jq -c --arg n "$pkg" --arg v "$ver" --arg f "$file" --arg s "$(sha_of "$out/$file")" \
            '. + [{name: $n, version: $v, file: $f, sha256: $s}]' <<<"$packages")" || die "jq failed"
    done
    jq -n --arg release "$version" --arg commit "$commit" --arg file "$(basename "$tarball")" \
        --arg sha "$(sha_of "$tarball")" --argjson packages "$packages" \
        '{release: $release, commit: $commit, runtime: {file: $file, sha256: $sha}, packages: $packages}' \
        >"$out/$RECORD" || die "cannot write $out/$RECORD"
}

# record_files <dir> — "<file> <sha256>" for each file the record names.
record_files() {
    jq -r '[.runtime] + .packages | .[] | "\(.file) \(.sha256)"' "$1/$RECORD"
}

cmd_verify() {
    local dir="" commit="" packages_only="" file sha have named f
    while [ $# -gt 0 ]; do
        case "$1" in
            --dir) arg_value "$@"; dir="$2"; shift 2 ;;
            --commit) arg_value "$@"; commit="$2"; shift 2 ;;
            --packages-only) packages_only=1; shift ;;
            *) die "verify: unknown argument $1" ;;
        esac
    done
    [ -n "$dir" ] || die "verify needs --dir"
    [ -f "$dir/$RECORD" ] || die "refusing: $dir holds no $RECORD"
    jq -e . "$dir/$RECORD" >/dev/null 2>&1 || die "refusing: $RECORD is not a readable record"
    if [ -n "$commit" ]; then
        have="$(jq -r .commit "$dir/$RECORD")"
        [ "$have" = "$commit" ] || die "refusing: $RECORD names commit $have, not $commit"
    fi
    named="$(record_files "$dir")" || die "refusing: $RECORD names no files"
    [ -z "$packages_only" ] || named="$(grep '\.crate ' <<<"$named")"
    while read -r file sha; do
        [ -f "$dir/$file" ] || die "refusing: $file is named by $RECORD and is not in $dir"
        have="$(sha_of "$dir/$file")"
        [ "$have" = "$sha" ] || die "refusing: $file is not the file $RECORD names (record $sha, file $have)"
    done <<<"$named"
    for f in "$dir"/*.crate "$dir"/*.tar.gz; do
        [ -e "$f" ] || continue
        [ -z "$packages_only" ] || [ "${f%.crate}" != "$f" ] || continue
        grep -qxF "$(basename "$f")" < <(printf '%s\n' "$named" | cut -d' ' -f1) \
            || die "refusing: $(basename "$f") is in $dir and $RECORD does not name it"
    done
}

cmd_describe() {
    local dir="" notes=""
    while [ $# -gt 0 ]; do
        case "$1" in
            --dir) arg_value "$@"; dir="$2"; shift 2 ;;
            --notes) notes=1; shift ;;
            *) die "describe: unknown argument $1" ;;
        esac
    done
    [ -f "$dir/$RECORD" ] || die "describe: $dir holds no $RECORD"
    if [ -n "$notes" ]; then
        printf '\n## Release files\n\n'
        jq -r '"- `\(.runtime.file)` sha256 `\(.runtime.sha256)`", (.packages[] | "- `\(.file)` \(.name) \(.version) sha256 `\(.sha256)`")' "$dir/$RECORD"
        printf -- '- `%s` names them and commit `%s`\n' "$RECORD" "$(jq -r .commit "$dir/$RECORD")"
    else
        jq -r '"release \(.release) at commit \(.commit)", "  \(.runtime.file)  runtime  sha256 \(.runtime.sha256)", (.packages[] | "  \(.file)  \(.name) \(.version)  sha256 \(.sha256)")' "$dir/$RECORD"
        printf '  %s\n' "$RECORD"
    fi
}

cmd_pins() {
    local dir=""
    [ "${1:-}" = --dir ] && dir="${2:-}"
    [ -f "$dir/$RECORD" ] || die "pins needs --dir holding $RECORD"
    printf '# release %s\n' "$(jq -r .release "$dir/$RECORD")"
    jq -r '.packages[] | "\(.name) \(.version) \(.sha256)"' "$dir/$RECORD"
}

# build_executor <source-dir> <files-dir> <work-dir> [<target-dir>]
build_executor() {
    local src="$1" files work bin target="${4:-}"
    files="$(cd "$2" && pwd)" || die "no files directory $2"
    mkdir -p "$3" || die "cannot make $3"
    work="$(cd "$3" && pwd)"
    cmd_verify --dir "$files" --packages-only || exit 1
    rm -rf "$work/executor"
    mkdir "$work/executor" && (cd "$src" && tar -cf - --exclude=./target --exclude=./vendor .) | tar -xf - -C "$work/executor" \
        || die "cannot copy $src"
    cmd_pins --dir "$files" >"$work/executor/spira-pins" || exit 1
    (cd "$work/executor" && bash build.sh "$files" ${target:+"$target"}) || die "the executor in $src did not build and pass against $files"
    bin="${target:-$work/executor/target}/release/$(sed -n 's/^name = "\(.*\)"$/\1/p' "$work/executor/Cargo.toml" | head -1)"
    [ -x "$bin" ] || die "the executor build left no $bin"
    printf 'executor: %s\n' "$bin"
}

cmd_executor() {
    local from="" files="" work="" target=""
    while [ $# -gt 0 ]; do
        case "$1" in
            --target-dir) arg_value "$@"; target="$2"; shift 2 ;;
            --from) arg_value "$@"; from="$2"; shift 2 ;;
            --files) arg_value "$@"; files="$2"; shift 2 ;;
            --work) arg_value "$@"; work="$2"; shift 2 ;;
            *) die "executor: unknown argument $1" ;;
        esac
    done
    [ -n "$from" ] && [ -n "$files" ] && [ -n "$work" ] || die "executor needs --from --files --work"
    [ -f "$from/build.sh" ] || die "executor: $from holds no executor source"
    build_executor "$from" "$files" "$work" "$target"
}

# compatible <old> <new> — whether cargo takes <new> where <old> was asked for.
compatible() {
    local o n
    IFS=. read -r -a o <<<"$1"
    IFS=. read -r -a n <<<"$2"
    if [ "${o[0]}" != 0 ]; then [ "${o[0]}" = "${n[0]}" ]
    elif [ "${o[1]}" != 0 ]; then [ "${n[0]}" = 0 ] && [ "${o[1]}" = "${n[1]}" ]
    else [ "$1" = "$2" ]
    fi
}

cmd_prev_executor() {
    local prev="" tree="" files="" work="" target="" pkg old new src
    while [ $# -gt 0 ]; do
        case "$1" in
            --target-dir) arg_value "$@"; target="$2"; shift 2 ;;
            --prev) prev="${2:-}"; shift 2 ;;
            --tree) arg_value "$@"; tree="$2"; shift 2 ;;
            --files) arg_value "$@"; files="$2"; shift 2 ;;
            --work) arg_value "$@"; work="$2"; shift 2 ;;
            *) die "prev-executor: unknown argument $1" ;;
        esac
    done
    [ -n "$tree" ] && [ -n "$files" ] && [ -n "$work" ] || die "prev-executor needs --tree --files --work"
    if [ -z "$prev" ]; then
        echo "previous executor: there is no previous release, so there is no earlier executor to build"
        return 0
    fi
    git -C "$tree" rev-parse --verify --quiet "$prev^{commit}" >/dev/null \
        || die "refusing: $tree does not hold the tag $prev, so what that release shipped cannot be read (fetch the tags)"
    git -C "$tree" cat-file -e "$prev:$EXECUTOR_SOURCE/build.sh" 2>/dev/null || {
        echo "previous executor: $prev shipped no executor source, so there is no earlier executor to build"
        return 0
    }
    for pkg in $PACKAGES; do
        old="$(git -C "$tree" show "$prev:$pkg/Cargo.toml" 2>/dev/null | manifest_version)"
        [ -n "$old" ] || {
            echo "previous executor: $prev carried no $pkg, so its executor has no packages to compare"
            return 0
        }
        new="$(jq -r --arg n "$pkg" '.packages[] | select(.name == $n) | .version' "$files/$RECORD")"
        [ -n "$new" ] || die "prev-executor: $RECORD names no $pkg"
        compatible "$old" "$new" || {
            echo "previous executor: $pkg $new is not compatible with $old, which $prev shipped; its executor is not built"
            return 0
        }
    done
    src="$(mktemp -d)" || die "no scratch directory"
    git -C "$tree" archive "$prev" "$EXECUTOR_SOURCE" | tar -xf - -C "$src" || die "cannot read $prev's executor source"
    echo "previous executor: building $prev's executor against $(jq -r .release "$files/$RECORD")'s packages"
    build_executor "$src/$EXECUTOR_SOURCE" "$files" "$work" "$target"
    rm -rf "$src"
}

# release_tags <tree> — release tags, oldest first; refuses when the tags cannot be read.
release_tags() {
    local tags
    tags="$(git -C "$1" tag --list)" || die "refusing: the release tags of $1 cannot be read"
    tags="$(printf '%s\n' "$tags" | bash "$HERE/release-order.sh" sort)"
    [ -n "$tags" ] || die "refusing: $1 has no release tag, so a package version cannot be compared with what was released"
    printf '%s\n' "$tags"
}

# declare_tags <tree> — tells the gate this verdict read the tags, so a kept one is not repeated
# once they change. An unreadable listing declares a hash no listing has.
declare_tags() {
    local raw
    raw="$(git -C "$1" tag --list)" || raw='?'
    printf 'gate-input\t%s\tgit\ttag\t--list\n' "$(printf '%s' "$raw" | sha256sum | cut -d' ' -f1)"
}

cmd_gate() {
    local tree="." base="" pkg ver tags tag tver carrier work checked=0 changed=0 here there
    while [ $# -gt 0 ]; do
        case "$1" in
            --base) arg_value "$@"; base="$2"; shift 2 ;;
            -*) die "gate: unknown argument $1" ;;
            *) tree="$1"; shift ;;
        esac
    done
    if [ -n "$base" ]; then
        for pkg in $PACKAGES; do
            git -C "$tree" diff --quiet "$base" -- "$pkg" || changed=1
        done
        if [ "$changed" = 0 ]; then
            printf 'fence: release-files checked %s packages (source unchanged since %s)\n' "$(wc -w <<<"$PACKAGES")" "$base"
            return 0
        fi
    fi
    declare_tags "$tree"
    tags="$(release_tags "$tree")" || exit 1
    work="$(mktemp -d)" || die "no scratch directory"
    for pkg in $PACKAGES; do
        ver="$(manifest_version <"$tree/$pkg/Cargo.toml")"
        [ -n "$ver" ] || die "gate: $tree/$pkg/Cargo.toml names no version"
        carrier=""
        while read -r tag; do
            tver="$(git -C "$tree" show "$tag:$pkg/Cargo.toml" 2>/dev/null | manifest_version)"
            [ "$tver" = "$ver" ] && carrier="$tag"
        done <<<"$tags"
        checked=$((checked + 1))
        [ -n "$carrier" ] || continue
        mkdir "$work/$pkg" && git -C "$tree" archive "$carrier" | tar -xf - -C "$work/$pkg" || die "cannot read $carrier"
        package_of "$work/$pkg" "$pkg" "$work/$pkg.there"
        package_of "$tree" "$pkg" "$work/$pkg.here"
        here="$(sha_of "$work/$pkg.here")"
        there="$(sha_of "$work/$pkg.there")"
        if [ "$here" != "$there" ]; then
            rm -rf "$work"
            printf 'release-versions: %s %s changed since %s carried it; a package version names one content, so change the version in %s/Cargo.toml\n' \
                "$pkg" "$ver" "$carrier" "$pkg" >&2
            return 1
        fi
        rm -rf "${work:?}/$pkg"
    done
    rm -rf "$work"
    printf 'fence: release-files checked %s packages\n' "$checked"
}

main() {
    local verb="${1:-}"
    shift || true
    case "$verb" in
        make) cmd_make "$@" ;;
        verify) cmd_verify "$@" ;;
        describe) cmd_describe "$@" ;;
        pins) cmd_pins "$@" ;;
        executor) cmd_executor "$@" ;;
        prev-executor) cmd_prev_executor "$@" ;;
        gate) cmd_gate "$@" ;;
        *) printf 'usage: release-files.sh make|verify|describe|pins|executor|prev-executor|gate\n' >&2; exit 2 ;;
    esac
}

main "$@"
