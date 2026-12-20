# worker-surfaces

The worker program for the operator's surfaces: it provisions the submission door
(`submission-provision`'s observe, certificate, config, password file and firewall), reads Margin
and runs `cr unseal` for `margin.deliver` and `margin.publish` (`margin.comment`, `margin.unseal`,
`margin.done`), reads, opens and republishes code reviews (`cr-cadence`), reads mailboxes and runs their readers'
wake commands (`mail.wake`), observes the cockpit's and the Concierge's sessions, and delivers
every mail the scheduler's tasks send.

`program.json` names the effects it runs. A task requests one by its own name; the scheduler sends
it here as one message and turns the reply into the effect's outcome. A program that is not
running, or answers past the effect's deadline, fails the request naming the program. The program
reads a request's now from the request, and `cr-cadence.observe` starts no process.

Broker publishes stay in the scheduler: `margin.deliver` and `margin.publish` publish the review
event there, between the program's read and its done record.
