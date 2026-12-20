//! The bead store unit's state, as the user manager reports it.

use crate::dbus::Conn;
use crate::timers::{get_all, prop};
use crate::watch::MANAGER;
use std::time::Duration;

const UNIT_IFACE: &str = "org.freedesktop.systemd1.Unit";
const MANAGER_IFACE: &str = "org.freedesktop.systemd1.Manager";
const MANAGER_PATH: &str = "/org/freedesktop/systemd1";
const DEADLINE: Duration = Duration::from_secs(2);

#[derive(Debug, PartialEq)]
pub(crate) struct Reading {
    /// Epoch seconds at which the unit last left `active`; `0` while it is active.
    pub(crate) down_since: f64,
    /// `1` while the unit is `failed` or `inactive`.
    pub(crate) stopped: f64,
}

/// `None`: the manager did not answer, so nothing is known to report.
pub(crate) fn read(conn: &mut Conn, unit: &str) -> Option<Reading> {
    conn.bound(Some(DEADLINE));
    let found = read_bound(conn, unit);
    conn.bound(None);
    found
}

fn read_bound(conn: &mut Conn, unit: &str) -> Option<Reading> {
    let props = get_all(conn, unit, UNIT_IFACE)?;
    let state = match prop(&props, "ActiveState").and_then(|v| v.as_str()) {
        Some(s) if prop(&props, "LoadState").and_then(|v| v.as_str()) != Some("not-found") => s,
        _ => {
            return Some(Reading {
                down_since: 0.0,
                stopped: 0.0,
            })
        }
    };
    let stopped = matches!(state, "failed" | "inactive") as u8 as f64;
    if state == "active" {
        return Some(Reading {
            down_since: 0.0,
            stopped,
        });
    }
    let left = prop(&props, "ActiveExitTimestamp")?.as_u64()?;
    let us = if left != 0 {
        left
    } else {
        let manager = conn
            .call(
                MANAGER,
                MANAGER_PATH,
                "org.freedesktop.DBus.Properties",
                "GetAll",
                Some(MANAGER_IFACE),
            )
            .ok()?
            .first()?
            .dict();
        prop(&manager, "UserspaceTimestamp")?.as_u64()?
    };
    Some(Reading {
        down_since: us as f64 / 1e6,
        stopped,
    })
}

pub(crate) fn series(
    unit: &str,
    r: &Reading,
    at: std::time::SystemTime,
) -> Vec<spira_otel::metrics::Series> {
    [
        ("spira_store_unit_down_since", r.down_since),
        ("spira_store_unit_stopped", r.stopped),
    ]
    .map(|(name, value)| spira_otel::metrics::Series {
        name: name.into(),
        value,
        labels: vec![("unit".into(), unit.into())],
        at,
    })
    .into()
}
