// The submission listener as the scheduler hosts it: the built `source-submission` binary started
// by the host over its real socket, on a loopback address with the fixture certificate. What the
// scheduler journals is a channel this test reads; the clock is real because a listener is.

#[macro_use]
extern crate spira_test_id;

mod rig;
mod sim;

use std::sync::atomic::Ordering;

use rig::{ask_reload, client, Rig, MAIL_ID};

#[test_id(tyl7uma)]
#[test]
fn an_accepted_message_is_in_its_mailbox_and_journaled_before_the_client_reads_250() {
    let rig = Rig::serving();
    let said = client(rig.at(), "hunter2", MAIL_ID);
    assert!(said.contains("250 2.0.0 queued"), "{said}");
    assert!(rig.in_mailbox(MAIL_ID), "the message is in a mailbox");
    let journaled = rig.journal();
    let accepted: Vec<_> = journaled
        .iter()
        .filter(|(kind, _)| kind == "submission.accepted")
        .collect();
    assert_eq!(accepted.len(), 1, "{journaled:?}");
    assert!(accepted[0].1.contains(MAIL_ID), "{journaled:?}");
}

#[test_id(tkb2kyo)]
#[test]
fn a_message_the_scheduler_does_not_journal_is_451_and_its_retry_leaves_one_copy() {
    let rig = Rig::serving();
    rig.journals.store(false, Ordering::SeqCst);
    let said = client(rig.at(), "hunter2", MAIL_ID);
    assert!(said.contains("451 4.3.0"), "{said}");
    assert!(
        rig.in_mailbox(MAIL_ID),
        "the delivery had landed before the refusal"
    );
    rig.journals.store(true, Ordering::SeqCst);
    let said = client(rig.at(), "hunter2", MAIL_ID);
    assert!(said.contains("250 2.0.0 queued"), "{said}");
    assert_eq!(rig.copies(MAIL_ID), 1);
}

#[test_id(t3amdfb)]
#[test]
fn a_wrong_password_is_journaled_as_refused_and_nothing_is_delivered() {
    let rig = Rig::serving();
    let said = client(rig.at(), "not-the-password", MAIL_ID);
    assert!(said.contains("535 5.7.8"), "{said}");
    rig.wait_for_journal("submission.refused");
    assert!(!rig.in_mailbox(MAIL_ID));
}

#[test_id(thrvnby)]
#[test]
fn a_reload_moves_the_listener_to_the_new_address_and_names_it_while_an_open_session_completes() {
    let rig = Rig::serving();
    let mut open = rig::Session::begin(rig.at());
    let next = testkit::own_loopback();
    rig.configure(&next.ip().to_string(), next.port());
    let answer = ask_reload(&rig.hosted).expect("the reload is answered");
    assert!(answer.contains(&next.to_string()), "{answer}");
    assert!(
        !rig::connects(rig.at()),
        "the old address no longer listens"
    );
    let said = client(next, "hunter2", MAIL_ID);
    assert!(said.contains("250 2.0.0 queued"), "{said}");
    let finished = open.send_message("hunter2", "<open@spira>");
    assert!(
        finished.contains("250 2.0.0 queued"),
        "the session open before the reload ran to its end: {finished}"
    );
}

#[test_id(tam2r6u)]
#[test]
fn a_reload_to_an_address_already_in_use_fails_with_the_bind_error() {
    let rig = Rig::serving();
    let held = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = held.local_addr().unwrap().port();
    rig.configure("127.0.0.1", port);
    let why = ask_reload(&rig.hosted).expect_err("the address is held");
    assert!(
        why.contains("bind") && why.contains(&port.to_string()),
        "{why}"
    );
}

#[test_id(t1t7ruf)]
#[test]
fn a_reload_while_the_program_is_not_running_fails_naming_it() {
    let rig = Rig::never_started();
    let why = ask_reload(&rig.hosted).expect_err("nothing runs");
    assert!(why.contains("source-submission"), "{why}");
}

#[test_id(tx64k9p)]
#[test]
fn a_listener_that_was_killed_listens_again_with_no_message_sent() {
    let rig = Rig::serving();
    let killed = rig.program_pid();
    rig.kill_program();
    assert!(testkit::gone(killed), "the killed listener is gone");
    rig.wait_for_listeners(2);
    let said = client(rig.at(), "hunter2", MAIL_ID);
    assert!(said.contains("250 2.0.0 queued"), "{said}");
    assert_eq!(rig.starts.load(Ordering::SeqCst), 2);
}

#[test_id(tl70069)]
#[test]
fn an_address_held_when_the_program_starts_and_released_later_is_listened_on_with_no_reload() {
    let at = testkit::own_loopback();
    let held = std::net::TcpListener::bind(at).unwrap();
    let rig = Rig::on_address(at);
    rig.wait_for_program_up();
    assert!(
        !rig::speaks_smtp(at),
        "the held address is not the listener"
    );
    drop(held);
    rig.wait_for_listeners(1);
    let said = client(at, "hunter2", MAIL_ID);
    assert!(said.contains("250 2.0.0 queued"), "{said}");
}

#[test_id(thl8vs3)]
#[test]
fn the_release_check_of_the_same_configuration_passes_and_the_serving_listener_keeps_accepting() {
    let rig = Rig::serving();
    let first = client(rig.at(), "hunter2", MAIL_ID);
    assert!(first.contains("250 2.0.0 queued"), "{first}");
    let release = rig.release_of_the_binary();
    let problems =
        release::programs::problems(release.path(), &rig.program_env(), release::programs::HUNG);
    assert_eq!(problems, Vec::<String>::new());
    let after = client(rig.at(), "hunter2", "<after-check@spira>");
    assert!(after.contains("250 2.0.0 queued"), "{after}");
    assert_eq!(rig.starts.load(Ordering::SeqCst), 1);
}

#[test_id(tcalc7l)]
#[test]
fn a_wildcard_address_leaves_the_program_dormant_and_nothing_listens() {
    let rig = Rig::with_address("0.0.0.0");
    rig.wait_for_program_up();
    let answer = ask_reload(&rig.hosted).expect("a refused address is an answer, not a failure");
    assert!(
        answer.contains("dormant") && answer.contains("wildcard"),
        "{answer}"
    );
    assert!(!rig::connects(rig.at()));
}

#[test_id(tvpu4d8)]
#[test]
fn the_program_exits_when_the_schedulers_end_of_the_socket_closes() {
    let rig = Rig::serving();
    let pid = rig.program_pid();
    rig.stop_scheduler();
    assert!(testkit::gone(pid), "the program outlived its scheduler");
}

#[test_id(tmt5hbi)]
#[test]
fn a_program_with_no_settings_listens_once_they_are_written_with_no_message_sent() {
    let rig = Rig::with_address("");
    rig.wait_for_said("dormant: the submission settings are empty");
    rig.configure_address(&rig.at().ip().to_string());
    rig.wait_for_listeners(1);
}
