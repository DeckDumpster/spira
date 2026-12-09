# claim-count

Holds each live item that a builder has claimed `SPIRA_CLAIM_PAGE_EVERY` times or more and that
has not landed, as a condition on `watch/claim-count/<id>`, with how each kept earlier session
ended. It only reports. It is woken by a change under `lifecycle/` or `readiness/`, looks at
most every `SPIRA_RUNTIME_CLAIM_COUNT_SECS` seconds, and decides from the live lifecycle rows
the scheduler fetches for it.
