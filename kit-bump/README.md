# kit-bump

`kit-bump` is a library for keeping consuming sites current with a shared crate, called the kit. A **site** is
a registered repository that depends on the kit by a semver requirement and locks an exact version. When the
kit's registry publishes a release newer than a site's locked version, the site should get exactly one bump
bead, and a later release should move that bead's target instead of filing another. The crate holds the
parsers, the semver check, the bead text and the adapter that files and amends. It builds no program: the
`intake.kit_bump` task in `spira-runtime` is its only caller. It calls the registry over HTTP, `git show` at
each site, and the lifecycle store through `bead::door`.

## Interface

Library entry points:

| Item | Purpose |
|---|---|
| `site_specs(spec)` | Parses `SPIRA_KIT_SITES`: space-separated `name:manifest-file` pairs; a bare `name` means `Cargo.toml`. |
| `parse_requirement(manifest, crate)` | The version requirement a manifest states for the crate: a bare string, or a table's `version`. |
| `parse_locked(lock, crate)` | The version a lockfile resolves the crate to. |
| `newest_release(index)` | The highest non-yanked `major.minor.patch` version in a sparse-index file (one JSON object per line). |
| `semver::admits(req, version)` | Whether a Cargo requirement admits a version; `None` when the requirement is outside the grammar read. |
| `title(...)`, `body(...)` | The bump bead's title and description. |
| `real::fetch_release(registry, crate)` | Reads the crate's index entry and returns its newest release, or `None` when nothing is published. |
| `real::resolve_site(registry, name, file)` | A site's checkout path and base ref from the repo map. |
| `real::Real` | Implements the `World` trait: `site_requirement`, `site_locked`, `file_bump`, `amend_bump`. |
| `LABEL` | `kit-bump`, the label every bump bead carries. |

The crate reads no config itself. Its caller passes in `SPIRA_KIT_REGISTRY` (sparse-index base URL),
`SPIRA_KIT_CRATE` (the dependency name), `SPIRA_KIT_SITES` and `SPIRA_KIT_PERSONA` (who the bead is for).

## State it owns

The bump beads it files, labelled `kit-bump`. It keeps no files. Which bead is open for which site is carried
by the calling task.

## How it works

`fetch_release` builds the index path from the crate name using the sparse-registry layout (`1/a`, `2/ab`,
`3/a/abc`, `ab/cd/abcd...`, lower-cased) and reads it over HTTP with a 25 s timeout, or from disk for a
`file://` registry. A 404 or 410 means nothing is published. Pre-release versions do not parse as
`major.minor.patch`, so they are never the newest release.

For a site, `Real` reads the manifest and the `Cargo.lock` beside it with `git show <base ref>:<file>`. The
read is held under the ref's commit sha, so a site whose ref has not moved starts no `git` process.

`semver::admits` reads the part of Cargo's grammar a manifest uses: comma-joined comparators with the
operators `^`, `~`, `=`, `>`, `>=`, `<`, `<=`, bare versions (caret), and `*` or `x` wildcards.

The requirement decides the kind of bump. If it admits the release, the bead is a lockfile update: its body
gives the `cargo update -p <crate> --precise <release>` command. If it does not, the bead is a breaking
upgrade: its body says to raise the requirement, adapt the site and refresh the lockfile. Both bodies end by
saying that the bead is kept current and that work needing the bump should depend on it.

`file_bump` files through `bead::door::file_work` for the given persona and site, appending a `## Build`
section, then adds the `kit-bump` label. `amend_bump` replaces the open bead's description and records the
note `kit-bump: target moved to <release>`.

## How it fails

| Trigger | Returned | What clears it |
|---|---|---|
| Registry answers another HTTP status, or cannot be reached | `<url> answered HTTP <status>` or `<url>: <error>` | The registry answering. |
| Index holds no parsable stable release | ``no release of `<crate>` in <url>`` | A published release. |
| Site lacks a path or base ref in the repo map | `repo "<name>" needs a path and a base ref in the repo map` | Complete the repo map entry. |
| Manifest names no requirement for the crate | ``no `<crate>` requirement in <ref>:<file>`` | Fix `SPIRA_KIT_SITES` or the manifest. |
| Lockfile does not list the crate | ``no `<crate>` in the lockfile beside <ref>:<file>`` | A lockfile that resolves the crate. |
| `git show` fails | The child's exit status and stderr | A readable ref. |
| The store refuses a filing or an amend | The store's own text | The cause the store names. |

A failed label add after a successful filing is ignored; the bead exists without the label.

## How it is tested

Unit tests in `src/tests.rs` cover the semver ranges, the manifest and lockfile parsers, the newest-release
rule and the index path layout. Tests in `src/real.rs` drive `file_bump` and `amend_bump` through a scripted
`LcClient` transport and check that the crate forks no bead tool. The integration test
`tests/no_fork_edges.rs` (feature `integration`) scans the source for unmarked child processes of other
harness programs. The decision of when to file or amend is tested with the task in `spira-runtime`.

Not covered: a real registry over HTTP, and `git show` against a real checkout.
