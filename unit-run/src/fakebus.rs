//! A scripted systemd peer on a socket pair, for tests that drive the listener through the wire.

use crate::dbus::{decode, message_len, unit_object_path, Val, ERROR, METHOD_RETURN};
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex};

pub const P: &str = "/org/freedesktop/systemd1/unit/job_2dx_2eservice";
pub const UNIT_IFACE: &str = "org.freedesktop.systemd1.Unit";

/// What the peer answers: the state `ListUnits` reports for the unit (`None`: the manager has
/// dropped it) and whether its properties say it has ended.
#[derive(Default)]
pub struct Bus {
    pub listed: Option<&'static str>,
    pub props_ended: bool,
    pub started_us: u64,
    pub ended_us: u64,
    /// Further units `ListUnits` reports, with no properties to read.
    pub others: Vec<&'static str>,
    /// The match rules armed so far.
    pub matches: Vec<String>,
    /// The timers whose properties can be asked for.
    pub timers: Vec<Timer>,
    /// The bead store unit, when one is installed.
    pub store: Option<StoreUnit>,
    /// The user manager's own start time, in microseconds.
    pub manager_started_us: u64,
}

pub struct StoreUnit {
    pub name: String,
    pub state: &'static str,
    /// `ActiveExitTimestamp`, in microseconds; `0` when the unit has never been active.
    pub left_active_us: u64,
}

pub const MANAGER_IFACE: &str = "org.freedesktop.systemd1.Manager";

fn store_reply(serial: u32, unit: &StoreUnit) -> Vec<u8> {
    let mut b = Vec::new();
    array(&mut b, 8, |b| {
        entry(b, "ActiveState", "s", |b| str_(b, unit.state));
        entry(b, "LoadState", "s", |b| str_(b, "loaded"));
        entry(b, "ActiveExitTimestamp", "t", |b| {
            b.extend_from_slice(&unit.left_active_us.to_le_bytes())
        });
    });
    reply(1, serial, "a{sv}", &b)
}

fn manager_reply(serial: u32, started_us: u64) -> Vec<u8> {
    let mut b = Vec::new();
    array(&mut b, 8, |b| {
        entry(b, "UserspaceTimestamp", "t", |b| {
            b.extend_from_slice(&started_us.to_le_bytes())
        });
    });
    reply(1, serial, "a{sv}", &b)
}

pub struct Timer {
    pub name: String,
    pub state: &'static str,
    /// `(NextElapseUSecRealtime, NextElapseUSecMonotonic)`; `None`: reading them is refused.
    pub next: Option<(u64, u64)>,
}

fn timer_reply(serial: u32, timer: &Timer, iface: Option<&str>) -> Vec<u8> {
    let mut b = Vec::new();
    array(&mut b, 8, |b| {
        if iface == Some(UNIT_IFACE) {
            entry(b, "ActiveState", "s", |b| str_(b, timer.state));
        } else if let Some((realtime, monotonic)) = timer.next {
            for (key, v) in [
                ("NextElapseUSecRealtime", realtime),
                ("NextElapseUSecMonotonic", monotonic),
            ] {
                entry(b, key, "t", |b| b.extend_from_slice(&v.to_le_bytes()));
            }
        }
    });
    let mut r = reply(1, serial, "a{sv}", &b);
    if iface != Some(UNIT_IFACE) && timer.next.is_none() {
        r[1] = ERROR;
    }
    r
}

