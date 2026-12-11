//! The runners of `lc.ship`: what the control store's ship queue holds, and the upload of each kind
//! to the backup destination, in this process.

use std::path::Path;

use deciders::lc_ship::{
    LastDrain, Queue, Snapshot, LAST_DRAIN, PUT_DEADLINE, REVLOG, SNAPSHOT, SUM,
};
pub use deciders::lc_ship::{DIR_KEY, DRAIN, DRAIN_SNAPSHOT, OBSERVE, URL_KEY};
use runtime::ports::Clock as _;
use state_store_sqlite::durability::put::{Dest, S3Creds, Uploader};
use state_store_sqlite::durability::ship;

use crate::env::Env;

fn part_bytes(env: &Env) -> Result<u64, String> {
    let key = "SPIRA_LC_BACKUP_PART_BYTES";
    let text = env.pin(key)?;
    text.trim()
        .parse()
        .map_err(|_| format!("{key} must be a whole number, got {text:?}"))
}

/// The runner of [`OBSERVE`]: what the staging directory holds, `queued: 0` with no destination.
pub fn observe(env: &Env) -> Result<String, String> {
    let (url, dir) = (env.pin(URL_KEY)?, env.pin(DIR_KEY)?);
    let dir = ship::dir_at(Some(dir), env.run_dir());
    let mut snap = Snapshot {
        dir: dir.display().to_string(),
        ..Snapshot::default()
    };
    if !url.is_empty() {
        for (kind, q) in [(REVLOG, &mut snap.revlog), (SNAPSHOT, &mut snap.snapshot)] {
            let queued =
                |kind: &str| ship::names(&runtime::ports::RealFs, &dir.join("queue").join(kind));
            let mut names = queued(kind)?;
            if kind == SNAPSHOT {
                names.extend(queued(SUM)?);
                names.sort();
                names.dedup();
            }
            *q = Queue {
                queued: names.len() as u64,
                oldest: names.first().cloned().unwrap_or_default(),
            };
        }
    }
    serde_json::to_string(&snap).map_err(|e| e.to_string())
}

/// The runner of [`DRAIN`]: uploads the runs `dir` queues, in-process.
pub fn drain(env: &Env, dir: &str) -> Result<String, String> {
    drain_of(env, REVLOG, dir)
}

/// The runner of [`DRAIN_SNAPSHOT`]: the same for the snapshots and their sums.
pub fn drain_snapshot(env: &Env, dir: &str) -> Result<String, String> {
    drain_of(env, SNAPSHOT, dir)
}

fn drain_of(env: &Env, kind: &str, dir: &str) -> Result<String, String> {
    let (url, part_bytes) = (env.pin(URL_KEY)?, part_bytes(env)?);
    let (uploaded, ran) = match upload(kind, &url, dir, &*env.vars, part_bytes) {
        Ok(n) => (n, Ok(format!("{n} object(s) uploaded"))),
        Err((n, e)) => (n, Err(e)),
    };
    let last = LastDrain {
        at_ms: runtime::ports::WallClock.now_ms(),
        kind: kind.into(),
        uploaded,
        error: ran.as_ref().err().cloned(),
    };
    let recorded = serde_json::to_vec(&last)
        .map_err(|e| e.to_string())
        .and_then(|b| {
            ship::write_durably(
                &runtime::ports::RealFs,
                &Path::new(dir).join(LAST_DRAIN),
                &b,
            )
        });
    ran.and_then(|said| recorded.map(|()| said))
}

/// The objects uploaded, or the refusal and how many went first.
fn upload(
    kind: &str,
    url: &str,
    dir: &str,
    lookup: impl Fn(&str) -> Option<String>,
    part_bytes: u64,
) -> Result<u64, (u64, String)> {
    let early = |e: String| (0, e);
    let dest = Dest::parse(url).map_err(early)?;
    let creds = match dest {
        Dest::S3 { .. } => Some(
            S3Creds::from_vars(lookup)
                .and_then(|c| c.with_part_bytes(part_bytes))
                .map_err(early)?,
        ),
        Dest::File(_) => None,
    };
    let put = Uploader {
        dest,
        creds,
        deadline: PUT_DEADLINE,
    };
    let sent =
        ship::drain_kind(&runtime::ports::RealFs, Path::new(dir), kind, &put).map_err(early)?;
    let n = sent.uploaded.len() as u64;
    match sent.failed {
        Some(e) => Err((n, format!("{n} object(s) uploaded, then: {e}"))),
        None => Ok(n),
    }
}
