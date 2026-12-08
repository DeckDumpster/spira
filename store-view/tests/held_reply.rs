//! The free readers over the installed projection. Its own target: a process installs one, once.

#[macro_use]
extern crate spira_test_id;
use std::sync::Arc;
use std::time::{Duration, Instant};

use spira_store::lc_call::{LcClient, Reply, Transport};
use store_view::Projection;

/// A store that refuses every request with exit code 3.
struct Refusing;

impl Transport for Refusing {
    fn exchange(
        &self,
        _argv: &[String],
        _stdin: Option<&str>,
        _d: Duration,
    ) -> Result<Reply, String> {
        Ok(Reply {
            code: 3,
            out: String::new(),
            err: "refused".into(),
            read_ended: false,
        })
    }
}

#[test_id(tw00lqv)]
#[test]
fn a_delivery_list_the_store_refuses_keeps_its_exit_code() {
    let client = LcClient::over(Arc::new(Refusing), true);
    let now = Instant::now();
    store_view::install(Arc::new(Projection::new(
        client,
        Duration::from_secs(10),
        Arc::new(move || now),
    )));
    let reply = store_view::held_reply(&["list", "--delivery", "--state", "QUEUED"])
        .expect("a read the views answer")
        .expect("the store answered");
    assert_eq!((reply.code, reply.err.as_str()), (3, "refused"));
}
