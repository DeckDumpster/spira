`cr republish` is a new verb, and `cr-cadence` asks for it (`cr-cadence.republish`, run by
`worker-surfaces`) when a landing ref moves while a review is open. It posts new document versions and
patches the cover note in the Margin reader, so the reader needs its version and collection-update
routes. `review.json` may now carry `opened_sha` and `closed_reason`.
