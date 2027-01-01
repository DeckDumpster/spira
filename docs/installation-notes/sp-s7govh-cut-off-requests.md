A `work` request a restart cuts off is dealt with when the scheduler starts again, not at its bound.

- A cut-off `submit` is queued to run once more; any other verb is ended with exit 124 saying a restart cut it off.
- `work show` ends with `LAST REQUEST:`, the item's newest request and where it stands.
- New store verbs `work-request adopt|cut|latest`, `take --runner`, the request fields `runners`, `rerun` and `claim`,
  and the key prefix `work-request-latest/`.
- A request already running when this release takes over names no runner, so it still ends at its bound.
