//! The order of an edda: partial, from the same writer's numbers, `because`, and what a writer
//! had seen of the store. No clock is read here.

use crate::entry::{Class, Entry, STORE};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap, HashMap, HashSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Rule {
    Writer,
    Because,
    Seen,
}

impl Rule {
    pub fn word(self) -> &'static str {
        match self {
            Rule::Writer => "writer",
            Rule::Because => "because",
            Rule::Seen => "seen",
        }
    }
}

pub struct Graph {
    pub preds: Vec<BTreeMap<usize, Rule>>,
    succs: Vec<Vec<usize>>,
}

impl Graph {
    pub fn build(entries: &[Entry]) -> Graph {
        let by_id: HashMap<&str, usize> = entries
            .iter()
            .enumerate()
            .map(|(i, e)| (e.id.as_str(), i))
            .collect();
        let mut writers: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
        for (i, e) in entries.iter().enumerate() {
            writers.entry(&e.writer).or_default().push(i);
        }
        for w in writers.values_mut() {
            w.sort_by_key(|&i| entries[i].n);
        }
        let store = writers.get(STORE).cloned().unwrap_or_default();

        let mut preds = vec![BTreeMap::new(); entries.len()];
        let mut link = |from: usize, to: usize, rule: Rule| {
            preds[to].entry(from).or_insert(rule);
        };
        for w in writers.values() {
            for p in w.windows(2) {
                link(p[0], p[1], Rule::Writer);
            }
        }
        for (i, e) in entries.iter().enumerate() {
            for c in &e.because {
                if let Some(&from) = by_id.get(c.as_str()) {
                    link(from, i, Rule::Because);
                }
            }
            if let (Some(seen), false) = (e.seen, e.writer == STORE) {
                let upto = store.partition_point(|&s| entries[s].n <= seen);
                if upto > 0 {
                    link(store[upto - 1], i, Rule::Seen);
                }
            }
        }
        let mut succs = vec![Vec::new(); entries.len()];
        for (to, froms) in preds.iter().enumerate() {
            for &from in froms.keys() {
                succs[from].push(to);
            }
        }
        Graph { preds, succs }
    }

    /// Sets of entries each of which comes before itself.
    pub fn cycles(&self) -> Vec<Vec<usize>> {
        self.components()
            .into_iter()
            .filter(|c| c.len() > 1 || self.preds[c[0]].contains_key(&c[0]))
            .collect()
    }

    /// Strongly connected components, iteratively (Tarjan): a chain here is as long as a day's
    /// changes, past what recursion holds.
    fn components(&self) -> Vec<Vec<usize>> {
        let n = self.preds.len();
        let (mut index, mut low, mut on) = (vec![usize::MAX; n], vec![0; n], vec![false; n]);
        let (mut stack, mut work, mut out, mut next) = (Vec::new(), Vec::new(), Vec::new(), 0);
        for root in 0..n {
            if index[root] != usize::MAX {
                continue;
            }
            work.push((root, 0));
            while let Some(&(v, at)) = work.last() {
                if at == 0 && index[v] == usize::MAX {
                    (index[v], low[v], on[v]) = (next, next, true);
                    next += 1;
                    stack.push(v);
                }
                if let Some(&w) = self.succs[v].get(at) {
                    work.last_mut().expect("v is on the work list").1 += 1;
                    if index[w] == usize::MAX {
                        work.push((w, 0));
                    } else if on[w] {
                        low[v] = low[v].min(index[w]);
                    }
                    continue;
                }
                work.pop();
                if let Some(&(parent, _)) = work.last() {
                    low[parent] = low[parent].min(low[v]);
                }
                if low[v] == index[v] {
                    let mut component = Vec::new();
                    loop {
                        let w = stack.pop().expect("v is still stacked");
                        on[w] = false;
                        component.push(w);
                        if w == v {
                            break;
                        }
                    }
                    component.sort_unstable();
                    out.push(component);
                }
            }
        }
        out
    }

