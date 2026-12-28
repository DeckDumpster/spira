//! The slice of the D-Bus wire protocol a systemd listener needs: EXTERNAL auth, method calls with
//! a marshalled body of any arity, and little-endian message decoding into [`Val`]. No dependency, so the
//! listener builds wherever the workspace does.

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::time::{Duration, Instant};

const MAX_MESSAGE: usize = 16 * 1024 * 1024;
pub const CALL_DEADLINE: Duration = Duration::from_secs(5);

/// A start's wait for the bus: when it began and when it ends.
#[derive(Clone, Copy)]
struct Start {
    began: Instant,
    until: Instant,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Val {
    U(u64),
    I(i64),
    B(bool),
    S(String),
    Arr(Vec<Val>),
    Struct(Vec<Val>),
    Var(Box<Val>),
}

impl Val {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Val::S(s) => Some(s),
            Val::Var(v) => v.as_str(),
            _ => None,
        }
    }

    pub fn as_u64(&self) -> Option<u64> {
        match self {
            Val::U(u) => Some(*u),
            Val::Var(v) => v.as_u64(),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Val::I(i) => Some(*i),
            Val::U(u) => i64::try_from(*u).ok(),
            Val::Var(v) => v.as_i64(),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Val::B(b) => Some(*b),
            Val::Var(v) => v.as_bool(),
            _ => None,
        }
    }

    /// A struct's fields; `None` for any other shape.
    pub fn fields(&self) -> Option<&[Val]> {
        match self {
            Val::Struct(f) => Some(f),
            Val::Var(v) => v.fields(),
            _ => None,
        }
    }

    pub fn as_bytes(&self) -> Option<Vec<u8>> {
        match self {
            Val::Arr(a) => a
                .iter()
                .map(|v| v.as_u64().and_then(|u| u8::try_from(u).ok()))
                .collect(),
            Val::Var(v) => v.as_bytes(),
            _ => None,
        }
    }

    /// An `a{sv}` as (name, value) pairs; empty for any other shape.
    pub fn dict(&self) -> Vec<(String, Val)> {
        match self {
            Val::Var(v) => v.dict(),
            Val::Arr(entries) => entries
                .iter()
                .filter_map(|e| match e {
                    Val::Struct(kv) if kv.len() == 2 => {
                        Some((kv[0].as_str()?.to_string(), kv[1].clone()))
                    }
                    _ => None,
                })
                .collect(),
            _ => Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Msg {
    pub kind: u8,
    pub serial: u32,
    pub reply_serial: Option<u32>,
    pub path: Option<String>,
    pub interface: Option<String>,
    pub member: Option<String>,
    pub error: Option<String>,
    pub body: Vec<Val>,
}

pub const METHOD_CALL: u8 = 1;
pub const METHOD_RETURN: u8 = 2;
pub const ERROR: u8 = 3;
pub const SIGNAL: u8 = 4;

fn align(buf: &mut Vec<u8>, n: usize) {
    while !buf.len().is_multiple_of(n) {
        buf.push(0);
    }
}

fn put_u32(buf: &mut Vec<u8>, v: u32) {
    align(buf, 4);
    buf.extend_from_slice(&v.to_le_bytes());
}

fn put_str(buf: &mut Vec<u8>, s: &str) {
    put_u32(buf, s.len() as u32);
    buf.extend_from_slice(s.as_bytes());
    buf.push(0);
}

fn put_field(buf: &mut Vec<u8>, code: u8, sig: &str, s: &str) {
    align(buf, 8);
    buf.push(code);
    buf.push(sig.len() as u8);
    buf.extend_from_slice(sig.as_bytes());
    buf.push(0);
    put_str(buf, s);
}

/// A METHOD_CALL, optionally carrying one string argument.
pub fn encode_call(
    serial: u32,
    dest: &str,
    path: &str,
    iface: &str,
    member: &str,
    arg: Option<&str>,
) -> Vec<u8> {
    let mut body = Vec::new();
    if let Some(a) = arg {
        put_str(&mut body, a);
    }
    encode_call_with(
        serial,
        dest,
        path,
        iface,
        member,
        if arg.is_some() { "s" } else { "" },
        &body,
    )
}

/// A METHOD_CALL whose body is already marshalled: `sig` is its D-Bus signature (empty for no
/// arguments) and `body` its little-endian bytes, aligned from offset 0.
pub fn encode_call_with(
    serial: u32,
    dest: &str,
    path: &str,
    iface: &str,
    member: &str,
    sig: &str,
    body: &[u8],
) -> Vec<u8> {
    let mut fields = Vec::new();
    put_field(&mut fields, 1, "o", path);
    put_field(&mut fields, 2, "s", iface);
    put_field(&mut fields, 3, "s", member);
    put_field(&mut fields, 6, "s", dest);
    if !sig.is_empty() {
        align(&mut fields, 8);
        fields.extend_from_slice(&[8, 1, b'g', 0, sig.len() as u8]);
        fields.extend_from_slice(sig.as_bytes());
        fields.push(0);
    }
    let mut m = vec![b'l', METHOD_CALL, 0, 1];
    m.extend_from_slice(&(body.len() as u32).to_le_bytes());
    m.extend_from_slice(&serial.to_le_bytes());
    m.extend_from_slice(&(fields.len() as u32).to_le_bytes());
    m.extend_from_slice(&fields);
    align(&mut m, 8);
    m.extend_from_slice(body);
    m
}

struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl Reader<'_> {
    fn take(&mut self, n: usize) -> Result<&[u8], String> {
        let end = self
            .pos
            .checked_add(n)
            .filter(|e| *e <= self.buf.len())
            .ok_or("message truncated")?;
        let s = &self.buf[self.pos..end];
        self.pos = end;
        Ok(s)
    }

    fn align(&mut self, n: usize) -> Result<(), String> {
        let to = self.pos.div_ceil(n) * n;
        self.take(to - self.pos).map(|_| ())
    }

    fn u32(&mut self) -> Result<u32, String> {
        self.align(4)?;
        Ok(u32::from_le_bytes(
            self.take(4)?.try_into().map_err(|_| "u32")?,
        ))
    }

    fn string(&mut self, long: bool) -> Result<String, String> {
        let n = if long {
            self.u32()? as usize
        } else {
            self.take(1)?[0] as usize
        };
        let s = String::from_utf8_lossy(self.take(n)?).into_owned();
        self.take(1)?;
        Ok(s)
    }
}

fn type_end(sig: &[u8], i: usize) -> Result<usize, String> {
    match sig.get(i).ok_or("signature truncated")? {
        b'a' => type_end(sig, i + 1),
        open @ (b'(' | b'{') => {
            let close = if *open == b'(' { b')' } else { b'}' };
            let mut j = i + 1;
            while sig.get(j).ok_or("signature truncated")? != &close {
                j = type_end(sig, j)?;
            }
            Ok(j + 1)
        }
        _ => Ok(i + 1),
    }
}

fn alignment(c: u8) -> usize {
    match c {
        b'y' | b'g' | b'v' => 1,
        b'n' | b'q' => 2,
        b'b' | b'i' | b'u' | b's' | b'o' | b'a' => 4,
        _ => 8,
    }
}

fn value(sig: &[u8], i: &mut usize, r: &mut Reader, depth: u32) -> Result<Val, String> {
    if depth > 16 {
        return Err("nesting too deep".into());
    }
    let c = *sig.get(*i).ok_or("signature truncated")?;
    let start = *i;
    *i += 1;
    r.align(alignment(c))?;
    Ok(match c {
        b'y' => Val::U(r.take(1)?[0] as u64),
        b'b' => Val::B(r.u32()? != 0),
        b'n' => Val::I(i16::from_le_bytes(r.take(2)?.try_into().map_err(|_| "i16")?) as i64),
        b'q' => Val::U(u16::from_le_bytes(r.take(2)?.try_into().map_err(|_| "u16")?) as u64),
        b'i' => Val::I(i32::from_le_bytes(r.take(4)?.try_into().map_err(|_| "i32")?) as i64),
        b'u' => Val::U(r.u32()? as u64),
        b'x' => Val::I(i64::from_le_bytes(
            r.take(8)?.try_into().map_err(|_| "i64")?,
        )),
        b't' => Val::U(u64::from_le_bytes(
            r.take(8)?.try_into().map_err(|_| "u64")?,
        )),
        b'd' => Val::U(u64::from_le_bytes(
            r.take(8)?.try_into().map_err(|_| "f64")?,
        )),
        b's' | b'o' => Val::S(r.string(true)?),
        b'g' => Val::S(r.string(false)?),
        b'v' => {
            let inner = r.string(false)?;
            let mut j = 0;
            Val::Var(Box::new(value(inner.as_bytes(), &mut j, r, depth + 1)?))
        }
        b'a' => {
            let n = r.u32()? as usize;
            let elem = *i;
            *i = type_end(sig, elem)?;
            r.align(alignment(*sig.get(elem).ok_or("signature truncated")?))?;
            let end = r
                .pos
                .checked_add(n)
                .filter(|e| *e <= r.buf.len())
                .ok_or("array truncated")?;
            let mut out = Vec::new();
            while r.pos < end {
                let mut j = elem;
                out.push(value(sig, &mut j, r, depth + 1)?);
            }
            Val::Arr(out)
        }
        b'(' | b'{' => {
            let close = if c == b'(' { b')' } else { b'}' };
            let mut out = Vec::new();
            while sig.get(*i).ok_or("signature truncated")? != &close {
                out.push(value(sig, i, r, depth + 1)?);
            }
            *i += 1;
            debug_assert!(*i > start);
            Val::Struct(out)
        }
        other => return Err(format!("unsupported type {:?}", other as char)),
    })
}

/// Total length of the message starting at `buf[0]`, once its fixed header has arrived.
pub fn message_len(buf: &[u8]) -> Result<Option<usize>, String> {
    if buf.len() < 16 {
        return Ok(None);
    }
    if buf[0] != b'l' {
        return Err("big-endian peer".into());
    }
    let body = u32::from_le_bytes(buf[4..8].try_into().map_err(|_| "len")?) as usize;
    let fields = u32::from_le_bytes(buf[12..16].try_into().map_err(|_| "len")?) as usize;
    let total = (16 + fields).div_ceil(8) * 8 + body;
    if total > MAX_MESSAGE {
        return Err(format!("message of {total} bytes refused"));
    }
    Ok(Some(total))
}

pub fn decode(buf: &[u8]) -> Result<Msg, String> {
    if message_len(buf)?.is_none_or(|t| buf.len() < t) {
        return Err("message truncated".into());
    }
    let body_len = u32::from_le_bytes(buf[4..8].try_into().map_err(|_| "len")?) as usize;
    let fields_len = u32::from_le_bytes(buf[12..16].try_into().map_err(|_| "len")?) as usize;
    let mut m = Msg {
        kind: buf[1],
        serial: u32::from_le_bytes(buf[8..12].try_into().map_err(|_| "serial")?),
        reply_serial: None,
        path: None,
        interface: None,
        member: None,
        error: None,
        body: Vec::new(),
    };
    let mut sig = String::new();
    let mut r = Reader {
        buf: &buf[..16 + fields_len],
        pos: 16,
    };
    while r.pos < 16 + fields_len {
        r.align(8)?;
        if r.pos >= 16 + fields_len {
            break;
        }
        let code = r.take(1)?[0];
        let vsig = r.string(false)?;
        match (code, vsig.as_str()) {
            (1, "o") => m.path = Some(r.string(true)?),
            (2, "s") => m.interface = Some(r.string(true)?),
            (3, "s") => m.member = Some(r.string(true)?),
            (4, "s") => m.error = Some(r.string(true)?),
            (5, "u") => m.reply_serial = Some(r.u32()?),
            (8, "g") => sig = r.string(false)?,
            (_, "s" | "o") => {
                r.string(true)?;
            }
            (_, "g") => {
                r.string(false)?;
            }
            (_, "u") => {
                r.u32()?;
            }
            (_, other) => return Err(format!("header field {code} of type {other:?}")),
        }
    }
    let start = (16 + fields_len).div_ceil(8) * 8;
    let mut br = Reader {
        buf: &buf[start..start + body_len],
        pos: 0,
    };
    let mut i = 0;
    while i < sig.len() {
        m.body.push(value(sig.as_bytes(), &mut i, &mut br, 0)?);
    }
    Ok(m)
}

pub struct Conn {
    sock: UnixStream,
    buf: Vec<u8>,
    serial: u32,
    pending: VecDeque<Msg>,
    on_pending: Option<Arc<dyn Fn() + Send + Sync>>,
    call_deadline: Duration,
    start: Option<Start>,
    until: Option<Instant>,
}

/// `x.service` -> `/org/freedesktop/systemd1/unit/x_2eservice`: systemd's object path for a unit,
/// every byte outside `[A-Za-z0-9]` written as `_xx`, the inverse of `watch::unit_name`.
pub fn unit_object_path(name: &str) -> String {
    let mut p = String::from("/org/freedesktop/systemd1/unit/");
    for b in name.bytes() {
        if b.is_ascii_alphanumeric() {
            p.push(b as char);
        } else {
            p.push_str(&format!("_{b:02x}"));
        }
    }
    p
}

pub fn bus_path() -> Result<String, String> {
    if let Ok(a) = std::env::var("DBUS_SESSION_BUS_ADDRESS") {
        if let Some(p) = a.strip_prefix("unix:path=") {
            return Ok(p.split(',').next().unwrap_or(p).to_string());
        }
    }
    let rt = std::env::var("XDG_RUNTIME_DIR")
        .map_err(|_| "neither DBUS_SESSION_BUS_ADDRESS nor XDG_RUNTIME_DIR is set".to_string())?;
    Ok(format!("{rt}/bus"))
}

fn uid() -> Result<u32, String> {
    let status = format!("{}/status", system_paths::PROC_SELF);
    let s = std::fs::read_to_string(&status).map_err(|e| format!("{status}: {e}"))?;
    s.lines()
        .find_map(|l| l.strip_prefix("Uid:"))
        .and_then(|l| l.split_whitespace().next())
        .and_then(|u| u.parse().ok())
        .ok_or_else(|| "no Uid in /proc/self/status".to_string())
}

/// A SIGNAL carrying a marshalled body (see [`encode_call_with`]).
pub fn encode_signal(
    serial: u32,
    path: &str,
    iface: &str,
    member: &str,
    sig: &str,
    body: &[u8],
) -> Vec<u8> {
    let mut fields = Vec::new();
    put_field(&mut fields, 1, "o", path);
    put_field(&mut fields, 2, "s", iface);
    put_field(&mut fields, 3, "s", member);
    if !sig.is_empty() {
        align(&mut fields, 8);
        fields.extend_from_slice(&[8, 1, b'g', 0, sig.len() as u8]);
        fields.extend_from_slice(sig.as_bytes());
        fields.push(0);
    }
    let mut m = vec![b'l', SIGNAL, 0, 1];
    m.extend_from_slice(&(body.len() as u32).to_le_bytes());
    m.extend_from_slice(&serial.to_le_bytes());
    m.extend_from_slice(&(fields.len() as u32).to_le_bytes());
    m.extend_from_slice(&fields);
    align(&mut m, 8);
    m.extend_from_slice(body);
    m
}

/// A METHOD_RETURN with no body, answering the call numbered `reply_serial`.
pub fn encode_empty_return(serial: u32, reply_serial: u32) -> Vec<u8> {
    let mut fields = Vec::new();
    fields.extend_from_slice(&[5, 1, b'u', 0]);
    fields.extend_from_slice(&reply_serial.to_le_bytes());
    let mut m = vec![b'l', METHOD_RETURN, 0, 1];
    m.extend_from_slice(&0u32.to_le_bytes());
    m.extend_from_slice(&serial.to_le_bytes());
    m.extend_from_slice(&(fields.len() as u32).to_le_bytes());
    m.extend_from_slice(&fields);
    align(&mut m, 8);
    m
}

impl Conn {
    /// A connection over a socket already past authentication.
    pub fn over(sock: UnixStream) -> Conn {
        Conn {
            sock,
            buf: Vec::new(),
            serial: 0,
            pending: VecDeque::new(),
            on_pending: None,
            call_deadline: CALL_DEADLINE,
            start: None,
            until: None,
        }
    }

    /// Every call until the next `bound` also ends `within` this one, so several calls share one
    /// deadline.
    pub fn bound(&mut self, within: Option<Duration>) {
        self.until = within.map(|d| Instant::now() + d);
    }

    /// Leaves the start's wait: every call after this keeps the call deadline.
    pub fn end_start(&mut self) {
        self.start = None;
        let _ = self.sock.set_write_timeout(Some(self.call_deadline));
    }

    fn waited(&self, step: &str) -> String {
        let secs = self.start.map_or(0.0, |s| s.began.elapsed().as_secs_f64());
        format!("waited {secs:.1} s for the user manager's bus in {step}")
    }

    /// A duplicate of the socket's descriptor, readable exactly when the socket is: for waiting on
    /// the bus, never for reading it.
    pub fn try_clone_fd(&self) -> Result<OwnedFd, String> {
        self.sock
            .try_clone()
            .map(OwnedFd::from)
            .map_err(|e| format!("bus fd: {e}"))
    }

    /// `f` is called each time a call queues a signal it read while waiting for its reply, and
    /// when it returns with a whole message still buffered: the fd no longer announces those.
    pub fn on_pending(&mut self, f: Arc<dyn Fn() + Send + Sync>) {
        self.on_pending = Some(f);
    }

    fn announce(&self) {
        if let Some(f) = &self.on_pending {
            f();
        }
    }

    fn buffered_message(&self) -> bool {
        matches!(message_len(&self.buf), Ok(Some(total)) if self.buf.len() >= total)
    }

    pub fn connect(path: &str) -> Result<Conn, String> {
        Self::connect_with(path, CALL_DEADLINE, None)
    }

    /// [`connect`](Self::connect) with every answer waited for up to `call_deadline`.
    pub fn connect_waiting(path: &str, call_deadline: Duration) -> Result<Conn, String> {
        Self::connect_with(path, call_deadline, None)
    }

    /// A connection at start: authentication, `Hello` and every call until [`end_start`](Self::end_start)
    /// wait for the bus's answer up to `budget`, and a call after that waits `call_deadline`.
    pub fn connect_for_start(
        path: &str,
        call_deadline: Duration,
        budget: Duration,
    ) -> Result<Conn, String> {
        Self::connect_with(path, call_deadline, Some(budget))
    }

    fn connect_with(
        path: &str,
        call_deadline: Duration,
        budget: Option<Duration>,
    ) -> Result<Conn, String> {
        let start = budget.map(|b| {
            let began = Instant::now();
            Start {
                began,
                until: began + b,
            }
        });
        let mut sock = UnixStream::connect(path).map_err(|e| format!("{path}: {e}"))?;
        let wait = budget.unwrap_or(call_deadline);
        sock.set_read_timeout(Some(wait))
            .map_err(|e| e.to_string())?;
        sock.set_write_timeout(Some(wait))
            .map_err(|e| e.to_string())?;
        let hex: String = uid()?
            .to_string()
            .bytes()
            .map(|b| format!("{b:02x}"))
            .collect();
        sock.write_all(format!("\0AUTH EXTERNAL {hex}\r\n").as_bytes())
            .map_err(|e| e.to_string())?;
        let mut line = Vec::new();
        let mut b = [0u8; 1];
        while !line.ends_with(b"\r\n") {
            if let Err(e) = sock.read_exact(&mut b) {
                let silent = matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                );
                return Err(match start {
                    Some(s) if silent => {
                        Conn::over(sock).with_start(call_deadline, s).waited("auth")
                    }
                    None if silent => {
                        format!("auth: no reply within {}s", call_deadline.as_secs())
                    }
                    _ => format!("auth: {e}"),
                });
            }
            line.push(b[0]);
            if line.len() > 512 {
                return Err("auth reply too long".into());
            }
        }
        if !line.starts_with(b"OK") {
            return Err(format!(
                "auth refused: {}",
                String::from_utf8_lossy(&line).trim()
            ));
        }
        sock.write_all(b"BEGIN\r\n").map_err(|e| e.to_string())?;
        let mut c = Conn::over(sock);
        c.call_deadline = call_deadline;
        c.start = start;
        c.call(
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "Hello",
            None,
        )?;
        Ok(c)
    }

    fn with_start(mut self, call_deadline: Duration, start: Start) -> Conn {
        self.call_deadline = call_deadline;
        self.start = Some(start);
        self
    }

    pub fn call(
        &mut self,
        dest: &str,
        path: &str,
        iface: &str,
        member: &str,
        arg: Option<&str>,
    ) -> Result<Vec<Val>, String> {
        let mut body = Vec::new();
        if let Some(a) = arg {
            put_str(&mut body, a);
        }
        self.call_body(
            dest,
            path,
            iface,
            member,
            if arg.is_some() { "s" } else { "" },
            &body,
        )
    }

    /// A call of any arity: `sig` and `body` are the marshalled arguments (see [`encode_call_with`]).
    /// The signature is refused before anything is sent when it is longer than D-Bus allows.
    pub fn call_body(
        &mut self,
        dest: &str,
        path: &str,
        iface: &str,
        member: &str,
        sig: &str,
        body: &[u8],
    ) -> Result<Vec<Val>, String> {
        if sig.len() > 255 {
            return Err(format!(
                "{member}: a signature of {} bytes is over D-Bus's 255",
                sig.len()
            ));
        }
        self.serial += 1;
        let serial = self.serial;
        if let Some(until) = self.until {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(self.no_reply(member));
            }
            self.sock
                .set_write_timeout(Some(left))
                .map_err(|e| format!("{member}: {e}"))?;
        }
        let sent = self.sock.write_all(&encode_call_with(
            serial, dest, path, iface, member, sig, body,
        ));
        if self.until.is_some() {
            self.sock
                .set_write_timeout(Some(self.call_deadline))
                .map_err(|e| format!("{member}: {e}"))?;
        }
        sent.map_err(|e| format!("{member}: {e}"))?;
        let reply = self.await_reply(member, serial);
        if self.buffered_message() {
            self.announce();
        }
        reply
    }

    fn no_reply(&self, member: &str) -> String {
        format!(
            "{member}: no reply within {}s",
            self.call_deadline.as_secs()
        )
    }

    fn await_reply(&mut self, member: &str, serial: u32) -> Result<Vec<Val>, String> {
        let deadline = self.start.map_or_else(
            || {
                let own = Instant::now() + self.call_deadline;
                self.until.map_or(own, |u| own.min(u))
            },
            |s| s.until,
        );
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let Some(m) = self.read_msg(left)? else {
                return Err(match self.start {
                    Some(_) => self.waited(member),
                    None => self.no_reply(member),
                });
            };
            match (m.kind, m.reply_serial) {
                (METHOD_RETURN, Some(s)) if s == serial => return Ok(m.body),
                (ERROR, Some(s)) if s == serial => {
                    return Err(format!("{member}: {}", m.error.unwrap_or_default()))
                }
                (SIGNAL, _) => {
                    self.pending.push_back(m);
                    self.announce();
                    // A stream of signals must not carry a shared deadline past its end.
                    if self.until.is_some_and(|u| Instant::now() >= u) {
                        return Err(self.no_reply(member));
                    }
                }
                _ => {}
            }
        }
    }

    /// Puts a signal back, so the next [`next_signal`](Self::next_signal) answers it again.
    pub fn unread(&mut self, m: Msg) {
        self.pending.push_front(m);
    }

    /// The next signal, waiting up to `timeout`; `None` when it passes with none.
    pub fn next_signal(&mut self, timeout: Duration) -> Result<Option<Msg>, String> {
        if let Some(m) = self.pending.pop_front() {
            return Ok(Some(m));
        }
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.read_msg(left)? {
                Some(m) if m.kind == SIGNAL => return Ok(Some(m)),
                Some(_) => continue,
                None => return Ok(None),
            }
        }
    }

    fn read_msg(&mut self, timeout: Duration) -> Result<Option<Msg>, String> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(total) = message_len(&self.buf)? {
                if self.buf.len() >= total {
                    let raw: Vec<u8> = self.buf.drain(..total).collect();
                    return decode(&raw).map(Some);
                }
            }
            let left = deadline.saturating_duration_since(Instant::now());
            let mut chunk = [0u8; 8192];
            let read = if left.is_zero() {
                self.sock.set_nonblocking(true).map_err(|e| e.to_string())?;
                let r = self.sock.read(&mut chunk);
                self.sock
                    .set_nonblocking(false)
                    .map_err(|e| e.to_string())?;
                r
            } else {
                self.sock
                    .set_read_timeout(Some(left))
                    .map_err(|e| e.to_string())?;
                self.sock.read(&mut chunk)
            };
            match read {
                Ok(0) => return Err("bus closed the connection".into()),
                Ok(n) => self.buf.extend_from_slice(&chunk[..n]),
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    return Ok(None)
                }
                Err(e) => return Err(format!("bus read: {e}")),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signal(path: &str, body_sig: &str, body: &[u8]) -> Vec<u8> {
        let mut fields = Vec::new();
        put_field(&mut fields, 1, "o", path);
        put_field(&mut fields, 2, "s", "org.freedesktop.DBus.Properties");
        put_field(&mut fields, 3, "s", "PropertiesChanged");
        align(&mut fields, 8);
        fields.extend_from_slice(&[8, 1, b'g', 0, body_sig.len() as u8]);
        fields.extend_from_slice(body_sig.as_bytes());
        fields.push(0);
        let mut m = vec![b'l', SIGNAL, 0, 1];
        m.extend_from_slice(&(body.len() as u32).to_le_bytes());
        m.extend_from_slice(&7u32.to_le_bytes());
        m.extend_from_slice(&(fields.len() as u32).to_le_bytes());
        m.extend_from_slice(&fields);
        align(&mut m, 8);
        m.extend_from_slice(body);
        m
    }

    #[test_id(tgxboom)]
    #[test]
    fn a_properties_changed_signal_decodes_to_its_interface_and_changed_dict() {
        let mut b = Vec::new();
        put_str(&mut b, "org.freedesktop.systemd1.Unit");
        let mut dict = Vec::new();
        align(&mut dict, 8);
        put_str(&mut dict, "ActiveState");
        dict.extend_from_slice(&[1, b's', 0]);
        put_str(&mut dict, "failed");
        align(&mut dict, 8);
        put_str(&mut dict, "InvocationID");
        dict.extend_from_slice(&[2, b'a', b'y', 0]);
        put_u32(&mut dict, 2);
        dict.extend_from_slice(&[0xab, 0xcd]);
        align(&mut b, 4);
        put_u32(&mut b, dict.len() as u32);
        align(&mut b, 8);
        b.extend_from_slice(&dict);
        put_u32(&mut b, 0);
        let raw = signal("/org/freedesktop/systemd1/unit/x_2eservice", "sa{sv}as", &b);
        assert_eq!(message_len(&raw).unwrap(), Some(raw.len()));
        let m = decode(&raw).unwrap();
        assert_eq!(
            (m.path.as_deref(), m.member.as_deref()),
            (
                Some("/org/freedesktop/systemd1/unit/x_2eservice"),
                Some("PropertiesChanged")
            )
        );
        assert_eq!(m.body[0].as_str(), Some("org.freedesktop.systemd1.Unit"));
        let d = m.body[1].dict();
        assert_eq!(d[0].0, "ActiveState");
        assert_eq!(d[0].1.as_str(), Some("failed"));
        assert_eq!(d[1].1.as_bytes(), Some(vec![0xab, 0xcd]));
    }

    #[test_id(tw4r8nc)]
    #[test]
    fn a_bus_that_never_answers_authentication_is_reported_as_no_reply() {
        let dir = testkit::TempDir::new("silent-bus");
        let path = dir.path().join("bus");
        let _listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let wait = Duration::from_millis(100);
        let e = Conn::connect_waiting(&path.display().to_string(), wait)
            .err()
            .expect("nothing answered");
        assert!(e.starts_with("auth: no reply within"), "{e}");
    }

    #[test_id(th4rhzb)]
    #[test]
    fn a_truncated_message_is_an_error_not_a_panic() {
        let mut b = Vec::new();
        put_str(&mut b, "org.freedesktop.systemd1.Unit");
        let raw = signal("/p", "sa{sv}as", &b); // not a path: a D-Bus object path
        assert!(decode(&raw).is_err());
        assert!(decode(&raw[..raw.len() - 3]).is_err());
        assert!(decode(&raw[..10]).is_err());
    }

    #[test_id(t7qneo1)]
    #[test]
    fn a_call_encodes_a_header_of_the_declared_length() {
        let raw = encode_call(
            3,
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "AddMatch",
            Some("type='signal'"),
        );
        assert_eq!(message_len(&raw).unwrap(), Some(raw.len()));
        let m = decode(&raw).unwrap();
        assert_eq!(
            (m.kind, m.serial, m.member.as_deref()),
            (METHOD_CALL, 3, Some("AddMatch"))
        );
        assert_eq!(m.body[0].as_str(), Some("type='signal'"));
    }

    #[test_id(tkkqs4n)]
    #[test]
    fn a_one_string_call_is_the_general_encoder_with_signature_s() {
        let mut body = Vec::new();
        put_str(&mut body, "x");
        assert_eq!(
            encode_call(4, "d", "/p", "i", "M", Some("x")),
            encode_call_with(4, "d", "/p", "i", "M", "s", &body)
        ); // not a path: a D-Bus object path
        assert_eq!(
            encode_call(4, "d", "/p", "i", "M", None),
            encode_call_with(4, "d", "/p", "i", "M", "", &[])
        ); // not a path: a D-Bus object path
    }

    #[test_id(t44p8bk)]
    #[test]
    fn a_marshalled_body_of_several_arguments_decodes_under_its_signature() {
        let mut body = Vec::new();
        put_str(&mut body, "a.service");
        put_str(&mut body, "fail");
        put_u32(&mut body, 7);
        let raw = encode_call_with(
            5,
            "org.freedesktop.systemd1",
            "/org/freedesktop/systemd1",
            "org.freedesktop.systemd1.Manager",
            "M",
            "ssu",
            &body,
        );
        assert_eq!(message_len(&raw).unwrap(), Some(raw.len()));
        let m = decode(&raw).unwrap();
        assert_eq!(
            m.body,
            vec![Val::S("a.service".into()), Val::S("fail".into()), Val::U(7)]
        );
    }

    #[test_id(tbi9th8)]
    #[test]
    fn a_unit_name_escapes_to_its_object_path_and_back() {
        for name in [
            "x.service",
            "spira-run-land_2dpass-r7.service",
            "a@b:c.timer",
            "unit\u{e9}.scope",
        ] {
            let p = unit_object_path(name);
            assert!(p.starts_with("/org/freedesktop/systemd1/unit/"), "{p}");
            assert!(
                p["/org/freedesktop/systemd1/unit/".len()..]
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_'),
                "{p}"
            );
            assert_eq!(crate::watch::unit_name(&p).as_deref(), Some(name));
        }
        assert_eq!(
            unit_object_path("x.service"),
            "/org/freedesktop/systemd1/unit/x_2eservice"
        );
        assert_eq!(
            unit_object_path("job-x.service"),
            "/org/freedesktop/systemd1/unit/job_2dx_2eservice"
        );
    }

    #[test_id(t9trfpt)]
    #[test]
    fn booleans_and_struct_fields_read_through_a_variant() {
        assert_eq!(Val::Var(Box::new(Val::B(true))).as_bool(), Some(true));
        assert_eq!(Val::B(false).as_bool(), Some(false));
        assert_eq!(Val::S("true".into()).as_bool(), None);
        let s = Val::Struct(vec![Val::S("a".into()), Val::U(1)]);
        assert_eq!(s.fields().map(<[Val]>::len), Some(2));
        assert_eq!(Val::Var(Box::new(s.clone())).fields(), s.fields());
        assert_eq!(Val::U(1).fields(), None);
    }

    /// A connected pair already past auth: `call_body` writes one call and reads its reply.
    #[test_id(tq983m6)]
    #[test]
    fn call_body_sends_the_body_and_returns_the_matching_reply() {
        let (a, mut b) = UnixStream::pair().unwrap();
        let mut c = Conn::over(a);
        let peer = std::thread::spawn(move || {
            let mut head = [0u8; 16];
            b.read_exact(&mut head).unwrap();
            let total = message_len(&head).unwrap().unwrap();
            let mut rest = vec![0u8; total - 16];
            b.read_exact(&mut rest).unwrap();
            let m = decode(&[head.to_vec(), rest].concat()).unwrap();
            let mut reply_body = Vec::new();
            put_str(&mut reply_body, "/job/1"); // not a path: a D-Bus object path
            let mut fields = Vec::new();
            align(&mut fields, 8);
            fields.extend_from_slice(&[5, 1, b'u', 0]);
            fields.extend_from_slice(&m.serial.to_le_bytes());
            align(&mut fields, 8);
            fields.extend_from_slice(&[8, 1, b'g', 0, 1, b'o', 0]);
            let mut r = vec![b'l', METHOD_RETURN, 0, 1];
            r.extend_from_slice(&(reply_body.len() as u32).to_le_bytes());
            r.extend_from_slice(&9u32.to_le_bytes());
            r.extend_from_slice(&(fields.len() as u32).to_le_bytes());
            r.extend_from_slice(&fields);
            align(&mut r, 8);
            r.extend_from_slice(&reply_body);
            b.write_all(&r).unwrap();
            m
        });
        let mut body = Vec::new();
        put_str(&mut body, "a");
        put_str(&mut body, "b");
        assert_eq!(
            c.call_body("d", "/p", "i", "Two", "ss", &body).unwrap(),
            vec![Val::S("/job/1".into())]
        ); // not a path: a D-Bus object path
        let sent = peer.join().unwrap();
        assert_eq!(
            (sent.member.as_deref(), sent.body.clone()),
            (Some("Two"), vec![Val::S("a".into()), Val::S("b".into())])
        );
        assert!(
            c.call_body("d", "/p", "i", "Long", &"s".repeat(256), &[])
                .unwrap_err()
                .contains("255"),
            "refused before anything is sent"
        ); // not a path: a D-Bus object path
    }

    #[test_id(tnkrj8n)]
    #[test]
    fn a_call_past_the_shared_bound_is_refused_without_waiting_for_the_bus() {
        let (mine, _peer) = UnixStream::pair().unwrap();
        let mut c = Conn::over(mine);
        c.bound(Some(Duration::ZERO));
        assert_eq!(
            c.call("d", "/p", "i", "GetAll", None), // not a path: a D-Bus object path
            Err("GetAll: no reply within 5s".into())
        );
    }

    #[test_id(tx25phb)]
    #[test]
    fn a_bounded_call_waits_for_its_reply_no_longer_than_the_shared_bound() {
        let (mine, mut peer) = UnixStream::pair().unwrap();
        peer.write_all(&encode_empty_return(1, 1)).unwrap();
        let mut c = Conn::over(mine);
        c.call_deadline = Duration::from_secs(3600);
        c.bound(Some(Duration::from_secs(60)));
        c.call("d", "/p", "i", "GetAll", None).unwrap(); // not a path: a D-Bus object path
        let waits = c.sock.read_timeout().unwrap().unwrap();
        assert!(waits <= Duration::from_secs(60), "{waits:?}");
    }

    #[test_id(tqju3t2)]
    #[test]
    fn a_signal_read_past_the_shared_bound_ends_the_wait_with_the_reply_still_queued() {
        let (mine, mut peer) = UnixStream::pair().unwrap();
        peer.write_all(&signal("/p", "", &[])).unwrap(); // not a path: a D-Bus object path
        peer.write_all(&encode_empty_return(2, 1)).unwrap();
        let mut c = Conn::over(mine);
        c.bound(Some(Duration::ZERO));
        assert_eq!(
            c.await_reply("GetAll", 1),
            Err("GetAll: no reply within 5s".into())
        );
    }

    #[test_id(tlc5235)]
    #[test]
    fn a_signal_already_on_the_socket_is_returned_by_a_zero_wait() {
        let (a, mut b) = UnixStream::pair().unwrap();
        let mut c = Conn::over(a);
        assert!(
            c.next_signal(Duration::ZERO).unwrap().is_none(),
            "an empty socket is none, not a wait"
        );
        b.write_all(&encode_signal(
            7,
            "/org/freedesktop/systemd1",
            "org.freedesktop.systemd1.Manager",
            "JobRemoved",
            "",
            &[],
        ))
        .unwrap();
        let m = c
            .next_signal(Duration::ZERO)
            .unwrap()
            .expect("the signal the socket holds");
        assert_eq!(m.member.as_deref(), Some("JobRemoved"));
        assert!(c.next_signal(Duration::ZERO).unwrap().is_none());
        b.write_all(&[1]).unwrap();
        assert!(
            c.next_signal(Duration::ZERO).unwrap().is_none(),
            "half a message is not one"
        );
        let probe = c.try_clone_fd().map(UnixStream::from).unwrap();
        assert_eq!(
            probe.read_timeout().unwrap(),
            c.sock.read_timeout().unwrap(),
            "one description, so the zero wait restored blocking mode"
        );
    }

    #[test_id(tzkj9lu)]
    #[test]
    fn a_signal_trailing_a_reply_in_one_read_is_announced_and_kept() {
        let (a, mut b) = UnixStream::pair().unwrap();
        let mut c = Conn::over(a);
        let (announced, heard) = std::sync::mpsc::channel();
        c.on_pending(Arc::new(move || announced.send(()).unwrap()));
        let peer = std::thread::spawn(move || {
            let mut head = [0u8; 16];
            b.read_exact(&mut head).unwrap();
            let total = message_len(&head).unwrap().unwrap();
            b.read_exact(&mut vec![0u8; total - 16]).unwrap();
            let mut out = encode_empty_return(9, 1);
            out.extend(encode_signal(8, "/p", "i", "Tail", "", &[])); // not a path: a D-Bus object path
            b.write_all(&out).unwrap();
        });
        c.call_body("d", "/p", "i", "M", "", &[]).unwrap(); // not a path: a D-Bus object path
        peer.join().unwrap();
        assert!(
            heard.try_recv().is_ok(),
            "the socket no longer announces the trailing signal, so the call must"
        );
        assert_eq!(
            c.next_signal(Duration::ZERO)
                .unwrap()
                .and_then(|m| m.member)
                .as_deref(),
            Some("Tail")
        );
    }
}
