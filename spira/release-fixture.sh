#!/usr/bin/env bash
#
# release-fixture.sh — name the published Testenv fixture of this release's tree.
#
#   release-fixture.sh <testenv-binary>
#
# Reads GITHUB_REPOSITORY_OWNER, RUNNER_TEMP and GITHUB_OUTPUT; writes image= and digest=
# to GITHUB_OUTPUT. RELEASE_FIXTURE_WAIT_S (default 1500) bounds the wait for the registry
# and RELEASE_FIXTURE_POLL_S (default 30) is the pause between tries.
#
# The release names the image testenv-image.yml published for this tree; it never builds
# one. The manifest is read with no credentials, because a site staging the fixture holds
# none: a ref that cannot be read anonymously refuses the release.
set -u -o pipefail
# A runner starts a step that names no shell with `bash -e`; a transport failure is a try
# to wait on, not the end of the step.
set +e

testenv="${1:?usage: release-fixture.sh <testenv-binary>}"
tag="$("$testenv" container tag --tree .)" \
    && [ -n "$tag" ] || { printf 'release: no testenv tag for this tree\n' >&2; exit 1; }
owner="$(printf '%s' "$GITHUB_REPOSITORY_OWNER" | tr '[:upper:]' '[:lower:]')"
repo="$owner/spira-testenv"
ref="ghcr.io/$repo:$tag"
accept='application/vnd.oci.image.index.v1+json,application/vnd.docker.distribution.manifest.list.v2+json,application/vnd.oci.image.manifest.v1+json,application/vnd.docker.distribution.manifest.v2+json'
deadline=$(( $(date +%s) + ${RELEASE_FIXTURE_WAIT_S:-1500} ))
while :; do
    code=000
    tokjson="$(curl -sS --max-time 30 "https://ghcr.io/token?service=ghcr.io&scope=repository:$repo:pull" 2>&1)"
    token="$(printf '%s' "$tokjson" | jq -r '.token // empty' 2>/dev/null)"
    if [ -n "$token" ]; then
        code="$(curl -sS --max-time 30 -o "$RUNNER_TEMP/manifest.json" -D "$RUNNER_TEMP/manifest.hdr" -w '%{http_code}' \
            -H "Authorization: Bearer $token" -H "Accept: $accept" \
            "https://ghcr.io/v2/$repo/manifests/$tag" 2>&1)"
    else
        code="no token: $tokjson"
    fi
    [ "$code" = 200 ] && break
    if [ "$(date +%s)" -ge "$deadline" ]; then
        printf 'release: cannot read %s anonymously: answer %s\n' "$ref" "$code" >&2
        exit 1
    fi
    printf 'release: %s not readable anonymously yet (answer %s); waiting\n' "$ref" "$code"
    sleep "${RELEASE_FIXTURE_POLL_S:-30}"
done
digest="$(jq -r '[.manifests[]? | select(.platform.os == "linux" and .platform.architecture == "amd64")][0].digest // empty' "$RUNNER_TEMP/manifest.json")"
if [ -z "$digest" ]; then
    if jq -e '.manifests' "$RUNNER_TEMP/manifest.json" >/dev/null; then
        printf 'release: %s has no linux/amd64 manifest\n' "$ref" >&2; exit 1
    fi
    digest="sha256:$(sha256sum "$RUNNER_TEMP/manifest.json" | cut -d' ' -f1)"
fi
[[ "$digest" =~ ^sha256:[0-9a-f]{64}$ ]] || {
    printf 'release: %s names no usable digest: %s\n' "$ref" "$digest" >&2; exit 1; }
printf 'image=%s\ndigest=%s\n' "$ref" "$digest" >> "$GITHUB_OUTPUT"
