# concierge.sh runs the `concierge` program

- `concierge.sh` hands over to `concierge`, from the release's `bin/`. Its verbs and exit codes are unchanged.
- `concierge.sh stop` returns once the client has ended, and exits 1 when it has not after 20 seconds.
