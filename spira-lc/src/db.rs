//! The beads database's reader, and the administrator's connection the `admin-*` verbs use. Both speak the MySQL protocol to Dolt's `sql-server` themselves (`wire.rs`) over reused
//! connections; forking the `dolt` CLI per query cost a process start on every call. The
//! lifecycle machine itself never touches this: it lives in the control store.

use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::reach::Reach;
use crate::wire::Wire;

/// A query's server-side deadline: a statement that has not answered in this long is
/// abandoned and reported as [`DEADLINE_MESSAGE`], never as a partial answer.
pub const QUERY_DEADLINE: std::time::Duration = std::time::Duration::from_secs(10); // batch-job: queries queue behind a loaded Dolt in the round VM
pub const DEADLINE_MESSAGE: &str = spira_store::lc_call::DEADLINE_MESSAGE;

/// The administrator's socket limit: dropping a database on a Dolt under load outlasts a query.
// batch-job: one-off admin statement, bounded at 120 s; not a query on any serving path.
pub const ADMIN_IO_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

/// The socket limit of a collection, which answers only when the whole live store is rewritten.
pub const GC_IO_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(4 * 3600); // batch-job: a gc rewrites the whole live store

/// How many sessions a reader connection holds open at most: a read waits for another only
/// when all of them are busy.
pub const READER_SESSIONS: usize = 4;

/// A connect that fails is retried this many times in all: nothing has been sent, so a
/// retry cannot double a write.
const CONNECT_ATTEMPTS: u32 = 3;

