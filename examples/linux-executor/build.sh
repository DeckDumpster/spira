#!/usr/bin/env bash
#
# build.sh <package-dir> [<target-dir>] — build and test this executor against the Spira release packages in
# <package-dir>, the files of one release; <target-dir> (default: target beside this file) is where
# cargo builds. spira-pins names the version and SHA-256 of each
# package; moving to another compatible release changes only that file.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
files="${1:?usage: build.sh <package-dir> [<target-dir>]}"
target="${2:-$here/target}"

rm -rf "$here/vendor"
mkdir -p "$here/vendor"
n=0
while read -r name version sha; do
    case "$name" in ''|'#'*) continue ;; esac
    file="$files/$name-$version.crate"
    [ -f "$file" ] || { echo "build.sh: $file is pinned and is not there" >&2; exit 1; }
    have="$(sha256sum "$file" | cut -d' ' -f1)"
    [ "$have" = "$sha" ] || { echo "build.sh: $file is not the pinned package (pinned $sha, file $have)" >&2; exit 1; }
    mkdir "$here/vendor/$name"
    tar -xzf "$file" -C "$here/vendor/$name" --strip-components=1
    n=$((n + 1))
done < "$here/spira-pins"
[ "$n" -gt 0 ] || { echo "build.sh: spira-pins pins no package; write it with release-files.sh pins --dir <the release's files>" >&2; exit 1; }

cd "$here"
export CARGO_TARGET_DIR="$target"
cargo build --release
cargo test --release --features integration
