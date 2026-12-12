use crate::{text, World};

// covers: UC-cockpit-observability-53
#[test_id(t34chhe)]
#[test]
fn events_asks_the_configured_store_and_says_it_cannot_tell_on_stderr() {
    let closed = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        format!("http://{}", l.local_addr().unwrap())
    };
    let w = World::new(&[("SPIRA_VICTORIALOGS_URL", &closed)]);
    let out = w.run(&[
        "events",
        "--stream",
        "duty/x",
        "--since",
        "2026-01-01T00:00:00Z",
        "--limit",
        "1",
    ]);
    let said = text(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{said}");
    assert_eq!(text(&out.stdout), "");
    assert!(said.contains(&closed), "{said}");
}