thread_local! {
    static ABANDONABLE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Puts back the thread's earlier mark when dropped.
pub struct AbandonScope(bool);

impl Drop for AbandonScope {
    fn drop(&mut self) {
        ABANDONABLE.with(|a| a.set(self.0));
    }
}

/// Marks this thread's request as a read, whose answer nobody takes after its
/// [`state_store::phases::deadline`]: from then a statement not yet started never starts, and a
/// running one loses its session, which ends it on the server. Never for a write: a script cut
/// mid-commit may or may not have applied.
pub fn abandon_reads_scoped() -> AbandonScope {
    AbandonScope(ABANDONABLE.with(|a| a.replace(true)))
}

/// When this thread's statements are given up; `None` for anything but a read with a deadline.
fn abandon_at() -> Option<Instant> {
    ABANDONABLE
        .with(|a| a.get())
        .then(state_store::phases::deadline)
        .flatten()
}

fn abandoned() -> ScriptFailure {
    ScriptFailure::CannotTell(DEADLINE_MESSAGE.to_string())
}

/// What is left before `until`; `Err` once nothing is.
fn left_before(until: Option<Instant>) -> Result<Option<Duration>, ScriptFailure> {
    let Some(until) = until else { return Ok(None) };
    let left = until.saturating_duration_since(Instant::now()); // clock-safe: the request deadline is a monotonic instant the server sets
    if left.is_zero() {
        Err(abandoned())
    } else {
        Ok(Some(left))
    }
}

/// The server answered and said no (no such database, bad credentials): asking again, after a
/// backoff, gets the same answer.
fn refused_for_good(e: &ScriptFailure) -> bool {
    matches!(e, ScriptFailure::CannotTell(m) if m.starts_with("Error 1049 ") || m.starts_with("Error 1045 "))
}

fn is_error_packet(message: &str) -> bool {
    message.starts_with("Error ")
}

/// The failure is the server's own error packet or its refusal of a transaction.
fn server_answered(e: &ScriptFailure) -> bool {
    match e {
        ScriptFailure::LostRace => true,
        ScriptFailure::CannotTell(m) => is_error_packet(m),
    }
}

fn refused_login(e: &ScriptFailure) -> bool {
    matches!(e, ScriptFailure::CannotTell(m) if m.starts_with("Error 1045 "))
}

/// The password now in `file`, when it differs from the one in use.
fn reloaded_password(
    file: &str,
    current: &str,
    read: impl Fn(&str) -> std::io::Result<String>,
) -> Option<String> {
    let fresh = read(file).ok()?.trim().to_string();
    (!fresh.is_empty() && fresh != current).then_some(fresh)
}

fn connect_backoff(attempt: u32) -> std::time::Duration {
    std::time::Duration::from_millis(200u64 << (attempt - 1).min(6))
}

// The String is surfaced only through the derived `Debug` impl (every caller prints the
// error with `{e:?}`), which rustc's dead-code analysis does not count as a read.
#[derive(Debug)]
#[allow(dead_code)]
pub enum DbError {
    /// The server is unreachable, or its output could not be parsed. The caller cannot tell
    /// whether a statement applied — exit code 2.
    CannotTell(String),
}

impl DbError {
    /// The failure is the server's own error packet, so the server was reached.
    pub(crate) fn server_answered(&self) -> bool {
        let DbError::CannotTell(m) = self;
        is_error_packet(m)
    }
}

pub struct Conn {
    pub host: String,
    pub port: u16,
    pub user: String,
    password: Mutex<String>,
    password_file: Option<String>,
    pub database: String,
    /// Live sessions, opened on demand and dropped on any failure: after an error a
    /// transaction may still be open, so the next call starts from a fresh session.
    sessions: Sessions<Wire>,
    /// The socket read/write limit for this connection.
    pub io_timeout: std::time::Duration,
}

impl Conn {
    /// A read-only connection to the beads database: `user` logs in with the secret `password_file`
    /// holds. Lazy: nothing connects until the first query.
    pub fn reader(
        host: &str,
        port: u16,
        user: &str,
        password_file: &str,
        database: &str,
    ) -> Result<Conn, String> {
        let password = password_from(Some(password_file.to_string()), None, |p| {
            std::fs::read_to_string(p)
        })?;
        Ok(Conn {
            host: host.to_string(),
            port,
            user: user.to_string(),
            password: Mutex::new(password),
            password_file: Some(password_file.to_string()).filter(|p| !p.is_empty()),
            database: database.to_string(),
            sessions: Sessions::observing(READER_SESSIONS, Reach::of(host, port)),
            io_timeout: QUERY_DEADLINE,
        })
    }

    /// A read-write connection to the beads database, logging in as the writer. One session, so
    /// the transactions it runs queue rather than race each other.
    pub fn writer(
        host: &str,
        port: u16,
        user: &str,
        password_file: &str,
        database: &str,
    ) -> Result<Conn, String> {
        Ok(Conn {
            sessions: Sessions::observing(1, Reach::of(host, port)),
            ..Conn::reader(host, port, user, password_file, database)?
        })
    }

    /// Runs `f` on one session, so a transaction's statements cannot interleave with another
    /// caller's. A session that failed on anything but a lost race is dropped.
    pub fn transaction<T>(
        &self,
        f: impl FnOnce(&mut dyn crate::content_write::Tx) -> T,
    ) -> Result<T, String> {
        self.sessions
            .with_session(
                || self.connect(),
                |wire| {
                    let mut tx = WireTx {
                        wire,
                        reach: &self.sessions.reach,
                        healthy: true,
                    };
                    let out = f(&mut tx);
                    if tx.healthy {
                        self.sessions.reach.answered();
                        crate::admin_writer::content_answered();
                    }
                    (out, tx.healthy)
                },
            )
            .map_err(|e| match e {
                ScriptFailure::CannotTell(m) => m,
                ScriptFailure::LostRace => "a connect lost a race".into(),
            })
    }

    /// The administrator, with no default database: what a statement that names its own database runs as.
    pub fn administrator(host: &str, port: u16, user: &str, password: String) -> Conn {
        Conn {
            host: host.to_string(),
            port,
            user: user.to_string(),
            password: Mutex::new(password),
            password_file: None,
            database: String::new(),
            sessions: Sessions::observing(1, Reach::of(host, port)),
            io_timeout: ADMIN_IO_TIMEOUT,
        }
    }

    /// A connection to a port nothing listens on: whatever answers through it was not read from Dolt.
    #[cfg(test)]
    pub fn unreachable() -> Conn {
        Conn {
            host: "127.0.0.1".into(),
            port: 1,
            user: String::new(),
            password: Mutex::new(String::new()),
            password_file: None,
            database: String::new(),
            sessions: Sessions::new(1),
            io_timeout: std::time::Duration::from_millis(200),
        }
    }

    pub(crate) fn working(&self) -> crate::reach::Working<'_> {
        self.sessions.reach.working()
    }

    fn database(&self) -> Option<&str> {
        Some(self.database.as_str()).filter(|d| !d.is_empty())
    }

    fn connect(&self) -> Result<Wire, ScriptFailure> {
        let mut failure = None;
        for attempt in 0..CONNECT_ATTEMPTS {
            if attempt > 0 {
                std::thread::sleep(connect_backoff(attempt));
            }
            match self.connect_once() {
                Ok(w) => return Ok(w),
                Err(e) if refused_for_good(&e) => return Err(e),
                Err(e) => failure = Some(e),
            }
        }
        Err(failure.expect("CONNECT_ATTEMPTS is at least one"))
    }

    /// One login. A long-lived process holds the password it read at startup, so a rotation
    /// would lock it out until restarted: on a refusal the credential file is read again and,
    /// if it now holds a different password, the login is retried with it and it is kept.
    fn connect_once(&self) -> Result<Wire, ScriptFailure> {
        let current = self
            .password
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let first = Wire::connect_with(
            &self.host,
            self.port,
            &self.user,
            &current,
            self.database(),
            self.io_timeout,
            &self.sessions.reach,
        );
        match (&first, self.password_file.as_deref()) {
            (Err(e), Some(file)) if refused_login(e) => {
                let Some(fresh) = reloaded_password(file, &current, |p| std::fs::read_to_string(p))
                else {
                    return first;
                };
                let retry = Wire::connect_with(
                    &self.host,
                    self.port,
                    &self.user,
                    &fresh,
                    self.database(),
                    self.io_timeout,
                    &self.sessions.reach,
                );
                if retry.is_ok() {
                    *self.password.lock().unwrap_or_else(|e| e.into_inner()) = fresh;
                }
                retry
            }
            _ => first,
        }
    }

    /// A single query: the rows of its last result set.
    pub fn query(&self, sql: &str) -> Result<Vec<Value>, DbError> {
        match self.run(sql) {
            Ok(sets) => Ok(sets.into_iter().last().unwrap_or_default()),
            Err(ScriptFailure::LostRace) => {
                Err(DbError::CannotTell("a statement lost a race".into()))
            }
            Err(ScriptFailure::CannotTell(e)) => Err(DbError::CannotTell(e)),
        }
    }

    /// One statement that returns no rows.
    pub fn execute(&self, sql: &str) -> Result<(), DbError> {
        match self.run(sql) {
            Ok(_) => Ok(()),
            Err(ScriptFailure::LostRace) => {
                Err(DbError::CannotTell("a statement lost a race".into()))
            }
            Err(ScriptFailure::CannotTell(e)) => Err(DbError::CannotTell(e)),
        }
    }

    fn run(&self, script: &str) -> Result<Vec<Vec<Value>>, ScriptFailure> {
        self.sessions
            .run(|| self.connect(), script)
            .inspect(|_| crate::admin_writer::content_answered())
    }
}

