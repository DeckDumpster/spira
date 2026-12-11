### `submission-provision` (a)

**Trigger:** A change to the submission directory or to `ufw.conf`; the day the certificate falls due for renewal; a look again after two minutes while the tailnet has no address or name; once at start

**Reads:** The tailnet state, the certificate's remaining life, the submission settings, the firewall (`submission-provision.observe` of `worker-surfaces`)

**Writes or publishes:** Renews the certificate, sets empty submission settings, writes the password file, opens the firewall port, reloads the `submission` listener (`submission-provision.unit_restart` of `source-submission`); condition on `watch/submission-provision/all`

**Library:** `deciders` (the decision and the messages to the program); `worker-surfaces` (the reads and the writes, over `spira-submission`)

**On failure:** A certificate that needs the operator is a note, not an error. Only empty settings are set. The reload is asked only when something was set or renewed. A failed or timed-out request wakes the task again two minutes on. A program that is not running fails its requests by name and stops no other task.