pub fn pad(b: &mut Vec<u8>, n: usize) {
    while !b.len().is_multiple_of(n) {
        b.push(0);
    }
}
pub fn u32_(b: &mut Vec<u8>, v: u32) {
    pad(b, 4);
    b.extend_from_slice(&v.to_le_bytes());
}
pub fn str_(b: &mut Vec<u8>, s: &str) {
    u32_(b, s.len() as u32);
    b.extend_from_slice(s.as_bytes());
    b.push(0);
}
pub fn array(b: &mut Vec<u8>, elem_align: usize, fill: impl FnOnce(&mut Vec<u8>)) {
    pad(b, 4);
    let at = b.len();
    u32_(b, 0);
    pad(b, elem_align);
    let start = b.len();
    fill(b);
    let n = (b.len() - start) as u32;
    b[at..at + 4].copy_from_slice(&n.to_le_bytes());
}
pub fn entry(b: &mut Vec<u8>, key: &str, sig: &str, put: impl FnOnce(&mut Vec<u8>)) {
    pad(b, 8);
    str_(b, key);
    b.push(sig.len() as u8);
    b.extend_from_slice(sig.as_bytes());
    b.push(0);
    match sig {
        "t" => pad(b, 8),
        "ay" => pad(b, 1),
        _ => {}
    }
    put(b);
}
pub fn reply(serial: u32, reply_serial: u32, sig: &str, body: &[u8]) -> Vec<u8> {
    let mut f = vec![5, 1, b'u', 0];
    f.extend_from_slice(&reply_serial.to_le_bytes());
    pad(&mut f, 8);
    f.extend_from_slice(&[8, 1, b'g', 0, sig.len() as u8]);
    f.extend_from_slice(sig.as_bytes());
    f.push(0);
    let mut m = vec![b'l', METHOD_RETURN, 0, 1];
    m.extend_from_slice(&(body.len() as u32).to_le_bytes());
    m.extend_from_slice(&serial.to_le_bytes());
    m.extend_from_slice(&(f.len() as u32).to_le_bytes());
    m.extend_from_slice(&f);
    pad(&mut m, 8);
    m.extend_from_slice(body);
    m
}
pub fn list_units(b_: &Bus) -> Vec<u8> {
    let mut b = Vec::new();
    array(&mut b, 8, |b| {
        let mut unit = |name: &str, state: &str, path: &str| {
            pad(b, 8);
            for s in [name, "d", "loaded", state, "running", ""] {
                str_(b, s);
            }
            str_(b, path);
            u32_(b, 0);
            str_(b, "");
            str_(b, "/");
        };
        if let Some(state) = b_.listed {
            unit("job-x.service", state, P);
        }
        for name in &b_.others {
            unit(name, "active", "/org/freedesktop/systemd1/unit/other");
        }
    });
    b
}
pub fn unit_props(bus: &Bus) -> Vec<u8> {
    let mut b = Vec::new();
    array(&mut b, 8, |b| {
        entry(b, "ActiveState", "s", |b| {
            str_(
                b,
                if bus.props_ended {
                    "inactive"
                } else {
                    "active"
                },
            )
        });
        entry(b, "InvocationID", "ay", |b| {
            array(b, 1, |b| b.extend_from_slice(&[7; 16]))
        });
        entry(b, "InactiveExitTimestamp", "t", |b| {
            b.extend_from_slice(&bus.started_us.to_le_bytes())
        });
        if bus.props_ended {
            entry(b, "InactiveEnterTimestamp", "t", |b| {
                b.extend_from_slice(&bus.ended_us.to_le_bytes())
            });
        }
    });
    b
}

pub fn serve(mut b: UnixStream, bus: Arc<Mutex<Bus>>) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || loop {
        let mut head = [0u8; 16];
        if b.read_exact(&mut head).is_err() {
            return;
        }
        let total = message_len(&head).unwrap().unwrap();
        let mut rest = vec![0u8; total - 16];
        b.read_exact(&mut rest).unwrap();
        let m = decode(&[head.to_vec(), rest].concat()).unwrap();
        let mut state = bus.lock().unwrap();
        if let (Some("AddMatch"), Some(rule)) =
            (m.member.as_deref(), m.body.first().and_then(Val::as_str))
        {
            state.matches.push(rule.into());
        }
        let timer = state
            .timers
            .iter()
            .find(|t| m.path.as_deref() == Some(unit_object_path(&t.name).as_str()));
        let store = state
            .store
            .as_ref()
            .filter(|u| m.path.as_deref() == Some(unit_object_path(&u.name).as_str()));
        let r = match (m.member.as_deref(), m.body.first().and_then(Val::as_str)) {
            (Some("GetAll"), Some(UNIT_IFACE)) if store.is_some() => {
                store_reply(m.serial, store.expect("matched"))
            }
            (Some("GetAll"), Some(MANAGER_IFACE)) => {
                manager_reply(m.serial, state.manager_started_us)
            }
            (Some("GetAll"), iface) if timer.is_some() => {
                timer_reply(m.serial, timer.expect("matched"), iface)
            }
            (Some("ListUnits"), _) => reply(1, m.serial, "a(ssssssouso)", &list_units(&state)),
            (_, Some(UNIT_IFACE)) if state.listed.is_some() || state.props_ended => {
                reply(1, m.serial, "a{sv}", &unit_props(&state))
            }
            _ => reply(1, m.serial, "a{sv}", &{
                let mut e = Vec::new();
                array(&mut e, 8, |_| {});
                e
            }),
        };
        drop(state);
        b.write_all(&r).unwrap();
    })
}