/// What a pooled session does: `Wire` over the socket, a double in tests.
pub(crate) trait Session {
    fn exec(&mut self, script: &str) -> Result<Vec<Vec<Value>>, ScriptFailure>;
    /// The next `exec` fails from `until` on; `None` leaves the connection's own limit.
    fn limit(&mut self, until: Option<Instant>) -> bool;
    fn idle_too_long(&self) -> bool;
    fn ping(&mut self) -> bool;
    /// The connection itself failed, not just the statement or its time limit.
    fn lost(&self) -> bool {
        false
    }
}

impl Session for Wire {
    fn exec(&mut self, script: &str) -> Result<Vec<Vec<Value>>, ScriptFailure> {
        Wire::exec(self, script)
    }
    fn limit(&mut self, until: Option<Instant>) -> bool {
        Wire::limit(self, until)
    }
    fn idle_too_long(&self) -> bool {
        Wire::idle_too_long(self)
    }
    fn ping(&mut self) -> bool {
        Wire::ping(self)
    }
    fn lost(&self) -> bool {
        Wire::lost(self)
    }
}

struct Pool<S> {
    idle: Vec<S>,
    /// Sessions idle or checked out; a failed one stops counting.
    open: usize,
}

pub(crate) struct Sessions<S> {
    cap: usize,
    pool: Mutex<Pool<S>>,
    released: Condvar,
    reach: Arc<Reach>,
}

impl<S: Session> Sessions<S> {
    #[cfg(test)]
    pub(crate) fn new(cap: usize) -> Self {
        Sessions::observing(cap, Default::default())
    }

    fn observing(cap: usize, reach: Arc<Reach>) -> Self {
        Sessions {
            reach,
            cap,
            pool: Mutex::new(Pool {
                idle: Vec::new(),
                open: 0,
            }),
            released: Condvar::new(),
        }
    }

    /// Runs `script` on an idle session, a fresh one while under the cap, or the next one released,
    /// given up as [`abandon_reads_scoped`] says.
    ///
    /// A read or a lone SELECT whose session was lost is asked again on another, up to once for
    /// each place the pool has: a session left from before a restart is dead, and asking twice
    /// changes nothing.
    pub(crate) fn run(
        &self,
        open: impl Fn() -> Result<S, ScriptFailure>,
        script: &str,
    ) -> Result<Vec<Vec<Value>>, ScriptFailure> {
        let read = ABANDONABLE.with(|a| a.get());
        let repeatable = read || crate::wire::lone_select(script);
        let lost = std::cell::Cell::new(false);
        let mut asked = 0;
        loop {
            lost.set(false);
            let out = self.run_once(&open, script, &lost);
            asked += 1;
            if !(repeatable && lost.get() && asked <= self.cap) {
                return out;
            }
            // A writing request may have sent a change before this SELECT: that mark stays.
            if let Some(request) = state_store::phases::current().filter(|_| read) {
                request.note_content_unsent();
            }
        }
    }

    fn run_once(
        &self,
        open: &impl Fn() -> Result<S, ScriptFailure>,
        script: &str,
        was_lost: &std::cell::Cell<bool>,
    ) -> Result<Vec<Vec<Value>>, ScriptFailure> {
        let until = abandon_at();
        self.with_session_until(until, open, |session| {
            // Asked again here: connecting may have used what was left.
            if let Err(e) = left_before(until) {
                return (Err(e), true);
            }
            if !session.limit(until) {
                return (
                    Err(ScriptFailure::CannotTell(
                        "the session's socket limit could not be set".into(),
                    )),
                    false,
                );
            }
            let started = std::time::Instant::now();
            let out = state_store::phases::time(state_store::phases::Phase::ContentQuery, || {
                session.exec(script)
            });
            let took = started.elapsed();
            let lost = session.lost();
            was_lost.set(lost);
            if lost {
                self.reach.lost();
            } else if out.as_ref().err().is_none_or(server_answered) {
                self.reach.answered();
            }
            crate::slow::record_statement(took, script, lost);
            state_store::phases::record_content_statement(took, || crate::slow::shape(script));
            let healthy = out.is_ok() && session.limit(None);
            (out, healthy)
        })?
    }

