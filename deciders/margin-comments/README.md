# margin-comments

Publishes the operator's comments in the Margin reader on `review/<id>`. It hears `margin.changed`
from the Margin source: each new comment of the reader's is a `margin.deliver` request keyed by the
comment, each published collection a `margin.publish` request keyed by the collection (a `cr
unseal`, or a design page's pass said done); the runners are the program's. A failed act is carried with
its attempts and asked again by the next wake, which comes a sweep period later; past its attempts
it is dropped and reported once on `watch/margin-comments/event`. It hears `margin.unreachable` and
wakes when the unanswered run is three minutes old: a run still standing then is paged on
`watch/margin-comments/all` until the feed answers again.
