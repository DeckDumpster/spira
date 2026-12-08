//! The task a thread's store calls are made for, shared by every client of spira-lc's socket.

thread_local! {
    static TASK: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

/// Runs `f` with this thread's store calls named for `task`; the outer name returns afterwards,
/// on unwind too. A thread `f` spawns sends none.
pub fn as_task<T>(task: &str, f: impl FnOnce() -> T) -> T {
    struct Restore(String);
    impl Drop for Restore {
        fn drop(&mut self) {
            TASK.with(|t| *t.borrow_mut() = std::mem::take(&mut self.0));
        }
    }
    let _restore =
        Restore(TASK.with(|t| std::mem::replace(&mut *t.borrow_mut(), task.to_string())));
    f()
}

/// The task this thread's calls are made for; an empty name is none.
pub fn current_task() -> Option<String> {
    TASK.with(|t| Some(t.borrow().clone()).filter(|t| !t.is_empty()))
}