    /// Whether a place is free, idle or under the cap, by `until`.
    #[cfg(test)]
    pub(crate) fn place_free_by(&self, until: Instant) -> bool {
        let mut pool = self.pool.lock().unwrap_or_else(|e| e.into_inner());
        while pool.idle.is_empty() && pool.open >= self.cap {
            let Some(left) = until.checked_duration_since(Instant::now()) else {
                return false;
            }; // clock-safe: a monotonic bound on a condvar wait
            pool = self
                .released
                .wait_timeout(pool, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        true
    }

    /// Hands `f` an idle session, a fresh one while under the cap, or the next one released; `f`
    /// says whether the session may be reused. The pool lock is never held across `f` or a connect.
    pub(crate) fn with_session<T>(
        &self,
        open: impl Fn() -> Result<S, ScriptFailure>,
        f: impl FnOnce(&mut S) -> (T, bool),
    ) -> Result<T, ScriptFailure> {
        self.with_session_until(None, open, f)
    }

    /// [`Self::with_session`], giving up the wait for a place at `until`.
    fn with_session_until<T>(
        &self,
        until: Option<Instant>,
        open: impl Fn() -> Result<S, ScriptFailure>,
        f: impl FnOnce(&mut S) -> (T, bool),
    ) -> Result<T, ScriptFailure> {
        let _working = self.reach.working();
        let waiting = state_store::phases::begin(state_store::phases::Phase::ContentWait);
        let mut pool = self.pool.lock().unwrap_or_else(|e| e.into_inner());
        let idle = loop {
            if let Some(s) = pool.idle.pop() {
                break Some(s);
            }
            if pool.open < self.cap {
                pool.open += 1;
                break None;
            }
            // Only with no place free, so a waiter that was woken for one never leaves it unclaimed.
            pool = match left_before(until)? {
                Some(left) => {
                    self.released
                        .wait_timeout(pool, left)
                        .unwrap_or_else(|e| e.into_inner())
                        .0
                }
                None => self.released.wait(pool).unwrap_or_else(|e| e.into_inner()),
            };
        };
        drop(pool);
        let mut slot = Slot {
            pool: self,
            session: idle,
        };
        #[allow(clippy::manual_filter)]
        let ready = slot.session.take().and_then(|mut s| {
            if s.idle_too_long() && !s.ping() {
                if s.lost() {
                    self.reach.lost();
                }
                None
            } else {
                Some(s)
            }
        });
        let mut session = match ready {
            Some(s) => s,
            None => {
                let started = Instant::now(); // clock-safe: measures the connect's own wall time
                let opened = open();
                crate::slow::connected(started.elapsed());
                opened?
            }
        };
        drop(waiting);
        let (out, healthy) = f(&mut session);
        if healthy {
            slot.session = Some(session);
        }
        Ok(out)
    }
}

/// A reserved place in the pool. Dropping it, on unwind too, returns the session if one is
/// still held, else frees the place, and wakes a waiting read.
struct Slot<'a, S: Session> {
    pool: &'a Sessions<S>,
    session: Option<S>,
}

impl<S: Session> Drop for Slot<'_, S> {
    fn drop(&mut self) {
        let mut pool = self.pool.pool.lock().unwrap_or_else(|e| e.into_inner());
        match self.session.take() {
            Some(s) => pool.idle.push(s),
            None => pool.open -= 1,
        }
        drop(pool);
        self.pool.released.notify_one();
    }
}

struct WireTx<'a> {
    wire: &'a mut Wire,
    reach: &'a Reach,
    healthy: bool,
}

impl crate::content_write::Tx for WireTx<'_> {
    fn send(&mut self, sql: &str) -> Result<(), crate::content_write::Fail> {
        let started = std::time::Instant::now();
        let out = state_store::phases::time(state_store::phases::Phase::ContentQuery, || {
            self.wire.exec(sql)
        });
        let took = started.elapsed();
        let lost = self.wire.lost();
        if lost {
            self.reach.lost();
        }
        crate::slow::record_statement(took, sql, lost);
        state_store::phases::record_content_statement(took, || crate::slow::shape(sql));
        out.map(|_| ()).map_err(|e| match e {
            ScriptFailure::LostRace => crate::content_write::Fail::Conflict,
            ScriptFailure::CannotTell(m) => {
                self.healthy = false;
                if m.starts_with("Error 1142 ") {
                    return crate::content_write::Fail::Denied(m);
                }
                if lost {
                    return crate::content_write::Fail::Lost(m);
                }
                crate::content_write::Fail::Other(m)
            }
        })
    }
}

pub(crate) enum ScriptFailure {
    /// COMMIT reported a serialization conflict (SQLSTATE 40001).
    LostRace,
    CannotTell(String),
}

/// The password a connection logs in with: the contents of `file` when that names a file and is
/// non-empty, else `password`. A credential file exported empty must not shadow the password.
pub(crate) fn password_from(
    file: Option<String>,
    password: Option<String>,
    read: impl Fn(&str) -> std::io::Result<String>,
) -> Result<String, String> {
    match file.filter(|p| !p.is_empty()) {
        Some(path) => Ok(read(&path)
            .map_err(|e| format!("reading {path}: {e}"))?
            .trim()
            .to_string()),
        None => Ok(password.unwrap_or_default()),
    }
}

#[cfg(test)]
mod password_tests {
    use super::password_from;

    fn no_read(_: &str) -> std::io::Result<String> {
        Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "read must not be called",
        ))
    }

    #[test_id(tmrv5fs)]
    #[test]
    fn an_empty_password_file_falls_back_to_the_password() {
        assert_eq!(
            password_from(Some(String::new()), Some("pw".into()), no_read),
            Ok("pw".into())
        );
    }

    #[test_id(t72k7kv)]
    #[test]
    fn a_named_password_file_wins_and_is_trimmed() {
        assert_eq!(
            password_from(Some("c".into()), Some("pw".into()), |_| Ok(
                "secret\n".into()
            )),
            Ok("secret".into())
        );
    }

    #[test_id(te9i6d9)]
    #[test]
    fn an_unreadable_named_file_is_an_error_not_a_blank_password() {
        assert!(password_from(Some("missing".into()), None, no_read).is_err());
    }
}

#[cfg(test)]
mod connect_tests {
    use super::*;

