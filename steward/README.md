# steward

`steward machinery <kind>` answers what Spira already has of one kind, so a draft can ask "what
already does this" before it is written. It keeps no list: each answer is read, at the time of asking,
from the code of a checkout and, for topics and tasks, from the running system.

## Interface

`steward machinery <tables|topics|tasks|verbs|keys> [--checkout <dir>] [--lc-socket <path>] [--runtime-socket <path>] [--sub-dir <dir>]`

| Kind | Read from the code | Read from the running system |
|---|---|---|
| `tables` | each `CREATE TABLE` in the checkout's `.sql` files and non-test Rust | |
| `topics` | each topic published (its client names), each `spira-sub add` filter | the store's topic record, the subscribers' saved sets |
| `tasks` | each `Task` row of `spira-runtime`, with the causes it declares | the scheduler's `scheduler status` |
| `verbs` | each tool's `usage:` lines and `work`'s manual | |
| `keys` | the registry under `spira/conf.d`, through `spira-config` | |

The checkout defaults to the release's own tree. A running part that cannot be reached is named in the
answer, which then comes from the code alone. A kind that finds nothing exits 1: the scan is at fault,
not the system empty. An unknown kind exits 2, naming the five.

The store read is held to 100 ms; a socket or directory left unset counts as unreachable.
