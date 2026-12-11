# submission-provision

Keeps the submission listener provisioned: a certificate for the tailnet name, the five
`submission_*` settings, the password file and the firewall rule.

A wake asks `worker-surfaces` to observe. From the snapshot: no tailnet address does nothing and
holds a condition; a certificate that is missing or under 30 days from expiry is renewed first and
the rest waits on that answer; otherwise each empty setting is set to its default, a drifted,
missing or wrongly moded password file is rewritten, and a closed firewall port is opened. The
`source-submission` program is asked to reload once every set has an answer, or at once after a renewal
that changed the certificate with nothing to set. A set lost at a restart returns the task to idle:
whether it was written is unknown, so the next observe decides again.

Held on `watch/submission-provision/all`: the tailnet being down, a password source with no entry
for the user, and a renewal that needs the operator. The next look is the day the certificate falls
due, or two minutes on while there is no certificate and no tailnet address or name.

The carry is the machine's state, the held conditions and the settings still being set; the first
two are the rows the earlier release wrote.