    #[test_id(tdh7rz7)]
    #[test]
    fn a_refusal_from_the_server_is_not_retried_but_a_dead_socket_is() {
        assert!(refused_for_good(&ScriptFailure::CannotTell(
            "Error 1045 (28000): Access denied".into()
        )));
        assert!(refused_for_good(&ScriptFailure::CannotTell(
            "Error 1049 (42000): Unknown database".into()
        )));
        assert!(!refused_for_good(&ScriptFailure::CannotTell(
            "Connection refused".into()
        )));
        assert!(DbError::CannotTell("Error 1045 (28000): Access denied".into()).server_answered());
        assert!(
            !DbError::CannotTell("connecting to 127.0.0.1:3307: Connection refused".into())
                .server_answered()
        );
    }

    #[test_id(tsyfa4h)]
    #[test]
    fn a_rotated_credential_file_is_picked_up_and_an_unchanged_one_is_not() {
        let read = |_: &str| Ok("new\n".to_string());
        assert_eq!(reloaded_password("f", "old", read).as_deref(), Some("new"));
        assert_eq!(reloaded_password("f", "new", read), None);
        assert_eq!(
            reloaded_password("f", "old", |_: &str| Ok("  \n".to_string())),
            None
        );
    }

    #[test_id(t7mja4h)]
    #[test]
    fn connect_backoff_doubles_from_200ms() {
        assert_eq!(connect_backoff(1), std::time::Duration::from_millis(200));
        assert_eq!(connect_backoff(2), std::time::Duration::from_millis(400));
    }
}

