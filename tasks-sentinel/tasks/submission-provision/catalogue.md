### `submission-provision` (a)

**Trigger:** Its files, delivered once at start

**Reads:** The tailnet state, the certificate's remaining life, the submission settings, the firewall

**Writes or publishes:** Renews the certificate, sets empty submission settings, writes the password file, opens the firewall port, reloads the `submission` source; condition on `watch/submission-provision/all`

**Library:** `spira-submission`

**On failure:** A certificate that needs the operator is a note, not an error. Only empty settings are set. The reload is asked only when something was set or renewed.
