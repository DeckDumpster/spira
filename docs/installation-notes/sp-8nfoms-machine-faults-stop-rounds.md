# The same machine fault twice stops a repository's rounds

`queue round certify` now stops a repository's `rounds` lane when two passes in a row ran no test for the
same reason and no member is at fault, and mails the operator once with what the pass said. Nothing lifts
the stop on a timer or on a landing.

Who acts: the operator, after fixing the cause: `queue round start <repo> --by <owner> --reason <why>`.
How to check: `queue round status <repo>` shows `stop=in-force` with the reason.
If nobody acts: no new round is cut for that repository.
