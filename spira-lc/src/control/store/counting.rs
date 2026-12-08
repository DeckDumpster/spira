//! A backend that records each read it serves, for tests that hold a query to its bound.

use state_store::{Backend, MemBackend};

/// Each read a backend served, by kind, prefix and limit: what a list's reads are held to.
#[derive(Default)]
pub(crate) struct Counting {
    pub(crate) inner: MemBackend,
    pub(crate) reads: std::sync::Mutex<Vec<(&'static str, String, usize)>>,
    pub(crate) many_calls: std::sync::Mutex<Vec<String>>,
    /// The prefix and cursor of each `range` call.
    pub(crate) afters: std::sync::Mutex<Vec<(String, Option<String>)>>,
    pub(crate) widths: std::sync::Mutex<Vec<(&'static str, usize)>>,
    /// The kind of read that fails, once noted.
    pub(crate) failing: std::sync::Mutex<Option<&'static str>>,
}

impl Counting {
    pub(crate) fn note(&self, kind: &'static str, key: &str, limit: usize) {
        self.reads
            .lock()
            .unwrap()
            .push((kind, key.to_string(), limit));
    }
    fn fail(&self, kind: &'static str) -> state_store::Result<()> {
        match *self.failing.lock().unwrap() {
            Some(k) if k == kind => Err(state_store::Error::Backend(
                "read ended: held past max_read_ms".into(),
            )),
            _ => Ok(()),
        }
    }
    fn width(&self, kind: &'static str, keys: usize) {
        self.widths.lock().unwrap().push((kind, keys));
    }
    /// The keys or rows each read call asked for, by kind, since the last call: a range's `limit`,
    /// not the rows it returned.
    pub(crate) fn take_widths(&self) -> Vec<(&'static str, usize)> {
        std::mem::take(&mut *self.widths.lock().unwrap())
    }
    pub(crate) fn take_many_calls(&self) -> Vec<String> {
        std::mem::take(&mut *self.many_calls.lock().unwrap())
    }
    pub(crate) fn take(&self) -> Vec<(&'static str, String, usize)> {
        std::mem::take(&mut *self.reads.lock().unwrap())
    }
}

impl Backend for Counting {
    fn head(&self) -> state_store::Result<u64> {
        self.inner.head()
    }
    fn due(&self, now: u64, limit: usize, at: u64) -> state_store::Result<Vec<String>> {
        self.note("due", "", limit);
        self.inner.due(now, limit, at)
    }

    fn owned_by(
        &self,
        owner: &str,
        after: Option<&str>,
        limit: usize,
        at: u64,
    ) -> state_store::Result<Vec<String>> {
        self.note("owned_by", owner, limit);
        self.inner.owned_by(owner, after, limit, at)
    }
    fn range_newest_opened(
        &self,
        prefix: &str,
        since: i64,
        limit: usize,
        at: u64,
    ) -> state_store::Result<Vec<(String, state_store::Version)>> {
        self.note("range_newest_opened", prefix, limit);
        self.fail("range_newest_opened")?;
        self.inner.range_newest_opened(prefix, since, limit, at)
    }
    fn range_by_seq(
        &self,
        prefix: &str,
        after_seq: u64,
        limit: usize,
        at: u64,
    ) -> state_store::Result<Vec<(String, state_store::Version)>> {
        self.note("range_by_seq", prefix, limit);
        self.inner.range_by_seq(prefix, after_seq, limit, at)
    }
    fn range_kind_since(
        &self,
        prefix: &str,
        kind: &str,
        since: i64,
        after: Option<(i64, &str)>,
        limit: usize,
        at: u64,
    ) -> state_store::Result<Vec<(String, state_store::Version)>> {
        self.note("range_kind_since", prefix, limit);
        self.inner
            .range_kind_since(prefix, kind, since, after, limit, at)
    }
    fn get(&self, key: &str, at: u64) -> state_store::Result<Option<state_store::Version>> {
        self.note("get", key, 1);
        self.width("get", 1);
        self.inner.get(key, at)
    }
    fn get_many(
        &self,
        keys: &[&str],
        at: u64,
    ) -> state_store::Result<Vec<Option<state_store::Version>>> {
        if let Some(first) = keys.first() {
            self.many_calls.lock().unwrap().push(first.to_string());
        }
        self.width("get_many", keys.len());
        for k in keys {
            self.note("get_many", k, 1);
        }
        self.inner.get_many(keys, at)
    }
    fn range(
        &self,
        prefix: &str,
        after: Option<&str>,
        limit: usize,
        at: u64,
    ) -> state_store::Result<Vec<(String, state_store::Version)>> {
        self.note("range", prefix, limit);
        self.afters
            .lock()
            .unwrap()
            .push((prefix.to_string(), after.map(str::to_string)));
        self.width("range", limit);
        self.inner.range(prefix, after, limit, at)
    }
    fn range_in_state(
        &self,
        prefix: &str,
        state: &str,
        after: Option<&str>,
        limit: usize,
        at: u64,
    ) -> state_store::Result<Vec<(String, state_store::Version)>> {
        self.note("range_in_state", &format!("{prefix}{state}"), limit);
        self.width("range_in_state", limit);
        self.fail("range_in_state")?;
        self.inner.range_in_state(prefix, state, after, limit, at)
    }
    fn usage_page(
        &self,
        after: Option<&str>,
        limit: usize,
    ) -> state_store::Result<state_store::backend::UsagePage> {
        self.note("usage_page", after.unwrap_or(""), limit);
        self.inner.usage_page(after, limit)
    }
    fn file_bytes(&self) -> state_store::Result<(u64, u64)> {
        self.note("file_bytes", "", 0);
        Ok((1, 0))
    }
    fn commit(&self, expect: u64, batch: &[state_store::Write]) -> state_store::Result<u64> {
        self.inner.commit(expect, batch)
    }
    fn log(&self, from: u64, max_mains: usize) -> state_store::Result<Vec<state_store::LogEntry>> {
        self.inner.log(from, max_mains)
    }
    fn compact(&self, rev: u64) -> state_store::Result<()> {
        self.inner.compact(rev)
    }
    fn compacted(&self) -> state_store::Result<u64> {
        self.inner.compacted()
    }
}
