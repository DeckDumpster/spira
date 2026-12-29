# Failover runbook

How to move a running installation to another machine through its off-box backup, or bring it up on
a new machine when the old one is lost. Both machines run the same steps; either may be a Mac or a
Linux host. Only one of the two may work items at a time: both would claim the same ones. With
[the active-installation lease](../operating.md#the-active-installation-lease) set on both, the lease sees
to that: step 1 releases it and step 6 takes it. Without one, the halt is all that does.

What proves it: the sequence was run from a Linux host's stores onto a Mac, and the restore commands
on both. *Not rehearsed:* steps 3 to 6 on a Linux host.

Set these before you copy a command: `RUN` (`spira.run`), `DATA` (`spira.dolt_data`), `DB` (the planning
database's name in the backup), `STORE` (`spira.lc_store_path`), `CONFIG` (`$SPIRA_TOML`), `OLD_URL` (the
`spira.lc_backup_url` that was in use), `NEW_URL` (a prefix nothing has ever been uploaded to).

## 1. Stop the machine that has it

Skip this when the machine is lost, and make sure it cannot come back by itself: a machine that starts
later with its old stores claims items the new one is working.

```sh
world stop --all --why "failover"
spira-lc admin-restore check
lc-backup.sh run
spira-lc admin-ship-drain
spira-lc ship-status
spira-lc lease release    # only with `lease_url` set; after the two uploads
```

The two uploads need the upload credential in the environment.

`admin-restore check` changes nothing. It names the items whose commits their repository does not hold, which will
start again on the new machine, and the repositories it cannot read.

**Success:** `oldest_unshipped` is null. Record `head`: step 2 must reach it.
Then stop the installation's units.
**If it fails:** an upload that cannot finish loses only what was written after the last good one. Go on
only if you accept that, and write down the head.

## 2. Download and restore, beside the installation

Under your own identity, into empty directories on the new machine:

```sh
aws s3 sync "$OLD_URL" offbox --exclude 'claude-sessions/*' --only-show-errors
REST=${OLD_URL#s3://}; BUCKET=${REST%%/*}; PREFIX=${REST#"$BUCKET"}; PREFIX=${PREFIX#/}
aws s3 sync "s3://$BUCKET/hourly/$PREFIX" offbox --only-show-errors
aws s3 sync "s3://$BUCKET/hourly-chain/$PREFIX" offbox --only-show-errors
spira-lc admin-restore --from offbox --out restored/control.db
lc-backup.sh restore --from offbox --db "$DB" --into restored/dolt
```

The control store's snapshots are kept apart from `OLD_URL`
([where, and for how long](../operating.md#restoring-the-control-store-from-its-off-box-backup)). A machine
lost more than 7 days ago has no hourly ones left: take a daily or the latest one, as described there.

**Success:** the first restore replays through the head recorded in step 1, and the second names the
commit of the newest manifest.
**If it fails:** each refusal names the object that is missing or differs. See
[backups and restore](../operating.md#backups-and-restore).

## 3. Install

Follow the [reinstall runbook](../reinstall-runbook.md), steps 3 to 6. Do not file its proof bead: the
stores are replaced next. Then halt it: `world stop --all --why "failover: loading the stores"`, and stop
its units. `dolt-beads.service` refuses a manual stop; the comment in the unit says how to allow one.

## 4. Put the stores in place

With every unit stopped. The fresh installation's own files move aside; nothing is deleted.

```sh
ASIDE="$RUN/../before-failover"; mkdir "$ASIDE"
for f in "$STORE" "$STORE-wal" "$STORE-shm" "$STORE.outbox" "${STORE%.db}".events-*.db* "${STORE%.db}".receipts-*.db* \
         "$RUN/lc-ship" "$RUN/lc-backup" "$RUN/statutes" "$RUN/memories-cache.json"; do
  if [ -e "$f" ]; then mv "$f" "$ASIDE"/; fi
done
mv restored/control.db "$STORE"
mv "restored/dolt/$DB" "$DATA/$DB"
spira-config set spira.lc_backup_url "$NEW_URL" "$CONFIG"
spira-config set spira.lc_backup_sync_dir "$RUN/backup-sync" "$CONFIG"
```

- `statutes` and `memories-cache.json` are copies of the store that every reader asks first. Left in place,
  sessions run on the statutes the release ships, and the Concierge does not start.
- The prefix must be new: the restored store's revisions repeat ones already uploaded.
- `lc_backup_sync_dir` is empty on a fresh installation, and the planning backup does not run without it.
- When `DB` is not the name the installation was made with, set `dolt_database` in
  `<spira.db>/.beads/metadata.json` to it.

## 5. Start the stores and check them, still halted

Start `dolt-beads`, then give the accounts their grants on the loaded database, then start `lc-serve`:

```sh
systemctl --user start dolt-beads.service
spira-lc admin-provision-reader
spira-lc admin-provision-writer
systemctl --user start lc-serve.service
spira-lc skew-check
rule list | wc -l
lc-backup.sh run && spira-lc admin-ship-drain
```

On a Mac, `unitctl start <unit>` takes the place of `systemctl --user start <unit>`.

Starting `lc-serve` on the restored store puts back every reservation, repository stop, halt and drain the
backup carries, before it answers anyone. A halt or stop this machine already has stands.

```sh
grep 'restore:' "$RUN/spira-lc.log"
world status
```

`not recorded` means the old machine had no owner or end condition on record. What was reserved or stopped
after the last upload is not there: set it again with `world pause`.

**Success:** `world status` names what the old machine had reserved and stopped, `skew-check` says the planes agree, the statutes number what the old machine had, and both
uploads reach the new prefix.
**If it fails:** nothing has been claimed, so the old machine can still take it back: stop here.
If `world status` says `NOT STARTABLE`, see
[when the stops cannot be read](../operating.md#when-the-stops-cannot-be-read).

## 6. Hand over

Put the upload credential, the agent's sign-in and the forge's credential in place: no backup holds them.

```sh
spira-lc admin-restore check
```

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

The old machine is now the standby. Keep it halted; without the lease it changes nothing even if started. To go back, run this page from step 1 with the two
machines' places exchanged and another new prefix.