#[cfg(test)]
mod session_pool_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc::{channel, Receiver, Sender};
    use std::sync::Arc;
    use std::time::Duration;

    /// A session whose `block` query waits for a release, or fails at its limit; any other query answers; `boom` fails.
    struct Double {
        limit: Option<Instant>,
        entered: Sender<()>,
        release: Arc<(Mutex<usize>, Condvar)>,
    }

    impl Session for Double {
        fn exec(&mut self, script: &str) -> Result<Vec<Vec<Value>>, ScriptFailure> {
            match script {
                "block" => {
                    self.entered.send(()).unwrap();
                    let (m, c) = &*self.release;
                    let mut n = m.lock().unwrap();
                    while *n == 0 {
                        n = match self.limit {
                            Some(until) => {
                                let (n, waited) = c
                                    .wait_timeout(
                                        n,
                                        until.saturating_duration_since(Instant::now()),
                                    )
                                    .unwrap(); // clock-safe: the limit under test is a monotonic instant
                                if waited.timed_out() {
                                    return Err(abandoned());
                                }
                                n
                            }
                            None => c.wait(n).unwrap(),
                        };
                    }
                    *n -= 1;
                    Ok(vec![])
                }
                "panic" => panic!("session died"),
                "boom" => Err(ScriptFailure::CannotTell("boom".into())),
                _ => Ok(vec![vec![Value::from(1)]]),
            }
        }
        fn limit(&mut self, until: Option<Instant>) -> bool {
            self.limit = until;
            true
        }
        fn idle_too_long(&self) -> bool {
            false
        }
        fn ping(&mut self) -> bool {
            true
        }
    }

    struct Rig {
        pool: Arc<Sessions<Double>>,
        opens: Arc<AtomicUsize>,
        entered_tx: Sender<()>,
        entered: Receiver<()>,
        release: Arc<(Mutex<usize>, Condvar)>,
    }

    impl Rig {
        fn new(cap: usize) -> Rig {
            let (entered_tx, entered) = channel();
            Rig {
                pool: Arc::new(Sessions::new(cap)),
                opens: Arc::new(AtomicUsize::new(0)),
                entered_tx,
                entered,
                release: Arc::new((Mutex::new(0), Condvar::new())),
            }
        }
        /// A read abandoned `after` from now; sends whether it was answered.
        fn read_abandoned(&self, script: &'static str, after: Duration) -> Receiver<bool> {
            let (done_tx, done) = channel();
            let (pool, opens, tx, release) = (
                self.pool.clone(),
                self.opens.clone(),
                self.entered_tx.clone(),
                self.release.clone(),
            );
            std::thread::spawn(move || {
                let _deadline = state_store::phases::deadline_scoped(Instant::now() + after); // clock-safe: the bound under test is a monotonic instant
                let _abandon = abandon_reads_scoped();
                let out = pool.run(
                    || {
                        opens.fetch_add(1, Ordering::SeqCst);
                        Ok(Double {
                            limit: None,
                            entered: tx.clone(),
                            release: release.clone(),
                        })
                    },
                    script,
                );
                let _ = done_tx.send(out.is_ok());
            });
            done
        }
        fn read(&self, script: &'static str) -> Receiver<()> {
            let (done_tx, done) = channel();
            let (pool, opens, tx, release) = (
                self.pool.clone(),
                self.opens.clone(),
                self.entered_tx.clone(),
                self.release.clone(),
            );
            std::thread::spawn(move || {
                let _ = pool.run(
                    || {
                        opens.fetch_add(1, Ordering::SeqCst);
                        Ok(Double {
                            limit: None,
                            entered: tx.clone(),
                            release: release.clone(),
                        })
                    },
                    script,
                );
                let _ = done_tx.send(());
            });
            done
        }
        fn release_one(&self) {
            *self.release.0.lock().unwrap() += 1;
            self.release.1.notify_all();
        }
    }

    const BOUND: Duration = Duration::from_secs(30);

    #[test_id(tfxbhcl)]
    #[test]
    fn a_held_read_does_not_block_another() {
        let rig = Rig::new(READER_SESSIONS);
        let first = rig.read("block");
        rig.entered.recv_timeout(BOUND).unwrap();
        let second = rig.read("fast");
        second
            .recv_timeout(BOUND)
            .expect("read 2 answered while read 1 was held");
        rig.release_one();
        first.recv_timeout(BOUND).unwrap();
    }

    #[test_id(tgqkvyv)]
    #[test]
    fn the_cap_holds_and_a_read_over_it_waits_for_a_release() {
        let rig = Rig::new(READER_SESSIONS);
        let held: Vec<_> = (0..READER_SESSIONS).map(|_| rig.read("block")).collect();
        for _ in 0..READER_SESSIONS {
            rig.entered.recv_timeout(BOUND).unwrap();
        }
        let fifth = rig.read("fast");
        assert_eq!(rig.opens.load(Ordering::SeqCst), READER_SESSIONS);
        rig.release_one();
        fifth
            .recv_timeout(BOUND)
            .expect("5th read answered after a release");
        assert_eq!(rig.opens.load(Ordering::SeqCst), READER_SESSIONS);
        for _ in 1..READER_SESSIONS {
            rig.release_one();
        }
        for h in held {
            h.recv_timeout(BOUND).unwrap();
        }
    }

    fn run_tracked(rig: &Rig, script: &str) -> state_store::phases::Snapshot {
        run_tracked_by(
            rig,
            script,
            Arc::new(state_store::phases::Recorder::default()),
        )
    }

    fn run_tracked_by(
        rig: &Rig,
        script: &str,
        rec: Arc<state_store::phases::Recorder>,
    ) -> state_store::phases::Snapshot {
        state_store::phases::track(rec.clone());
        let (tx, release) = (rig.entered_tx.clone(), rig.release.clone());
        let _ = rig.pool.run(
            || {
                Ok(Double {
                    limit: None,
                    entered: tx.clone(),
                    release: release.clone(),
                })
            },
            script,
        );
        state_store::phases::untrack();
        rec.snapshot()
    }

    #[test_id(ti3db5s)]
    #[test]
    fn a_run_records_one_content_query() {
        let rig = Rig::new(1);
        assert_eq!(run_tracked(&rig, "fast").content_queries, 1);
    }

    #[test_id(t84ywnh)]
    #[test]
    fn a_run_records_its_statement_shape_for_the_span() {
        let rig = Rig::new(1);
        let snap = run_tracked(&rig, "SELECT a FROM t WHERE id = 'x'");
        assert_eq!(snap.content_query_max_shape, "SELECT a FROM t WHERE id = ?");
    }

    #[test_id(t7blkfu)]
    #[test]
    fn a_run_waiting_for_the_only_session_records_the_wait() {
        let rig = Rig::new(1);
        let held = rig.read("block");
        rig.entered.recv_timeout(BOUND).unwrap();
        let rec = Arc::new(state_store::phases::Recorder::default());
        let releaser = {
            let (release, rec) = (rig.release.clone(), rec.clone());
            std::thread::spawn(move || {
                let open_for = loop {
                    let snap = rec.snapshot();
                    if let Some((_, us)) = snap.open_for.iter().find(|p| p.0 == "content_wait") {
                        break *us;
                    }
                    std::thread::yield_now();
                };
                *release.0.lock().unwrap() += 1;
                release.1.notify_all();
                open_for
            })
        };
        let snap = run_tracked_by(&rig, "fast", rec);
        let seen_open_for = releaser.join().unwrap();
        held.recv_timeout(BOUND).unwrap();
        let waited = snap
            .phases
            .iter()
            .find(|p| p.0 == "content_wait")
            .map(|p| p.1)
            .unwrap_or(0);
        assert!(
            waited >= seen_open_for,
            "the wait recorded {waited} us after it was seen open for {seen_open_for} us"
        );
    }

    #[test_id(tjw9e1l)]
    #[test]
    fn a_panicking_read_gives_its_place_back() {
        let rig = Rig::new(1);
        assert!(
            rig.read("panic").recv().is_err(),
            "the read panicked rather than answering"
        );
        assert_eq!(
            rig.pool.pool.lock().unwrap().open,
            0,
            "the panicked read still holds its place"
        );
        let tx = rig.entered_tx.clone();
        let release = rig.release.clone();
        assert!(rig
            .pool
            .run(
                || Ok(Double {
                    limit: None,
                    entered: tx.clone(),
                    release: release.clone()
                }),
                "fast"
            )
            .is_ok());
    }

    #[test_id(t3znxfn)]
    #[test]
    fn the_reader_holds_the_reader_cap_and_the_administrator_one() {
        let admin = Conn::administrator("h", 1, "u", String::new());
        assert_eq!(admin.sessions.cap, 1);
        let dir = testkit::TempDir::new("spira-lc-pool-pw");
        let file = dir.path().join("pw");
        std::fs::write(&file, "pw").unwrap();
        let r = Conn::reader("h", 1, "u", file.to_str().unwrap(), "d").unwrap();
        assert_eq!(r.sessions.cap, READER_SESSIONS);
    }

    #[test_id(t0qt9y0)]
    #[test]
    fn a_running_read_gives_its_place_back_when_it_is_abandoned() {
        let rig = Rig::new(1);
        let cut = rig.read_abandoned("block", Duration::from_millis(20));
        rig.entered.recv_timeout(BOUND).unwrap();
        rig.read("fast")
            .recv_timeout(BOUND)
            .expect("the next read waited behind the abandoned statement");
        assert_eq!(cut.recv_timeout(BOUND), Ok(false));
    }

    #[test_id(tj485ky)]
    #[test]
    fn a_read_abandoned_while_it_waits_for_a_place_never_runs() {
        let rig = Rig::new(1);
        let held = rig.read("block");
        rig.entered.recv_timeout(BOUND).unwrap();
        let waiter = rig.read_abandoned("block", Duration::from_millis(20));
        assert_eq!(
            waiter.recv_timeout(BOUND),
            Ok(false),
            "it gives up without a release"
        );
        assert!(rig.entered.try_recv().is_err(), "its statement started");
        rig.release_one();
        held.recv_timeout(BOUND).unwrap();
        rig.read("fast")
            .recv_timeout(BOUND)
            .expect("the place is free again");
        assert_eq!(rig.opens.load(Ordering::SeqCst), 1);
    }

    #[test_id(tge9nqc)]
    #[test]
    fn a_failed_session_is_not_reused() {
        let rig = Rig::new(READER_SESSIONS);
        rig.read("fast").recv_timeout(BOUND).unwrap();
        assert_eq!(rig.opens.load(Ordering::SeqCst), 1);
        rig.read("boom").recv_timeout(BOUND).unwrap();
        assert_eq!(
            rig.opens.load(Ordering::SeqCst),
            1,
            "boom reused the idle session"
        );
        rig.read("fast").recv_timeout(BOUND).unwrap();
        assert_eq!(rig.opens.load(Ordering::SeqCst), 2);
    }
}

