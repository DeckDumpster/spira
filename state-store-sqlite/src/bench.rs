//! Probes on the checkpointer and the WAL index, for the store and its tests.

use std::fs::File;
use std::os::unix::fs::FileExt;
use std::sync::atomic::Ordering;
use std::time::Duration;

use crate::SqliteBackend;

/// Bytes of the WAL index read here: the two `WalIndexHdr` copies, then `nBackfill`.
const SHM_PREFIX: usize = 100;
const BACKFILL_OFFSET: usize = 96;

/// `nBackfill` of a WAL index (`<db>-shm`), or `None` for a buffer too short to hold it.
fn backfill(shm: &[u8]) -> Option<u32> {
    let b = shm.get(BACKFILL_OFFSET..SHM_PREFIX)?;
    Some(u32::from_ne_bytes(b.try_into().ok()?))
}

pub(crate) fn read_backfill(shm: &File, path: &str) -> std::result::Result<u32, String> {
    let mut buf = [0u8; SHM_PREFIX];
    shm.read_exact_at(&mut buf, 0)
        .map_err(|e| format!("cannot read the WAL index {path}: {e}"))?;
    backfill(&buf).ok_or_else(|| format!("the WAL index {path} is too short"))
}

/// The checkpointer's completion signal: blocks until more than `after` checkpoints have
/// completed and returns the count, or `None` when `cap` runs out. `cap` is a hang guard, never a verdict.
pub fn await_checkpoint(b: &SqliteBackend, after: u64, cap: Duration) -> Option<u64> {
    let c = &b.0.checkpointer;
    let (s, _) = c
        .done
        .wait_timeout_while(crate::lock(&c.state), cap, |s| s.completed <= after)
        .unwrap_or_else(|p| p.into_inner());
    (s.completed > after).then_some(s.completed)
}

/// One checkpoint pass, the same step the checkpointer thread takes: PASSIVE, then the WAL
/// restart. `true` when the restart was not busy. Each call waits at most `max_read_ms`.
pub fn checkpoint_pass(b: &SqliteBackend) -> Result<bool, String> {
    let conn = crate::connect(&b.0.path).map_err(|e| e.to_string())?;
    conn.busy_timeout(Duration::ZERO)
        .map_err(|e| e.to_string())?;
    let max_read_ms = b.0.max_read_ms.load(Ordering::SeqCst);
    let (pass, _) = crate::checkpoint_step(
        &conn,
        &b.0.writer,
        &b.0.read_gate,
        &crate::RestartTerms {
            clock: &*b.0.clock,
            max_read_ms,
            line: b.0.wal_line_bytes,
            queued: &b.0.checkpointer.queued,
        },
        true,
        |_| {},
    )?;
    Ok(!pass.busy)
}

/// `nBackfill` of the open store at `db`: the WAL frames a checkpoint has copied home.
pub fn wal_backfill(db: &std::path::Path) -> std::result::Result<u32, String> {
    let shm_path = format!("{}-shm", db.display());
    let shm =
        File::open(&shm_path).map_err(|e| format!("cannot open the WAL index {shm_path}: {e}"))?;
    read_backfill(&shm, &shm_path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tgm77ld)]
    #[test]
    fn backfill_reads_the_ckpt_info_field_and_refuses_a_short_index() {
        let mut shm = vec![0u8; 136];
        shm[96..100].copy_from_slice(&7u32.to_ne_bytes());
        assert_eq!(backfill(&shm), Some(7));
        assert_eq!(backfill(&shm[..99]), None);
    }
}
