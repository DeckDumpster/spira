//! The request record: the answers to writes that carried a request id, and the ids begun and
//! never answered. A request touches memory only. The memory file is handed to the service
//! manager's descriptor store, so the next process of the service finds the record there; the
//! stop writes it once to a file for a restart of the manager, which empties that store. launchd
//! has no such store, so on macOS the file has a name in the run directory instead.

use std::collections::HashMap;
use std::fs::File;
use std::io::Write;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use crate::callers::Answer;

/// What the stop writes into the run directory, and the next start takes back.
pub(crate) const AT_STOP_FILE: &str = "kept-answers-at-stop";

/// The record's file where no service manager holds it.
#[cfg(any(target_os = "macos", test))]
const RECORD_FILE: &str = "kept-answers";

/// The stored descriptor's name; it says nothing of what the record holds.
pub(crate) const STORE_NAME: &str = "spira-lc-requests";

/// Larger than this, the memory file is rewritten from the live entries at the next purge.
const COMPACT_ABOVE: u64 = 1 << 20;

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Kept {
    Begun,
    Answered(Answer),
}

#[derive(Clone)]
struct Entry {
    at_ms: u64,
    kept: Kept,
}

impl Entry {
    fn live(&self, now_ms: u64, ttl: Duration) -> bool {
        now_ms.saturating_sub(self.at_ms) < ttl.as_millis() as u64
    }
}

pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// The record's lines: one JSON object each, so an answer's own newlines stay inside it.
fn line(id: &str, e: Option<&Entry>, at_ms: u64) -> String {
    let v = match e {
        None => serde_json::json!({ "id": id, "at": at_ms, "k": "clear" }),
        Some(Entry {
            at_ms,
            kept: Kept::Begun,
        }) => {
            serde_json::json!({ "id": id, "at": at_ms, "k": "begun" })
        }
        Some(Entry {
            at_ms,
            kept: Kept::Answered(a),
        }) => serde_json::json!({
            "id": id, "at": at_ms, "k": "answer",
            "code": a.code, "stdout": a.stdout, "stderr": a.stderr,
            "revs": a.made.as_ref().map(|m| &m.revs), "seen": a.made.as_ref().map(|m| m.seen),
        }),
    };
    format!("{v}\n")
}

enum Parsed {
    Set(String, Entry),
    Clear(String),
}

fn parse(text: &str) -> Vec<Parsed> {
    text.lines()
        .filter_map(|l| {
            let v: serde_json::Value = serde_json::from_str(l).ok()?;
            let id = v["id"].as_str()?.to_string();
            let at_ms = v["at"].as_u64()?;
            let kept = match v["k"].as_str()? {
                "clear" => return Some(Parsed::Clear(id)),
                "begun" => Kept::Begun,
                "answer" => Kept::Answered(Answer {
                    code: v["code"].as_i64()? as i32,
                    stdout: v["stdout"].as_str()?.to_string(),
                    stderr: v["stderr"].as_str()?.to_string(),
                    made: v["seen"].as_u64().map(|seen| {
                        Box::new(state_store::asked::Made {
                            revs: v["revs"]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .filter_map(serde_json::Value::as_u64)
                                .collect(),
                            seen,
                        })
                    }),
                    ..Default::default()
                }),
                _ => return None,
            };
            Some(Parsed::Set(id, Entry { at_ms, kept }))
        })
        .collect()
}

/// An answer wins over a begun mark; of two answers, the later.
fn merge(into: &mut HashMap<String, Entry>, id: String, e: Entry) {
    let keep_old = match (into.get(&id), &e.kept) {
        (
            Some(Entry {
                kept: Kept::Answered(_),
                ..
            }),
            Kept::Begun,
        ) => true,
        (
            Some(Entry {
                kept: Kept::Answered(_),
                at_ms,
            }),
            Kept::Answered(_),
        ) => *at_ms >= e.at_ms,
        _ => false,
    };
    if !keep_old {
        into.insert(id, e);
    }
}

