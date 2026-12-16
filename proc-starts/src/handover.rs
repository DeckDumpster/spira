//! The marked pids, kept across a restart: a gate or round that outlives this process execed
//! before the next one attached. A pid that has ended since is unmarked at the first count.

use std::path::PathBuf;

fn path() -> Result<PathBuf, String> {
    Ok(PathBuf::from(spira_config::process::cfg("SPIRA_RUN")?).join("proc-starts.live"))
}

pub fn leave(pids: &[u32]) -> Result<(), String> {
    leave_at(&path()?, pids)
}

/// The pids left, once: the file is removed as it is read.
pub fn take() -> Result<Vec<u32>, String> {
    take_at(&path()?)
}

fn leave_at(path: &std::path::Path, pids: &[u32]) -> Result<(), String> {
    let text: String = pids.iter().map(|p| format!("{p}\n")).collect();
    std::fs::write(path, text).map_err(|e| format!("cannot write {}: {e}", path.display()))
}

fn take_at(path: &std::path::Path) -> Result<Vec<u32>, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
    };
    std::fs::remove_file(path).map_err(|e| format!("cannot remove {}: {e}", path.display()))?;
    Ok(text.lines().filter_map(|l| l.parse().ok()).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tmt3e3e)]
    #[test]
    fn what_one_process_leaves_the_next_takes_once() {
        let dir = testkit::TempDir::new("proc-starts-handover");
        let file = dir.join("live");
        leave_at(&file, &[4, 9]).unwrap();
        assert_eq!(take_at(&file).unwrap(), [4, 9]);
        assert_eq!(take_at(&file).unwrap(), Vec::<u32>::new());
    }
}
