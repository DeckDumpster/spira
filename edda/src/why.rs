//! The chain of causes behind one entry, followed by `because` alone.

use crate::entry::Entry;
use std::collections::{HashSet, VecDeque};

/// How many causes are followed before the chain says it stopped.
pub const LIMIT: usize = 200;

/// The entries of the chain, the asked one first, and each place it stops with why.
/// `lookup` answers the entry an id names, or `None` when no source holds it.
pub fn chain(
    first: Entry,
    mut lookup: impl FnMut(&str) -> Result<Option<Entry>, String>,
) -> (Vec<Entry>, Vec<String>) {
    let mut seen = HashSet::from([first.id.clone()]);
    let mut todo = VecDeque::from([first]);
    let (mut chain, mut stops, mut unfollowed) = (Vec::new(), Vec::new(), 0);
    while let Some(e) = todo.pop_front() {
        if e.because.is_empty() {
            stops.push(format!("{}: no cause is recorded", e.id));
        }
        for cause in &e.because {
            if !seen.insert(cause.clone()) {
                continue;
            }
            if seen.len() > LIMIT {
                unfollowed += 1;
                continue;
            }
            match lookup(cause) {
                Ok(Some(found)) => todo.push_back(found),
                Ok(None) => stops.push(format!("{}: names {cause}, which no record holds", e.id)),
                Err(why) => stops.push(format!("{}: {cause} could not be read: {why}", e.id)),
            }
        }
        chain.push(e);
    }
    if unfollowed > 0 {
        stops.push(format!(
            "the limit of {LIMIT} entries, with {unfollowed} more causes not followed"
        ));
    }
    (chain, stops)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entry::Class;
    use crate::order::tests::entry;
    use spira_test_id::test_id;

    #[test_id(thb9fol)]
    #[test]
    fn a_chain_goes_as_far_as_the_records_and_names_where_it_stops() {
        let first = entry("sched:a", 0, Class::Done, &["sched:b:0", "sched:lost:0"]);
        let (got, stops) = chain(first, |id| match id {
            "sched:b:0" => Ok(Some(entry(
                "sched:b",
                0,
                Class::Done,
                &["sched:c:0", "x:0"],
            ))),
            "x:0" => Err("down".into()),
            _ => Ok(None),
        });
        let ids: Vec<&str> = got.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, ["sched:a:0", "sched:b:0"]);
        assert_eq!(
            stops,
            [
                "sched:a:0: names sched:lost:0, which no record holds",
                "sched:b:0: names sched:c:0, which no record holds",
                "sched:b:0: x:0 could not be read: down",
            ]
        );
    }
}