    /// One line that respects the order. Entries in a contradiction stay together. Among what
    /// is free to go either way, the store is listed first and then ids, never a clock.
    pub fn line(&self, entries: &[Entry]) -> Vec<usize> {
        let components = self.components();
        let mut of = vec![0; entries.len()];
        for (c, members) in components.iter().enumerate() {
            for &m in members {
                of[m] = c;
            }
        }
        let rank = |i: usize| {
            let e = &entries[i];
            let source = match e.writer.split(':').next().unwrap_or("") {
                STORE => 0u8,
                "git" => 1,
                "saga" => 2,
                _ => 3,
            };
            (source, e.writer.clone(), e.n, i)
        };
        let mut waiting = vec![0usize; components.len()];
        for (to, froms) in self.preds.iter().enumerate() {
            waiting[of[to]] += froms.keys().filter(|&&f| of[f] != of[to]).count();
        }
        let mut ready: BinaryHeap<_> = (0..components.len())
            .filter(|&c| waiting[c] == 0)
            .map(|c| Reverse((rank(components[c][0]), c)))
            .collect();
        let mut out = Vec::with_capacity(entries.len());
        while let Some(Reverse((_, c))) = ready.pop() {
            for &m in &components[c] {
                out.push(m);
                for &s in &self.succs[m] {
                    if of[s] != c {
                        waiting[of[s]] -= 1;
                        if waiting[of[s]] == 0 {
                            ready.push(Reverse((rank(components[of[s]][0]), of[s])));
                        }
                    }
                }
            }
        }
        out
    }

    fn reach(
        &self,
        from: impl Iterator<Item = usize>,
        next: impl Fn(usize) -> Vec<usize>,
    ) -> Vec<bool> {
        let mut seen = vec![false; self.preds.len()];
        let mut todo: Vec<usize> = from.collect();
        while let Some(v) = todo.pop() {
            for w in next(v) {
                if !seen[w] {
                    seen[w] = true;
                    todo.push(w);
                }
            }
        }
        seen
    }

    /// Which entries stay between the two points: all but those the order puts before the
    /// first or after the second.
    pub fn between(&self, entries: &[Entry], from: u64, to: u64) -> Vec<bool> {
        let outside = |i: usize, early: bool| {
            entries[i]
                .rev()
                .is_some_and(|r| if early { r < from } else { r > to })
        };
        let early = (0..entries.len()).filter(|&i| outside(i, true));
        let late = (0..entries.len()).filter(|&i| outside(i, false));
        let before = self.reach(early, |v| self.preds[v].keys().copied().collect());
        let after = self.reach(late, |v| self.succs[v].clone());
        (0..entries.len())
            .map(|i| !(outside(i, true) || outside(i, false) || before[i] || after[i]))
            .collect()
    }

    /// Every entry that leads to one of `from`, through `because` alone, and `from` itself.
    pub fn causes(&self, from: &[usize]) -> Vec<bool> {
        let because = |v: usize| {
            self.preds[v]
                .iter()
                .filter(|(_, r)| **r == Rule::Because)
                .map(|(p, _)| *p)
                .collect()
        };
        let mut seen = self.reach(from.iter().copied(), because);
        from.iter().for_each(|&f| seen[f] = true);
        seen
    }

    /// The links between the kept entries: each to the nearest kept ones before it, so an order
    /// that runs through a dropped entry is not lost.
    pub fn among(&self, entries: &[Entry], keep: &[bool]) -> Vec<BTreeMap<usize, Rule>> {
        let mut nearest: Vec<BTreeMap<usize, Rule>> = vec![BTreeMap::new(); entries.len()];
        for i in self.line(entries) {
            let mut mine = BTreeMap::new();
            for (&p, &rule) in &self.preds[i] {
                if keep[p] {
                    mine.entry(p).or_insert(rule);
                } else {
                    for (&q, &r) in &nearest[p] {
                        mine.entry(q).or_insert(r);
                    }
                }
            }
            nearest[i] = mine;
        }
        nearest
    }
}

