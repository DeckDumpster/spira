/// A `pull --rebase` refused because the checkout holds uncommitted changes. In a checkout with
/// several writers they are another's: the caller retries later and never stashes or discards them.
pub fn is_dirty_checkout_refusal(err: &str) -> bool {
    err.contains("cannot pull with rebase")
        || err.contains("You have unstaged changes")
        || err.contains("Your local changes would be overwritten")
}