struct Inner {
    entries: HashMap<String, Entry>,
    /// Where the next line goes in the memory file.
    end: u64,
    purged: Instant,
}

pub(crate) struct Record {
    ttl: Duration,
    file: Option<File>,
    at_stop: Option<PathBuf>,
    inner: Mutex<Inner>,
}

impl Record {
    /// A record held in this process alone, written at stop to `at_stop`.
    pub(crate) fn in_process(ttl: Duration, at_stop: Option<PathBuf>) -> Record {
        Record::over(ttl, None, at_stop, HashMap::new(), 0)
    }

    /// A record held in `file`, a memory file whose earlier lines are replayed.
    pub(crate) fn in_file(
        ttl: Duration,
        file: File,
        at_stop: Option<PathBuf>,
    ) -> Result<Record, String> {
        let mut text = Vec::new();
        let mut at = 0u64;
        let mut chunk = vec![0u8; 1 << 16];
        loop {
            let n = file
                .read_at(&mut chunk, at)
                .map_err(|e| format!("cannot read the memory record: {e}"))?;
            if n == 0 {
                break;
            }
            text.extend_from_slice(&chunk[..n]);
            at += n as u64;
        }
        let mut entries = HashMap::new();
        for p in parse(&String::from_utf8_lossy(&text)) {
            match p {
                Parsed::Set(id, e) => {
                    entries.insert(id, e);
                }
                Parsed::Clear(id) => {
                    entries.remove(&id);
                }
            }
        }
        Ok(Record::over(ttl, Some(file), at_stop, entries, at))
    }

    fn over(
        ttl: Duration,
        file: Option<File>,
        at_stop: Option<PathBuf>,
        entries: HashMap<String, Entry>,
        end: u64,
    ) -> Record {
        Record {
            ttl,
            file,
            at_stop,
            inner: Mutex::new(Inner {
                entries,
                end,
                purged: Instant::now(),
            }),
        }
    }

