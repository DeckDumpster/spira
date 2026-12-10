# inbox-health

Asks the operator, once, about an `extern` watcher whose unit is not running or whose health
assertion has failed for `SPIRA_NOTIFY_AGE` seconds. It reads each such row's unit and health
result, and the halt marker, as one `health` fact of the `source-watchers` program. A halted world
clears the clocks. A long-degraded row is offered to `inbox-sop`; what the standard procedures did
not handle becomes one ask, stamped when the mail is accepted.
