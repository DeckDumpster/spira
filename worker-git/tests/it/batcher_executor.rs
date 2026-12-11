//! `batcher.local`'s edge when a refused member's image is awaited on a round executor.

use worker_git::batcher_local::{image_check_says_present, opened_refusing};

#[test_id(tjma26m)]
#[test]
fn only_a_clean_present_answer_is_a_yes() {
    assert!(image_check_says_present(true, b"present\n"));
    for (ok, said) in [
        (true, "absent t1 executor=a"),
        (true, ""),
        (false, "present"),
    ] {
        assert!(
            !image_check_says_present(ok, said.as_bytes()),
            "{ok} {said:?}"
        );
    }
}

#[test_id(tarsrhq)]
#[test]
fn a_refusal_naming_an_executor_reaches_the_machine_as_its_own_wait() {
    let out = "refused=sp-a kind=image-absent image=t1 executor=adapter-x why=sp-a: needs it\nrefused=sp-b kind=image-absent image=t2 why=sp-b: needs it\n";
    let opened = opened_refusing(batcher_cut::io::parse_refused(out));
    assert_eq!(opened.images["sp-a"], "t1");
    assert_eq!(opened.images["sp-b"], "t2");
    assert_eq!(
        opened.executors.into_iter().collect::<Vec<_>>(),
        [("sp-a".to_string(), "adapter-x".to_string())]
    );
}