    fn inner(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Takes in what a stop or an earlier version left, and keeps it in the memory file too.
    /// Returns how many live entries `text` held.
    pub(crate) fn take(&self, text: &str) -> usize {
        let now = now_ms();
        let mut inner = self.inner();
        let mut taken = 0;
        for p in parse(text) {
            if let Parsed::Set(id, e) = p {
                if e.live(now, self.ttl) {
                    taken += 1;
                    self.merged(&mut inner, id, e);
                }
            }
        }
        taken
    }

    pub(crate) fn take_entry(&self, id: String, kept: Kept, at_ms: u64) -> bool {
        let e = Entry { at_ms, kept };
        if !e.live(now_ms(), self.ttl) {
            return false;
        }
        let mut inner = self.inner();
        self.merged(&mut inner, id, e);
        true
    }

    /// Merges `e` in and appends it to the memory file when it changed what is held.
    fn merged(&self, inner: &mut Inner, id: String, e: Entry) {
        let before = inner.entries.get(&id).map(|o| (o.at_ms, o.kept.clone()));
        merge(&mut inner.entries, id.clone(), e);
        let now = &inner.entries[&id];
        if before != Some((now.at_ms, now.kept.clone())) {
            let text = line(&id, Some(now), now.at_ms);
            self.append(inner, &text);
        }
    }

    pub(crate) fn lookup(&self, id: &str) -> Option<Kept> {
        self.inner()
            .entries
            .get(id)
            .filter(|e| e.live(now_ms(), self.ttl))
            .map(|e| e.kept.clone())
    }

    /// Marks `id` as being applied, so a process that dies mid-write leaves a trace the next finds.
    pub(crate) fn begin(&self, id: &str) {
        self.set(
            id,
            Entry {
                at_ms: now_ms(),
                kept: Kept::Begun,
            },
        );
    }

    pub(crate) fn answer(&self, id: &str, ans: &Answer) {
        let kept = Kept::Answered(Answer {
            code: ans.code,
            stdout: ans.stdout.clone(),
            stderr: ans.stderr.clone(),
            ..Default::default()
        });
        self.set(
            id,
            Entry {
                at_ms: now_ms(),
                kept,
            },
        );
    }

    /// Forgets `id`, for a refusal that wrote nothing.
    pub(crate) fn clear(&self, id: &str) {
        let mut inner = self.inner();
        if inner.entries.remove(id).is_some() {
            self.append(&mut inner, &line(id, None, now_ms()));
        }
    }

    fn set(&self, id: &str, e: Entry) {
        let mut inner = self.inner();
        self.append(&mut inner, &line(id, Some(&e), e.at_ms));
        inner.entries.insert(id.to_string(), e);
        if inner.purged.elapsed() >= self.ttl {
            inner.purged = Instant::now();
            let (now, ttl) = (now_ms(), self.ttl);
            inner.entries.retain(|_, e| e.live(now, ttl));
            if inner.end > COMPACT_ABOVE {
                self.rewrite(&mut inner);
            }
        }
    }

    fn append(&self, inner: &mut Inner, text: &str) {
        let Some(file) = &self.file else { return };
        match file.write_all_at(text.as_bytes(), inner.end) {
            Ok(()) => inner.end += text.len() as u64,
            Err(e) => {
                eprintln!("spira-lc serve: the request record is not kept for a restart: {e}")
            }
        }
    }

    fn live_lines(&self, inner: &Inner) -> String {
        let (now, ttl) = (now_ms(), self.ttl);
        let mut ids: Vec<&String> = inner.entries.keys().collect();
        ids.sort();
        ids.into_iter()
            .filter(|id| inner.entries[*id].live(now, ttl))
            .map(|id| line(id, Some(&inner.entries[id]), inner.entries[id].at_ms))
            .collect()
    }

    fn rewrite(&self, inner: &mut Inner) {
        let Some(file) = &self.file else { return };
        let text = self.live_lines(inner);
        let done = file
            .write_all_at(text.as_bytes(), 0)
            .and_then(|()| file.set_len(text.len() as u64));
        match done {
            Ok(()) => inner.end = text.len() as u64,
            Err(e) => eprintln!("spira-lc serve: the request record is not rewritten: {e}"),
        }
    }

    /// Writes every live entry once to the file at stop, replacing it atomically. Returns how many.
    pub(crate) fn write_at_stop(&self) -> Result<usize, String> {
        let Some(path) = &self.at_stop else {
            return Ok(0);
        };
        let (text, n) = {
            let inner = self.inner();
            let text = self.live_lines(&inner);
            let n = text.lines().count();
            (text, n)
        };
        let tmp = path.with_extension("tmp");
        File::create(&tmp)
            .and_then(|mut f| f.write_all(text.as_bytes()).and_then(|()| f.sync_all()))
            .and_then(|()| std::fs::rename(&tmp, path))
            .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        Ok(n)
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.inner().entries.len()
    }
}

/// A fresh memory file, named for the descriptor store.
pub(crate) fn memory_file() -> Result<OwnedFd, String> {
    spira_provider_sdk::host::unnamed_file(c"spira-lc-requests")
        .map_err(|e| format!("cannot make the memory record: {e}"))
}

/// What the service manager's descriptor store gives and takes: the record's memory file left by
/// an earlier process, if any, and the way to hand a new one over.
pub(crate) type Deposit = Box<dyn Fn(&OwnedFd) -> Result<(), String> + Send + Sync>;

pub(crate) struct FdStore {
    pub stored: Option<OwnedFd>,
    pub deposit: Deposit,
}

impl FdStore {
    /// What this process's service manager, or on macOS the run directory, kept for it.
    pub(crate) fn of_service(run: Option<&Path>) -> Option<FdStore> {
        let given = Self::from_env();
        #[cfg(target_os = "macos")]
        let given = given.or_else(|| {
            Self::in_dir(run?)
                .map_err(|e| eprintln!("spira-lc serve: the record stays in this process: {e}"))
                .ok()
        });
        #[cfg(not(target_os = "macos"))]
        let _ = run;
        given
    }