#[cfg(test)]
mod reach_tests {
    use super::*;
    use state_store::phases::{track_scoped, Recorder};
    use std::io::{Read, Write};
    use std::net::TcpListener;

    fn packet(seq: u8, body: &[u8]) -> Vec<u8> {
        let mut out = (body.len() as u32).to_le_bytes()[..3].to_vec();
        out.push(seq);
        out.extend_from_slice(body);
        out
    }

    fn greeting() -> Vec<u8> {
        let mut g = vec![10, b'x', 0];
        g.extend_from_slice(&[0; 4 + 8 + 1]);
        g.extend_from_slice(&[0xff, 0xff, 45, 0, 0, 0xff, 0xff, 21]);
        g.extend_from_slice(&[0; 10 + 13]);
        g
    }

    /// A server that sends `hello`, logs the client in, then hangs up on its first statement.
    fn hangs_up(hello: Vec<u8>) -> Conn {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for mut client in listener.incoming().flatten() {
                let mut got = [0u8; 4096];
                let _ = client.write_all(&packet(0, &hello));
                if client.read(&mut got).unwrap_or(0) > 0 {
                    let _ = client.write_all(&packet(2, &[0, 0, 0, 2, 0, 0, 0]));
                    let _ = client.read(&mut got);
                }
            }
        });
        Conn::administrator("127.0.0.1", port, "u", String::new())
    }

    fn marked_by(work: impl FnOnce()) -> bool {
        let rec = Arc::new(Recorder::default());
        let _tracking = track_scoped(rec.clone());
        work();
        rec.content_unreachable()
    }

    #[test_id(t2wot6z)]
    #[test]
    fn a_read_whose_connection_is_lost_mid_query_is_marked() {
        let conn = hangs_up(greeting());
        assert!(marked_by(|| assert!(conn.query("SELECT 1").is_err())));
    }

    #[test_id(tdwe2pu)]
    #[test]
    fn a_write_whose_connection_is_lost_mid_statement_is_marked() {
        let conn = hangs_up(greeting());
        assert!(marked_by(|| {
            let sent = conn.transaction(|tx| tx.send("UPDATE t SET a = 1").is_err());
            assert_eq!(sent, Ok(true));
        }));
    }

    #[test_id(tnea14v)]
    #[test]
    fn a_server_that_answers_in_a_protocol_not_understood_is_not_unreachable() {
        let conn = hangs_up(vec![9]);
        assert!(!marked_by(|| assert!(conn.query("SELECT 1").is_err())));
    }

    /// A store whose first query is held until released, behind a window already open.
    struct Held {
        reach: crate::reach::Reach,
        asked: std::sync::mpsc::Sender<()>,
        release: Mutex<std::sync::mpsc::Receiver<()>>,
    }

    impl crate::content_sql::Sql for Arc<Held> {
        fn rows(&self, _: &str) -> Result<Vec<Value>, crate::content_sql::Failure> {
            let _ = self.release.lock().unwrap().recv();
            Err(crate::content_sql::Failure::Store("gone".into()))
        }
        fn working(&self) -> Option<crate::reach::Working<'_>> {
            let working = self.reach.working();
            let _ = self.asked.send(());
            Some(working)
        }
    }

    #[test_id(tmpjzjy)]
    #[test]
    fn a_read_queued_behind_the_layout_check_of_an_unreachable_store_is_marked() {
        let (asked, was_asked) = std::sync::mpsc::channel();
        let (release, released) = std::sync::mpsc::channel();
        let store = Arc::new(Held {
            reach: Default::default(),
            asked,
            release: Mutex::new(released),
        });
        store.reach.lost();
        let reader = Arc::new(crate::content_sql::Reader::new(
            Box::new(store.clone()),
            "`d`".into(),
        ));
        let (first_rec, queued_rec) =
            (Arc::new(Recorder::default()), Arc::new(Recorder::default()));
        let ask = |rec: Arc<Recorder>| {
            let reader = reader.clone();
            std::thread::spawn(move || {
                let _tracking = track_scoped(rec);
                assert!(reader.layout().is_err());
            })
        };
        let limit = std::time::Duration::from_secs(30);
        let first = ask(first_rec);
        was_asked.recv_timeout(limit).unwrap();
        let queued = ask(queued_rec.clone());
        was_asked
            .recv_timeout(limit)
            .expect("the queued read says it is working before it waits");
        assert!(queued_rec.content_unreachable());
        release.send(()).unwrap();
        release.send(()).unwrap();
        first.join().unwrap();
        queued.join().unwrap();
    }

    /// A session long idle whose ping goes unanswered, its socket still up or not.
    struct Stale {
        socket_gone: bool,
    }

    impl Session for Stale {
        fn exec(&mut self, _: &str) -> Result<Vec<Vec<Value>>, ScriptFailure> {
            Ok(vec![])
        }
        fn limit(&mut self, _: Option<Instant>) -> bool {
            true
        }
        fn idle_too_long(&self) -> bool {
            true
        }
        fn ping(&mut self) -> bool {
            false
        }
        fn lost(&self) -> bool {
            self.socket_gone
        }
    }

    fn marked_after_a_failed_ping(socket_gone: bool) -> bool {
        let pool: Sessions<Stale> = Sessions::new(1);
        let open = || Ok(Stale { socket_gone });
        let _ = pool.with_session(open, |_| ((), true));
        marked_by(|| {
            let _ = pool.with_session(open, |_| ((), true));
        })
    }

    #[test_id(teymy1w)]
    #[test]
    fn a_ping_that_only_times_out_marks_nothing_and_one_that_finds_the_socket_gone_does() {
        assert!(!marked_after_a_failed_ping(false));
        assert!(marked_after_a_failed_ping(true));
    }

    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A session whose socket died before it was used, as one left from before a store restart.
    struct Dead {
        dead: bool,
        ran: Arc<AtomicUsize>,
    }

    impl Session for Dead {
        fn exec(&mut self, _: &str) -> Result<Vec<Vec<Value>>, ScriptFailure> {
            self.ran.fetch_add(1, Ordering::SeqCst);
            if self.dead {
                return Err(ScriptFailure::CannotTell(
                    "reading from server: unexpected end of file".into(),
                ));
            }
            Ok(vec![vec![Value::from(1)]])
        }
        fn limit(&mut self, _: Option<Instant>) -> bool {
            true
        }
        fn idle_too_long(&self) -> bool {
            false
        }
        fn ping(&mut self) -> bool {
            true
        }
        fn lost(&self) -> bool {
            self.dead
        }
    }

    fn after_a_restart(read: bool, script: &str) -> (bool, usize) {
        let pool: Sessions<Dead> = Sessions::new(2);
        let ran = Arc::new(AtomicUsize::new(0));
        let pooled = |dead| {
            let ran = ran.clone();
            move || {
                Ok(Dead {
                    dead,
                    ran: ran.clone(),
                })
            }
        };
        let _ = pool.with_session(pooled(true), |_| ((), true));
        let _abandon = read.then(abandon_reads_scoped);
        let out = pool.run(pooled(false), script);
        (out.is_ok(), ran.load(Ordering::SeqCst))
    }

    #[test_id(tl7yod9)]
    #[test]
    fn a_pooled_connect_records_its_real_time_in_the_log_and_the_push() {
        let d = testkit::TempDir::new("connect-time");
        let log = d.join("s.log");
        let _env = testkit::env(&[("SPIRA_SLOW_QUERY_LOG", Some(log.to_str().unwrap()))]);
        crate::slow::set_threshold_ms(1);
        let pool: Sessions<Stale> = Sessions::new(1);
        let slow_open = || {
            std::thread::sleep(Duration::from_millis(20)); // the connect that is slow
            Ok(Stale { socket_gone: false })
        };
        let _ = pool.with_session(slow_open, |_| ((), true));
        let line = std::fs::read_to_string(&log).unwrap();
        let f: Vec<&str> = line.trim_end().split('\t').collect();
        assert_eq!(f[4], "CONNECT");
        assert!(f[3].parse::<u64>().unwrap() >= 20, "{line}");
        let held = crate::slow::take_connect_series(std::time::SystemTime::now())
            .expect("the connect is held for the push");
        assert_eq!(held.name, crate::slow::CONNECT_SECONDS);
        assert!(held.value >= 0.02, "{held:?}");
    }

    #[test_id(tr3c8vd)]
    #[test]
    fn a_read_on_a_session_left_from_before_a_restart_is_asked_again_and_a_write_is_not() {
        let asked_again = (true, 2);
        assert_eq!(after_a_restart(true, "SELECT 1; SELECT 2"), asked_again);
        assert_eq!(
            after_a_restart(false, "select 1"),
            asked_again,
            "a writer's lone SELECT changed nothing"
        );
        for change in ["UPDATE t SET a = 1", "SELECT 1; DELETE FROM t"] {
            assert_eq!(
                after_a_restart(false, change),
                (false, 1),
                "{change}: it may have applied"
            );
        }
        let request = Arc::new(state_store::phases::Recorder::default());
        let _tracking = state_store::phases::track_scoped(request.clone());
        request.note_content_sent();
        after_a_restart(false, "select 1");
        request.note_content_refused();
        assert!(
            !request.refused_unsent(),
            "a change sent before the SELECT stays sent"
        );
    }
}
