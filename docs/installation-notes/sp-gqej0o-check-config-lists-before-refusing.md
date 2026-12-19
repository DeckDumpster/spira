# sp-gqej0o: check-config lists the tasks before refusing on missing signing credentials

`spira-runtime check-config` with lc.ship acting on an `s3://` destination and no AWS credentials in its
environment now prints every `name=mode` line, withholds the `ok <hash>` line, and still exits 1 with the
same refusal. Anything that parsed stdout of a refused run now sees the task lines.
