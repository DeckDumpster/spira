//! How `work test` tells the session it runs in that a compile is running: the provider SDK's
//! compile marks, which an executor's own toolchain writes and reads the same way.

pub use spira_provider_sdk::compile_clock::*;

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tlyc4mw)]
    #[test]
    fn a_marker_counts_only_while_the_very_process_that_wrote_it_runs() {
        let d = testkit::TempDir::new("compile-clock");
        let at = |start: Option<u64>| any_running(&d, &|pid| start.filter(|_| pid == 41));
        assert!(!at(Some(7)), "no marker");
        let held = mark(&d, 41, 7).unwrap();
        assert!(at(Some(7)));
        assert!(!at(None), "the process died");
        assert!(!at(Some(8)), "its pid was reused");
        drop(held);
        assert!(!at(Some(7)), "the compile ended");
    }
}
