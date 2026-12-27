# round-lima

`round-lima` is the round executor of a Mac. A landing round is judged on Linux, by a script written for
Linux; this program keeps a Linux virtual machine on the Mac, run by [Lima](https://lima-vm.io), and runs each
pass in it. It is an adapter of the contract [`round-vm`](../round-vm/README.md#a-round-executor) gives a round
executor: `round-vm` calls it, judges and records; the pass itself is `round-vm worker`'s, inside the VM. See
[rounds and landing](../docs/components/rounds-and-landing.md).

## Interface

| Invocation | What it does |
|---|---|
| `round-lima setup --tree DIR [--rev REV]` | makes the VM if the Mac has none, runs the round image's recipe in it unless the recipe of `REV` already made it, and builds and installs the driver of `REV`. Run again for each release: a pass is refused as `DRIVER-INCOMPATIBLE` or `IMAGE-ABSENT` until the VM matches the release |
| `round-lima <verb> --round NAME [flags]` | the executor verbs, as `round-vm`'s README lists them. A stopped VM is started first. Exit 69 when there is no VM, it does not start, or it does not answer |

A repository's rounds go to it once it is named as the repository's executor:

```
spira-config set repo.<name>.round_executor <releases>/current/bin/round-lima "$SPIRA_TOML"
```

`guest` is this same program inside the VM and is not called by hand.

## State it owns

On the Mac, the VM `spira-round` under Lima's own directory (`LIMA_HOME`, else `~/.lima`), and
`spira-round.start.lock` beside it.

In the VM, under `/root/spira-rounds`:

| Path | What it is |
|---|---|
| `store.git` | the commits sent for passes, under `refs/passes/<pass>/`, their repository's tags, under `refs/pass-tags/<pass>/`, and the driver's source |
| `passes/<pass>/` | a pass's checkouts, its job, and its exit code once it has ended |
| `homes/<n>/`, `homes/<n>.pass` | the home a pass runs in, and the pass that holds it |
| `src/` | the checkout the driver is built from, with its build; the worker reads its settings registry and complete fixture document there |
| `bin/` | the driver's programs, on no `PATH`: a release is refused on a machine whose `PATH` already holds a program it ships |
| `vm.toml` | this VM's own settings, over that document |

## How it works

A verb's words go to the VM over the SSH connection Lima sets up. A commit is pushed with git into the VM's
store, and results come back as a tar stream; no directory and no port is shared between the two.

A started pass is a transient systemd service, so it outlives the connection that asked for it, and stopping
the service ends every process of it. Its exit code is written once, by a rename. A pass whose service is gone
and left no exit code was lost with the VM: it is answered `unknown`, and `round-vm` sends it again.

The first home is kept between passes so the build stays warm. A pass that finds it taken gets a home of its
own, removed when it is released. A claim older than a day whose service is not running is dropped, because
its controller ended without a release.

The VM is given 10 processors, 16 GiB of memory and 100 GiB of disk, which it takes from the Mac only as it
uses them; `vm.yaml` says so. It stays running after a pass; `limactl stop spira-round` stops it.
