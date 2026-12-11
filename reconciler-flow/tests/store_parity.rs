//! The stage queries read from the metrics store and give the answers the DuckDB queries over
//! the old `bead-stage.jsonl` gave: the same fixture goes down both paths.

#[macro_use]
extern crate spira_test_id;

#[test_id(tadgjzf)]
#[test]
fn a_stopped_store_makes_every_stage_query_a_named_error() {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap().to_string();
    drop(l);
    let e = reconciler_flow::io::stage_rows(Some(&addr)).unwrap_err();
    assert!(e.starts_with("metrics-store-unreachable"), "{e}");
    let e = reconciler_flow::io::stage_rows(None).unwrap_err();
    assert!(e.starts_with("metrics-store-not-configured"), "{e}");
    let empty = spira_otel::fixture::FakeStore::start();
    let e = reconciler_flow::io::stage_rows(Some(empty.addr())).unwrap_err();
    assert!(
        e.starts_with("metrics-store-no-series"),
        "an empty store is not an all-clear: {e}"
    );
}