    /// A store that is a file in `run`, which only its owner can read.
    #[cfg(any(target_os = "macos", test))]
    pub(crate) fn in_dir(run: &Path) -> Result<FdStore, String> {
        use std::os::unix::fs::OpenOptionsExt;
        let path = run.join(RECORD_FILE);
        let file = std::fs::create_dir_all(run)
            .and_then(|()| {
                std::fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .create(true)
                    .truncate(false)
                    .mode(0o600)
                    .open(&path)
            })
            .map_err(|e| format!("cannot open {}: {e}", path.display()))?;
        Ok(FdStore {
            stored: Some(file.into()),
            deposit: Box::new(|_| Ok(())),
        })
    }

    /// The store this process was started with: none unless `$FDSTORE` is set.
    fn from_env() -> Option<FdStore> {
        std::env::var_os("FDSTORE")?;
        let stored = stored_from_env(
            std::env::var("LISTEN_PID").ok().as_deref(),
            std::env::var("LISTEN_FDS").ok().as_deref(),
            std::env::var("LISTEN_FDNAMES").ok().as_deref(),
            std::process::id(),
        );
        let socket = std::env::var("NOTIFY_SOCKET").ok();
        Some(FdStore {
            stored,
            deposit: Box::new(move |fd| deposit(socket.as_deref(), fd)),
        })
    }
}

pub(super) fn stored_from_env(
    pid: Option<&str>,
    count: Option<&str>,
    names: Option<&str>,
    me: u32,
) -> Option<OwnedFd> {
    if pid?.parse::<u32>().ok()? != me {
        return None;
    }
    let count: usize = count?.parse().ok()?;
    let at = names?
        .split(':')
        .take(count)
        .position(|n| n == STORE_NAME)?;
    let fd = 3 + at as i32;
    // SAFETY: systemd passed this descriptor to this process alone, as LISTEN_PID says.
    let owned = unsafe { OwnedFd::from_raw_fd(fd) };
    // SAFETY: fcntl on an open descriptor; a child must not inherit it.
    unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
    Some(owned)
}

/// sd_notify `FDSTORE=1` with `fd` attached, to `$NOTIFY_SOCKET`.
pub(super) fn deposit(socket: Option<&str>, fd: &OwnedFd) -> Result<(), String> {
    let s = socket
        .filter(|s| !s.is_empty())
        .ok_or("NOTIFY_SOCKET is not set")?;
    let fail = |e: std::io::Error| format!("cannot hand the record to systemd at {s}: {e}");
    let sock = std::os::unix::net::UnixDatagram::unbound().map_err(fail)?;
    if s.len() >= std::mem::size_of_val(&sockaddr(s).0.sun_path) {
        return Err(format!("{s} is too long for a socket address"));
    }
    let (addr, len) = sockaddr(s);
    let message = format!("FDSTORE=1\nFDNAME={STORE_NAME}\n");
    let mut iov = libc::iovec {
        iov_base: message.as_ptr() as *mut libc::c_void,
        iov_len: message.len(),
    };
    // SAFETY: CMSG_SPACE only computes a size.
    let space = unsafe { libc::CMSG_SPACE(std::mem::size_of::<libc::c_int>() as u32) } as usize;
    let mut control = vec![0u8; space];
    // SAFETY: an all-zero msghdr is valid, and every pointer set below outlives the sendmsg.
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_name = &addr as *const _ as *mut libc::c_void;
    msg.msg_namelen = len;
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = control.as_mut_ptr().cast();
    msg.msg_controllen = space as _;
    // SAFETY: msg_control is space bytes, enough for one header and one descriptor.
    unsafe {
        let c = libc::CMSG_FIRSTHDR(&msg);
        (*c).cmsg_level = libc::SOL_SOCKET;
        (*c).cmsg_type = libc::SCM_RIGHTS;
        (*c).cmsg_len = libc::CMSG_LEN(std::mem::size_of::<libc::c_int>() as u32) as _;
        std::ptr::copy_nonoverlapping(
            &fd.as_raw_fd() as *const i32 as *const u8,
            libc::CMSG_DATA(c),
            std::mem::size_of::<libc::c_int>(),
        );
    }
    // SAFETY: msg is fully built above.
    let sent = unsafe { libc::sendmsg(sock.as_raw_fd(), &msg, libc::MSG_NOSIGNAL) };
    if sent < 0 {
        return Err(fail(std::io::Error::last_os_error()));
    }
    Ok(())
}

fn sockaddr(s: &str) -> (libc::sockaddr_un, libc::socklen_t) {
    // SAFETY: an all-zero sockaddr_un is valid.
    let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    addr.sun_family = libc::AF_UNIX as _;
    let bytes = s.as_bytes();
    let n = bytes.len().min(addr.sun_path.len() - 1);
    for (i, b) in bytes[..n].iter().enumerate() {
        addr.sun_path[i] = *b as _;
    }
    if bytes.first() == Some(&b'@') {
        addr.sun_path[0] = 0;
    }
    let len = std::mem::offset_of!(libc::sockaddr_un, sun_path) + n;
    (addr, len as libc::socklen_t)
}

/// What the start found, said in the start record.
#[derive(Debug, PartialEq)]
pub(crate) struct LedgerStart {
    pub kept: &'static str,
    pub at_stop: usize,
}

impl LedgerStart {
    pub(crate) fn line(&self) -> String {
        format!(
            "spira-lc serve: ledger.kept={} ledger.at_stop={}",
            self.kept, self.at_stop
        )
    }
}

/// Opens the record for a start: the descriptor store's, else this process's alone, then takes in
/// `kept-answers-at-stop` (removing it) and what an earlier version kept per request.
pub(crate) fn open(
    ttl: Duration,
    run: &Path,
    fdstore: Option<FdStore>,
) -> Result<(Record, LedgerStart), String> {
    let at_stop = run.join(AT_STOP_FILE);
    let (record, kept) = match fdstore {
        None => (Record::in_process(ttl, Some(at_stop.clone())), "process"),
        Some(store) => match in_store(ttl, &at_stop, store) {
            Ok(r) => (r, "fdstore"),
            Err(e) => {
                eprintln!("spira-lc serve: the record stays in this process: {e}");
                (Record::in_process(ttl, Some(at_stop.clone())), "process")
            }
        },
    };
    let mut taken = 0;
    if let Ok(text) = std::fs::read_to_string(&at_stop) {
        taken = record.take(&text);
    }
    if let Err(e) = std::fs::remove_file(&at_stop) {
        if e.kind() != std::io::ErrorKind::NotFound {
            eprintln!("spira-lc serve: cannot remove {}: {e}", at_stop.display());
        }
    }
    if let Err(e) = super::previous::import(run, &record) {
        eprintln!("spira-lc serve: the previous version's answers are not all kept: {e}");
    }
    Ok((
        record,
        LedgerStart {
            kept,
            at_stop: taken,
        },
    ))
}

fn in_store(ttl: Duration, at_stop: &Path, store: FdStore) -> Result<Record, String> {
    match store.stored {
        Some(fd) => Record::in_file(ttl, File::from(fd), Some(at_stop.to_path_buf())),
        None => {
            let fd = memory_file()?;
            let mine = fd.try_clone().map_err(|e| e.to_string())?;
            (store.deposit)(&fd)?;
            Record::in_file(ttl, File::from(mine), Some(at_stop.to_path_buf()))
        }
    }
}
