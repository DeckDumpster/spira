//! The reconciler's reads, in this process: the live dwarves from systemd over D-Bus and the
//! store over the lc socket. A read with no in-process form is not here.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use reconciler::{Host, Mail, Ref};
use spira_config::git_refs::read_ref_in;
use task_kernel::world::{lc_call, World};
use unit_run::dbus::{bus_path, Conn, Val};

const SYSTEMD: &str = "org.freedesktop.systemd1";
const MANAGER_PATH: &str = "/org/freedesktop/systemd1";
const MANAGER: &str = "org.freedesktop.systemd1.Manager";

struct Units {
    active: BTreeMap<String, String>,
}

fn read_units(bus: Option<&str>) -> Result<Units, String> {
    let mut conn = Conn::connect(&bus.map_or_else(bus_path, |b| Ok(b.to_string()))?)?;
    let mut active = BTreeMap::new();
    let listed = conn.call(SYSTEMD, MANAGER_PATH, MANAGER, "ListUnits", None)?;
    let Some(Val::Arr(units)) = listed.first() else {
        return Err("ListUnits: unexpected reply".into());
    };
    for u in units {
        if let Val::Struct(f) = u {
            if let (Some(name), Some(state)) = (
                f.first().and_then(Val::as_str),
                f.get(3).and_then(Val::as_str),
            ) {
                active.insert(name.to_string(), state.to_string());
            }
        }
    }
    Ok(Units { active })
}

/// One lifecycle request for the reconciler: a read the view holds is answered from it (a stale
/// view refuses, it never reaches the store); anything else goes to the store's socket.
pub fn lc_read(socket: &Path, argv: &[&str]) -> Result<String, String> {
    match store_view::held_read(argv) {
        Some(held) => held.map_err(|e| e.to_string()),
        None => lc_call(socket, argv).map_err(|e| e.to_string()),
    }
}

pub struct RuntimeHost {
    pub world: World,
    pub mail: Option<SendMail>,
}

impl RuntimeHost {
    pub fn new(world: World, mail: Option<SendMail>) -> RuntimeHost {
        RuntimeHost { world, mail }
    }
}

/// Live dwarf units now, from the user manager's own listing.
pub fn live_dwarves_now(bus: Option<&str>) -> Result<i64, String> {
    let units = read_units(bus)?;
    Ok(units
        .active
        .iter()
        .filter(|(name, state)| {
            runtime::units::is_live_dwarf(name, runtime::units::state_of_word(state))
        })
        .count() as i64)
}

/// The effect a reconciler mail is delivered by, in the program that delivers mail.
pub const MAIL: &str = "reconciler.mail";
pub const MAIL_DEADLINE_MS: u64 = 10_000;

/// Delivers one reconciler mail; the scheduler hands one that asks the program that delivers it.
pub type SendMail = Arc<dyn Fn(&Mail) -> Result<(), String> + Send + Sync>;

impl Host for RuntimeHost {
    fn lc(&self, argv: &[&str]) -> Result<String, String> {
        lc_read(&self.world.lc_socket, argv)
    }

    fn send_mail(&self, mail: &Mail) -> Result<(), String> {
        let send = self.mail.as_ref().ok_or("no mail sender configured")?;
        send(mail)
    }

    fn ref_sha(&self, repo: &Path, name: &str) -> Ref {
        read_ref_in(repo, name)
    }

    fn round_legs_live(&self, repo: &str, batch: &str) -> bool {
        runtime::units::SystemdUnits::connect(std::sync::Arc::new(runtime::ports::WallClock))
            .map_err(|e| e.0)
            .and_then(|u| runtime::units::live_round_units(&u, repo, batch, &|_| false))
            .map_or(true, |live| !live.is_empty())
    }
}
