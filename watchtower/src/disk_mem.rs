//! Root disk and memory. A full root disk kills every process on the box, not only
//! Spira's; `SPIRA_MEMINFO_PATH` is a seam for tests. The disk reads `statvfs(3)` in-process (was `df`).

use std::path::Path;

pub struct Cfg {
    pub disk_warn_pct: i64,
    pub mem_warn_mb: i64,
}

impl Default for Cfg {
    fn default() -> Self {
        Cfg {
            disk_warn_pct: 90,
            mem_warn_mb: 1500,
        }
    }
}

pub struct DiskMem {
    pub disk_breach: bool,
    pub disk_disp: String,
    pub mem_breach: bool,
    pub mem_disp: String,
}

/// `MemAvailable` from `/proc/meminfo` (kB), converted to whole MB by integer truncation —
/// the same `awk '{printf "%d", $2/1024}'`.
pub fn mem_available_mb(meminfo_path: &Path) -> Option<i64> {
    let text = std::fs::read_to_string(meminfo_path).ok()?;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("MemAvailable:") {
            let kb: i64 = rest.split_whitespace().next()?.parse().ok()?;
            return Some(kb / 1024);
        }
    }
    None
}

/// `MemTotal` from `/proc/meminfo`, in whole MB.
pub fn mem_total_mb(meminfo_path: &Path) -> Option<i64> {
    let text = std::fs::read_to_string(meminfo_path).ok()?;
    let rest = text.lines().find_map(|l| l.strip_prefix("MemTotal:"))?;
    Some(rest.split_whitespace().next()?.parse::<i64>().ok()? / 1024)
}

/// The root filesystem's Use%, as `df --output=pcent /` printed it.
pub fn disk_root_pct() -> Option<i64> {
    crate::fsstat::usage("/").map(|u| u.used_pct)
}

pub fn render(disk_pct: Option<i64>, mem_mb: Option<i64>, cfg: &Cfg) -> DiskMem {
    let disk_breach = disk_pct.map(|p| p >= cfg.disk_warn_pct).unwrap_or(false);
    let disk_disp = match disk_pct {
        None => "?".to_string(),
        Some(p) if disk_breach => format!("FAULT ({p}%, warn at {}%)", cfg.disk_warn_pct),
        Some(p) => format!("{p}%"),
    };
    let mem_breach = mem_mb.map(|m| m < cfg.mem_warn_mb).unwrap_or(false);
    let mem_disp = match mem_mb {
        None => "?".to_string(),
        Some(m) if mem_breach => format!("FAULT ({m}MB, warn below {}MB)", cfg.mem_warn_mb),
        Some(m) => format!("{m}MB"),
    };
    DiskMem {
        disk_breach,
        disk_disp,
        mem_breach,
        mem_disp,
    }
}
