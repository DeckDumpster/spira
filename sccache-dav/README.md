# sccache-dav

`sccache-dav` is a small WebDAV file server that holds the shared compiler cache. Builds on the host and
builds inside a round's virtual machine compile the same crates; `sccache` can share compiled objects
between them if both point at one store. This program is that store: it speaks only the part of WebDAV that
sccache's `webdav` backend uses, and it bounds its own disk use. It is started by the unit
`systemd/sccache-dav.service` through the wrapper `spira/sccache-dav.sh`; its clients are the `sccache`
processes of gates and rounds. See [rounds and landing](../docs/components/rounds-and-landing.md).

## Interface

The program is `sccache-dav`, with no verbs. It reads its settings from the environment and from
`spira-config`.

| Setting | Meaning |
|---|---|
| `SCCACHE_DAV_ADDR` | where to listen: `ip:port`, or `auto:PORT` to resolve this host's address; a wildcard address is refused |
| `SCCACHE_DAV_ROOT` | the directory that holds the cache |
| `SCCACHE_DAV_TOKEN` | optional bearer token every request must carry |
| `SPIRA_SCCACHE_DAV_TAILNET_ADDR` | optional second listener |
| `SPIRA_SCCACHE_DAV_MAX_GB` | the size cap; 0 is refused |
| `SPIRA_SCCACHE_DAV_ADDR`, `SPIRA_SCCACHE_DAV_ROOT` | install-time keys; the unit is installed only when the address is set |

| Method | Behaviour |
|---|---|
| `PROPFIND` | depth 0 only; answers 207 |
| `MKCOL` | creates a directory; idempotent; 201 |
| `GET`, `HEAD` | serves a file; a `GET` also refreshes the file's modification time |
| `PUT` | writes to a temporary file and renames it; a body over 512 MiB is refused with 413 |
| `DELETE` | 204, or 404 when absent |
| anything else | 405 |

It emits metrics every 15 seconds: `spira_component_invocations`, `spira_component_duration_seconds`,
`spira_sccache_dav_evicted_files` and `spira_sccache_dav_evicted_bytes`.

## State it owns

The tree under `SCCACHE_DAV_ROOT`: one file per cache entry at the path the client chose, plus in-flight
files named `tmp-<pid>`. It writes its log to `<run>/sccache-dav.log`.

## How it works

The server accepts connections on each listener and handles one request at a time per connection. A path is
percent-decoded and resolved under the root; a path with a `..` segment is answered 400 and never resolved. A
`PUT` creates every missing parent directory and never exposes a partial file, because the body is written
beside the target and renamed into place. With no token configured there is no authentication, and the bind
address is the only guard.

The server implements what the client sends and no more. `sccache` reads an entry with one `GET` and treats 404
as a cache miss. Before a write it walks the key's parent directories with depth-0 `PROPFIND` and sends `MKCOL`
for each missing one, then `PUT`s the body; its keys are sharded into three levels of directory, so every write
into an empty store exercises both. At start it reads and then writes the key `.sccache_check` to prove access.
It never lists a directory, copies or moves, so depth-0 `PROPFIND` is the whole of what it asks. A `PROPFIND`
answer gives the modification time as an HTTP date, the form the client parses.

A cache hit across machines needs more than a shared store. `sccache` hashes the compiler arguments and the
`CARGO_*` environment into each key, including the absolute path under `CARGO_HOME` that a dependency's source
is compiled from. Two machines share a dependency's entry only when that path and the compiler version are
identical on both.

Eviction runs every 600 seconds. It sums the files under the root and, when the total exceeds the cap,
removes the least recently used until it fits. Because a `GET` refreshes the modification time, recency is
recency of use, not of writing. Directories are kept and in-flight temporary files are never evicted.

With `auto:PORT`, the address is resolved again every 30 seconds. If the host's address has changed, the
process exits with code 75 so the unit restarts it on the new address; clients configured with the old
address would otherwise fail silently.

## How it fails

| What you see | Cause | What clears it |
|---|---|---|
| exit 2 at start | a missing or invalid setting: wildcard address, cap of 0, unreadable root | fix the setting; the wrapper names what is missing |
| exit 75 | the host's address moved | the unit restarts it |
| exit 1 | the listener failed while serving | the unit restarts it |
| 401 to a client | missing or wrong bearer token | configure the client with the token |
| 413 to a client | an object over 512 MiB | none; the object is not cached |
| 400 to a client | a path outside the root | none; the request is refused |

A client that cannot reach the store falls back to compiling locally; a round is slower, not red.

## How it is tested

`tests/store.rs` starts a real server on an ephemeral port in a temporary directory and drives it over
HTTP: each method, the token check, traversal, the body limit and eviction order. Address re-resolution and
the unit wrapper are not covered.
