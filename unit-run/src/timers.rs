//! When each active shipped timer next elapses, as the user manager reports it.

use crate::dbus::{unit_object_path, Conn, Val};
use crate::watch::MANAGER;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const UNIT_IFACE: &str = "org.freedesktop.systemd1.Unit";
const TIMER_IFACE: &str = "org.freedesktop.systemd1.Timer";
/// Shared by every read of one pass, so a silent manager cannot hold the listener per timer.
const DEADLINE: Duration = Duration::from_secs(2);

/// The two clocks a next elapse is stated on, in microseconds.
#[derive(Clone, Copy)]
pub(crate) struct Now {
    pub(crate) realtime_us: u64,
    pub(crate) monotonic_us: u64,
}

pub(crate) fn now() -> Now {
    let realtime = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is a valid timespec; CLOCK_MONOTONIC cannot fail with one.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    Now {
        realtime_us: realtime.as_micros() as u64,
        monotonic_us: ts.tv_sec as u64 * 1_000_000 + ts.tv_nsec as u64 / 1000,
    }
}

pub(crate) fn get_all(conn: &mut Conn, name: &str, iface: &str) -> Option<Vec<(String, Val)>> {
    conn.call(
        MANAGER,
        &unit_object_path(name),
        "org.freedesktop.DBus.Properties",
        "GetAll",
        Some(iface),
    )
    .ok()
    .and_then(|b| b.first().map(Val::dict))
}

pub(crate) fn prop<'a>(props: &'a [(String, Val)], key: &str) -> Option<&'a Val> {
    props.iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

/// The next elapse in wall-clock seconds, `0` when systemd states none. `None`: the timer is not
/// active, or a read failed, so nothing is known to report.
fn next_elapse(conn: &mut Conn, name: &str, now: Now) -> Option<f64> {
    let unit = get_all(conn, name, UNIT_IFACE)?;
    if prop(&unit, "ActiveState")?.as_str()? != "active" {
        return None;
    }
    let timer = get_all(conn, name, TIMER_IFACE)?;
    // `0` and `u64::MAX` are both systemd's "none".
    let due = |key| {
        let us = prop(&timer, key)?.as_u64()?;
        Some(Some(us).filter(|u| *u != 0 && *u != u64::MAX))
    };
    let us = match (
        due("NextElapseUSecRealtime")?,
        due("NextElapseUSecMonotonic")?,
    ) {
        (Some(realtime), _) => realtime,
        (None, Some(monotonic)) => (now.realtime_us + monotonic).saturating_sub(now.monotonic_us),
        (None, None) => 0,
    };
    Some(us as f64 / 1e6)
}

/// Each of `names` that is active, with its next elapse.
pub(crate) fn next_elapses<'a>(
    conn: &mut Conn,
    names: &'a [String],
    now: Now,
) -> Vec<(&'a str, f64)> {
    conn.bound(Some(DEADLINE));
    let found = names
        .iter()
        .filter_map(|n| Some((n.as_str(), next_elapse(conn, n, now)?)))
        .collect();
    conn.bound(None);
    found
}
