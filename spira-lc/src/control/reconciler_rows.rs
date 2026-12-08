//! `reconciler-row list|put <row> <record-json>|delete <row>`: the reconciler engine's record on
//! the control store. JSON on every path; exit 2 ("cannot tell") with the reason.

use serde_json::Value;
use state_store::{Backend, Request};

use super::store::Store;
use crate::CANNOT_TELL;

pub const VERB: &str = "reconciler-row";

pub fn run<B: Backend>(store: &Store<B>, args: &[String], request: &str) -> (i32, String) {
    match answer(store, args, request) {
        Ok(out) => (0, out),
        Err(e) => (CANNOT_TELL, format!("cannot tell: {e}")),
    }
}

fn answer<B: Backend>(store: &Store<B>, args: &[String], request: &str) -> Result<String, String> {
    let req = Request::new(request, VERB, VERB);
    let fail = |e: state_store::Error| format!("{VERB}: {e}");
    let row = || {
        args.get(2)
            .map(String::as_str)
            .filter(|r| !r.is_empty())
            .ok_or(format!("{VERB}: missing <row>"))
    };
    match args.get(1).map(String::as_str) {
        Some("list") => Ok(Value::Array(store.reconciler_rows().map_err(fail)?).to_string()),
        Some("put") => {
            let record: Value = serde_json::from_str(
                args.get(3)
                    .ok_or(format!("{VERB}: put needs <row> <record-json>"))?,
            )
            .map_err(|e| format!("{VERB}: the record is not JSON: {e}"))?;
            store
                .reconciler_row_put(row()?, record, &req)
                .map_err(fail)?;
            Ok(serde_json::json!({ "put": row()? }).to_string())
        }
        Some("delete") => {
            store.reconciler_row_delete(row()?, &req).map_err(fail)?;
            Ok(serde_json::json!({ "deleted": row()? }).to_string())
        }
        other => Err(format!("{VERB}: {other:?} is not list, put or delete")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use state_store::{Config, Contract, MemBackend, Ports};

    fn fresh_for_tests() -> Store<MemBackend> {
        let clock = runtime::ports::VirtualClock::new(0);
        Store::new(
            Contract::open(
                MemBackend::new(),
                Ports::virtual_clock(&clock),
                Config {
                    min_lock_ttl_ms: 1_000,
                },
            )
            .unwrap(),
            1_000,
        )
    }

    fn args(v: &[&str]) -> Vec<String> {
        v.iter().map(|a| a.to_string()).collect()
    }

    #[test_id(tb0i5wn)]
    #[test]
    fn a_put_row_is_listed_under_its_own_name_and_a_delete_removes_it_and_a_repeat_is_not_an_error()
    {
        let store = fresh_for_tests();
        let record = r#"{"first_seen_ms":5}"#;
        assert_eq!(
            run(&store, &args(&["reconciler-row", "list"]), "r1"),
            (0, "[]".to_string())
        );
        assert_eq!(
            run(
                &store,
                &args(&["reconciler-row", "put", "a/b row", record]),
                "r2"
            )
            .0,
            0
        );
        let (code, out) = run(&store, &args(&["reconciler-row", "list"]), "r3");
        assert_eq!(code, 0, "{out}");
        assert_eq!(
            serde_json::from_str::<Value>(&out).unwrap(),
            serde_json::json!([{"row": "a/b row", "record": {"first_seen_ms": 5}}])
        );
        assert_eq!(
            run(
                &store,
                &args(&["reconciler-row", "delete", "a/b row"]),
                "r4"
            )
            .0,
            0
        );
        assert_eq!(
            run(
                &store,
                &args(&["reconciler-row", "delete", "a/b row"]),
                "r5"
            )
            .0,
            0
        );
        assert_eq!(
            run(&store, &args(&["reconciler-row", "list"]), "r6").1,
            "[]"
        );
    }

    #[test_id(thl86r6)]
    #[test]
    fn a_put_with_no_row_or_a_record_that_is_not_json_is_cannot_tell() {
        let store = fresh_for_tests();
        assert_eq!(
            run(&store, &args(&["reconciler-row", "put"]), "r1").0,
            CANNOT_TELL
        );
        assert_eq!(
            run(
                &store,
                &args(&["reconciler-row", "put", "a", "{not json"]),
                "r2"
            )
            .0,
            CANNOT_TELL
        );
        assert_eq!(
            run(&store, &args(&["reconciler-row", "bogus"]), "r3").0,
            CANNOT_TELL
        );
    }
}
