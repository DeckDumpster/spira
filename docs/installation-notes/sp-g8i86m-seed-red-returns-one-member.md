# A seeded-run red returns the member that caused it

No operator action. A red `<run>/rounds/<batch>.seeds` now carries a `failing run: <scenario> <seed>` line, and
`sim-seeds` is a new round step name in failing-test and ejection records and in `queue round eject --suites`.

A round already red on its seeds when the release changes has the old file, which is not recognised: its attribution
is refused as before and rounds pause. Its next cut plays new seeds and writes the new form.

Check: after a seeded-run red, the returned item reads `Returned by the seeded runs:` with the failing seed.
