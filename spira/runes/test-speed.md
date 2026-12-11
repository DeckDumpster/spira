A fast test is a unit test of a pure core: it runs in its own process on inputs it owns, and
touches no store, git repository, container, sleep or spawned program. What it needs from a
clock, a process or a file it takes as an injected port, so it finishes at once and stays
finished at once. A test that needs a real system at its boundary lives under the crate's
`tests/` targets and waits on a signal from that system. A unit test that has got slower has
grown a dependency it should have behind a port: put it there, rather than letting the test
wait on it.
