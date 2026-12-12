//! `<tool> --verbs`: the verbs a compiled tool dispatches, read from its own dispatch table.

use std::collections::BTreeSet;
use std::io::Write;

/// What serves `verb`, or `None` for a verb the table does not hold.
pub fn find<'t, H>(table: &'t [(&str, H)], verb: &str) -> Option<&'t H> {
    table.iter().find(|(v, _)| *v == verb).map(|(_, h)| h)
}

pub fn names<'t, H>(table: &'t [(&'static str, H)]) -> impl Iterator<Item = &'static str> + 't {
    table.iter().map(|(v, _)| *v)
}

/// Whether this process was run as `<tool> --verbs`, in which case `verbs` are now on stdout and
/// the caller exits 0 having done nothing else.
pub fn answered<'a>(verbs: impl IntoIterator<Item = &'a str>) -> bool {
    let mut args = std::env::args_os().skip(1);
    if args.next().is_none_or(|a| a != "--verbs") || args.next().is_some() {
        return false;
    }
    let verbs: BTreeSet<&str> = verbs.into_iter().collect();
    let out: String = verbs.iter().flat_map(|v| [v, "\n"]).collect();
    let _ = std::io::stdout().write_all(out.as_bytes());
    true
}