/// The three counts of what is missing.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct Counts {
    pub causes_with_no_entry: usize,
    pub asked_with_no_answer: usize,
    pub changes_with_no_asker: usize,
}

/// What sources hold that was not read into the edda.
#[derive(Debug, Default)]
pub struct Elsewhere {
    pub ids: HashSet<String>,
    /// Asked entries whose answer is among them.
    pub answered: HashSet<String>,
}

/// `all` is everything read, `keep` what the edda shows, and `chain` that and what caused it.
pub fn counts(all: &[Entry], keep: &[bool], chain: &[bool], elsewhere: &Elsewhere) -> Counts {
    let known: HashMap<&str, &Entry> = all.iter().map(|e| (e.id.as_str(), e)).collect();
    let answered: HashSet<&str> = all
        .iter()
        .filter(|e| e.class == Class::Answered)
        .flat_map(|e| e.because.iter().map(String::as_str))
        .collect();
    let mut missing = BTreeSet::new();
    let mut counts = Counts::default();
    for (e, _) in all.iter().zip(chain).filter(|(_, k)| **k) {
        for c in &e.because {
            if !known.contains_key(c.as_str()) && !elsewhere.ids.contains(c) {
                missing.insert(c.as_str());
            }
        }
    }
    for (e, _) in all.iter().zip(keep).filter(|(_, k)| **k) {
        if e.class == Class::Asked
            && !answered.contains(e.id.as_str())
            && !elsewhere.answered.contains(&e.id)
        {
            counts.asked_with_no_answer += 1;
        }
        let change = e.writer == STORE || e.writer.starts_with("git:");
        let asker = e.because.iter().any(|c| {
            known
                .get(c.as_str())
                .is_some_and(|c| c.class == Class::Asked)
        });
        if change && e.class == Class::Done && !asker {
            counts.changes_with_no_asker += 1;
        }
    }
    counts.causes_with_no_entry = missing.len();
    counts
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use serde_json::json;
    use spira_test_id::test_id;

    pub(crate) fn entry(writer: &str, n: u64, class: Class, because: &[&str]) -> Entry {
        let id = format!("{writer}:{n}");
        Entry {
            id,
            class,
            because: because.iter().map(|s| s.to_string()).collect(),
            seen: (writer == STORE).then_some(n),
            at: None,
            who: "w".into(),
            about: vec![],
            what: json!({"kind": "k"}),
            writer: writer.into(),
            n,
        }
    }

    fn ids(entries: &[Entry], set: impl IntoIterator<Item = usize>) -> Vec<&str> {
        set.into_iter().map(|i| entries[i].id.as_str()).collect()
    }

    fn ordered(g: &Graph, a: usize, b: usize) -> bool {
        g.reach([a].into_iter(), |v| g.succs[v].clone())[b]
    }

    #[test_id(teee7ee)]
    #[test]
    fn only_writer_numbers_causes_and_what_was_seen_order_anything() {
        let mut es = vec![
            entry(STORE, 10, Class::Done, &[]),
            entry(STORE, 20, Class::Done, &[]),
            entry("sched:a", 0, Class::Asked, &[]),
            entry("sched:b", 0, Class::Answered, &["sched:a:0"]),
            entry("saga:x", 0, Class::Done, &[]),
        ];
        es[0].at = Some(9);
        es[4].at = Some(1);
        es[4].seen = Some(15);
        let g = Graph::build(&es);
        assert!(ordered(&g, 0, 1), "one writer, lower number");
        assert!(ordered(&g, 2, 3), "named in because");
        assert!(ordered(&g, 0, 4), "seen at or above the change");
        for (a, b) in [(1, 4), (4, 1), (2, 0), (0, 2), (3, 4), (4, 3)] {
            assert!(!ordered(&g, a, b), "{a} and {b} are side by side");
        }
        assert!(g.cycles().is_empty());
    }

    #[test_id(tfyp7aw)]
    #[test]
    fn something_that_comes_before_itself_is_named_and_no_link_is_dropped() {
        let es = vec![
            entry("sched:a", 0, Class::Decided, &["sched:c:0"]),
            entry("sched:b", 0, Class::Decided, &["sched:a:0"]),
            entry("sched:c", 0, Class::Decided, &["sched:b:0"]),
            entry("sched:d", 0, Class::Decided, &["sched:c:0"]),
        ];
        let g = Graph::build(&es);
        let cycles = g.cycles();
        assert_eq!(cycles.len(), 1);
        assert_eq!(
            ids(&es, cycles[0].iter().copied()),
            ["sched:a:0", "sched:b:0", "sched:c:0"]
        );
        assert_eq!(g.preds.iter().map(|p| p.len()).sum::<usize>(), 4);
        assert_eq!(
            ids(&es, g.line(&es)),
            ["sched:a:0", "sched:b:0", "sched:c:0", "sched:d:0"]
        );
    }

    #[test_id(t79xc7e)]
    #[test]
    fn an_entry_leaves_only_when_the_order_puts_it_outside() {
        let mut es = vec![
            entry(STORE, 1, Class::Done, &[]),
            entry(STORE, 5, Class::Done, &[]),
            entry(STORE, 9, Class::Done, &[]),
            entry("sched:early", 0, Class::Decided, &[]),
            entry("sched:free", 0, Class::Decided, &[]),
            entry("sched:late", 0, Class::Decided, &[]),
        ];
        es[0].because = vec!["sched:early:0".into()];
        es[5].seen = Some(9);
        let g = Graph::build(&es);
        let keep = g.between(&es, 5, 5);
        let kept = (0..es.len()).filter(|&i| keep[i]);
        assert_eq!(ids(&es, kept), ["store:5", "sched:free:0"]);
    }

    #[test_id(tl0jwa5)]
    #[test]
    fn an_order_through_a_dropped_entry_is_kept() {
        let es = vec![
            entry("sched:a", 0, Class::Decided, &[]),
            entry("sched:b", 0, Class::Decided, &["sched:a:0"]),
            entry("sched:c", 0, Class::Decided, &["sched:b:0"]),
        ];
        let among = Graph::build(&es).among(&es, &[true, false, true]);
        assert_eq!(among[2].keys().copied().collect::<Vec<_>>(), [0]);
    }

    #[test_id(two4jqw)]
    #[test]
    fn the_three_counts() {
        let es = vec![
            entry(STORE, 1, Class::Done, &[]),
            entry(STORE, 2, Class::Done, &["sched:ask:0"]),
            entry("sched:ask", 0, Class::Asked, &["sched:gone:0"]),
            entry("sched:lost", 0, Class::Asked, &["sched:gone:0"]),
            entry("sched:heard", 0, Class::Answered, &["sched:ask:0"]),
        ];
        let got = counts(&es, &[true; 5], &[true; 5], &Elsewhere::default());
        assert_eq!(
            got,
            Counts {
                causes_with_no_entry: 1,
                asked_with_no_answer: 1,
                changes_with_no_asker: 1,
            }
        );
    }

    #[test_id(tqkb4ny)]
    #[test]
    fn counts_above_any_bound_are_exact() {
        let n = 20_000;
        let gone: Vec<String> = (0..n).map(|i| format!("sched:gone:{i}")).collect();
        let mut es: Vec<Entry> = gone
            .iter()
            .enumerate()
            .map(|(i, g)| entry("sched:ask", i as u64, Class::Asked, &[g]))
            .collect();
        es.extend((0..n).map(|i| entry(STORE, i as u64 + 1, Class::Done, &[])));
        let all = vec![true; es.len()];
        let got = counts(&es, &all, &all, &Elsewhere::default());
        assert_eq!(got.causes_with_no_entry, n);
        assert_eq!(got.asked_with_no_answer, n);
        assert_eq!(got.changes_with_no_asker, n);
    }
}
