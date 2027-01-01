# Failover runbook

How to move a running installation to another machine through its off-box backup, or bring it up on
a new machine when the old one is lost. Both machines run the same steps; either may be a Mac or a
Linux host. Only one of the two may work items at a time: both would claim the same ones. With
[the active-installation lease](../operating.md#the-active-installation-lease) set on both, the lease sees
to that: step 1 releases it and step 4 takes it. Without one, the halt is all that does.

What proves it: `spira-move`'s tests move between two directories with a `file://` backup and real git
repositories. *Not rehearsed:* a run between two machines.

Set these before you copy a command: `OLD_URL` (the `spira.lc_backup_url` that was in use), `NEW_URL` (a prefix
nothing has ever been uploaded to). Each later move has its own `--from`, the prefix in use, and its own unused `--to`.

## 1. Stop the machine that has it

Skip this when the machine is lost, and make sure it cannot come back by itself: a machine that starts
later with its old stores claims items the new one is working.

```sh
world stop --all --why "failover"
spira-lc admin-restore check
lc-backup.sh run
spira-lc admin-ship-drain
spira-lc ship-status
spira-move handover       # records what this machine holds, so Spira can come back to it
spira-lc lease release    # only with `lease_url` set; after the two uploads
```

The two uploads need the upload credential in the environment. `lc-backup.sh run` also sends the settings,
project list, review records, mail and the Concierge's conversation
([what travels](../operating.md#what-travels-with-a-move)).

`admin-restore check` changes nothing. It names the items whose commits their repository does not hold, which will
start again on the new machine, and the repositories it cannot read.

**Success:** `oldest_unshipped` is null, and `handover` says `handed over`. Record `head`: step 3 must reach it.
`handover` records nothing, and says why, unless this machine is halted and both stores are wholly uploaded.
Then stop the installation's units.
**If it fails:** an upload that cannot finish loses only what was written after the last good one. Go on
only if you accept that, and write down the head.

## 2. Unpack a release and answer for this machine

Follow the [reinstall runbook](../reinstall-runbook.md), steps 3, 4 and 5a: fetch the tarball, write the answers
file, and `release install-tarball --skip-restart`. Do not run `spira-install`; step 3 does.

What you answer stays on this machine; everything you leave out comes from the old one, except the agent, which
always comes from the old one. So answer only what is this machine's: paths, ports, the container backend.
Leave `home_repo_land` and `home_repo_base` out unless this machine is to differ.

## 3. Bring it over

Under your own identity, which is not stored (`AWS_PROFILE`, with the `aws` CLI on `PATH`):

```sh
spira-move arrive --from "$OLD_URL" --to "$NEW_URL"
```

It downloads the newest snapshot of the control store and the runs after it, the newest planning store manifest
and the files it names, the test registry and the five things; clones each registered project that is absent;
merges the settings; runs `spira-install` and halts; puts the restored stores in place (the fresh install's own
files move to `<run>/move/before`, nothing is deleted); places the review records, mail and conversation; and
builds the landing-test images. It never starts Spira.

**Success:** it ends `Ready to start, and halted.` Read what it lists first: what to look at, what a person has to
supply, the items that will start again, what is reserved and stopped, and what this machine lacks. Compare the
revision the restore replayed through with the `head` of step 1.
**If it fails:** it names the step. Fix what it says and run the same command again: finished steps are not
repeated. Nothing has been claimed, so the old machine can still take over: stop here.

A second run after it finished changes nothing and prints the list again. It refuses to replace the stores of an
installation that has been started, or holds live items, unless that installation
[handed over and has done nothing since](#to-go-back).

Then, on a Linux host, install the process-start counter, which takes root and is not part of the install:

```sh
sudo <releases>/current/bin/spira-install --proc-starts
```

On a Mac it stops and starts units with `unitctl`. A projects' remote, or a path, that the old machine had and
this one has not is named, not guessed: paths under the old home directory are read as under this one.

## 4. Hand over

Put in place what step 3 listed: the upload credential, the agent's sign-in, the forge's credential and any key
file a setting names. No backup holds them. Run `spira-move arrive` again to see the list shrink.

Branches are not copied between machines. A live item whose recorded commit its repository does not hold starts
again from `READY`, with every item built on it; holds and reservations stay. Nothing of a repository the check
cannot read is claimed, put in a round or published: clone it before `world start`, or fix it afterwards and run
`spira-lc admin-restore check --apply`.

Then `world start`, which starts those items again before the first claim and sends the Concierge the list, and watch
the first claim with `world scheduler-status`. With the lease, `world start` takes it first: at once when step 1
released it, and after a countdown of up to 10 minutes when the old machine was lost. It refuses a store older than
the last holder's backup.

An item that was being worked at the handover is claimed again from the commit the store records for it, when the
new machine's repository holds it, and otherwise starts again. What its builder had not committed is lost.

The old machine is now the standby. Keep it halted and its units stopped. Without a lease nothing stops a standby
that is started: it claims the same items as the new machine.

## To go back

A machine that was handed over can receive Spira again, any number of times.

1. On the machine that has it, run step 1, `spira-move handover` included.
2. On the machine going back to, skip step 2: it keeps its release and its answers. When the other machine runs a
   newer release, unpack that one first, as step 2 does.
3. On the machine going back to, run step 3 with the prefix in use as `--from` and another unused one as `--to`:

   ```sh
   spira-move arrive --from "$NEW_URL" --to "$NEXT_URL"
   ```

4. Run step 4.

`arrive` replaces that machine's stores only when all of this holds, and otherwise changes no file and says what it
found: it was handed over; it is halted; `world start` has not run on it since; it does not hold the lease; and no
item and nothing in the planning store changed since the handover. It starts the store's units if they are stopped.

What is replaced is kept under `<run>/move/before`, and an earlier move's directory as `<run>/move.earlier`,
numbered from the second. Reservations, stops and holds it had at its handover, and mail it had then that the other
machine has since read or removed, are set aside there too. A reservation, stop or message newer than the handover
stays.

**A machine with no record of a handover** (it was lost, or left before `spira-move handover` existed) is refused.
Make sure it has not worked beside the other one, then on it: `world stop --all`, `lc-backup.sh run`,
`spira-lc admin-ship-drain`, `spira-move handover`. The two uploads go to the prefix that machine last used, which
keeps what only it holds; step 3 then sets its stores aside.
