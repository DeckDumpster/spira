//! What the sweep asks of libraries it does not own (DESIGN.md §3), all in process.

/// The repo registry, resolved in-process from the home this process locates
/// (`SPIRA_HOME`, else `$SPIRA_RELEASE/spira`). `lib.sh`'s directory is not that home.
pub fn registry() -> Result<spira_config::repos::Registry, String> {
    let home = spira_config::resolve::locate_home_for_process()?;
    Ok(spira_config::repos::Registry::from_env(
        std::env::vars().collect(),
        &home,
    ))
}

/// `name`'s checkout as the repo map has it; `$SPIRA_REPO` is not consulted, and nothing stands
/// in for a missing row.
pub fn mapped_checkout(reg: &spira_config::repos::Registry, name: &str) -> Result<String, String> {
    reg.field(name, spira_config::repos::Column::Path)
        .filter(|p| !p.is_empty())
        .ok_or_else(|| format!("the repo map names no checkout for repository {name:?}"))
}

pub struct PipelineProbe {
    /// `(rune, dwarf_count)` for every `spira_runes` entry — the harness's own primitive
    /// for "how many dwarves are alive", counted from pidfiles/`/proc`, never a `pgrep -f`
    /// substring scan (that failure mode is the whole reason `dwarf_count` exists).
    pub rune_counts: Vec<(String, u32)>,
    /// `(rune, ready)` from `bulk_ready_by_rune` — one `bd` round trip, only paid when the
    /// ledger file is readable (the common "no dwarf has ever called here" case skips it).
    pub ready_by_rune: Vec<(String, u32)>,
}

/// `None` means the probe itself failed (no home to read the runes from) — the caller
/// reports dwarves-alive and idle-while-ready as `?`, never as zero.
///
/// In-process: the roster is `spira_config::runes::spira_runes` and each count is
/// `strand::probe::dwarf_count` — the functions lib.sh's `spira_runes`/`dwarf_count` shims
/// called through `spira-config rune roster` and `strand dwarf-count`. A count that cannot be
/// read is 0, exactly as the shim's `|| echo 0` made it.
pub fn pipeline_probe(_lib_sh_dir: &str, ledger_path: Option<&str>) -> Option<PipelineProbe> {
    let home = spira_config::resolve::locate_home_for_process().ok()?;
    let roster = spira_config::process::cfg("SPIRA_RUNES")
        .map(|r| spira_config::runes::spira_runes(&home, Some(&r)))
        .unwrap_or_default();
    let strand_cfg = strand::config::Config::resolve(&strand::config::Live::load()).ok();
    let count = |rune: &str| {
        strand_cfg
            .as_ref()
            .map_or(0, |c| strand::probe::dwarf_count(c, rune, None))
    };
    let ready = ledger_path
        .filter(|p| std::fs::File::open(p).is_ok())
        .and_then(|_| bulk_ready_by_rune());
    Some(probe_from(&roster, &count, ready.as_deref()))
}

/// `bulk-ready-by-rune`'s `<rune> <n> ...` lines; `None` when it could not answer.
fn bulk_ready_by_rune() -> Option<String> {
    crate::deadline::call("dwarves alive / ready (bd)", || {
        spira_claim::cli::bulk_ready_by_rune().ok().map(|r| r.lines)
    })
    .flatten()
}

/// The probe from the roster (space separated, priority order), a per-rune count, and the
/// ready lines when the ledger made them worth reading.
pub fn probe_from(roster: &str, count: &dyn Fn(&str) -> u32, ready: Option<&str>) -> PipelineProbe {
    let rune_counts = roster
        .split_whitespace()
        .map(|f| (f.to_string(), count(f)))
        .collect();
    let ready_by_rune = ready
        .unwrap_or("")
        .lines()
        .filter_map(|l| {
            let mut it = l.split_whitespace();
            let f = it.next()?;
            Some((
                f.to_string(),
                it.next().and_then(|n| n.parse().ok()).unwrap_or(0),
            ))
        })
        .collect();
    PipelineProbe {
        rune_counts,
        ready_by_rune,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use spira_test_id::test_id;

    #[test_id(tcsx9wx)]
    #[test]
    fn a_ready_lines_count_is_its_second_field_whatever_follows() {
        let p = probe_from("", &|_| 0, Some("builder 3 - 000:2 000:2 000:2\nspike 0\n"));
        assert_eq!(
            p.ready_by_rune,
            [("builder".into(), 3), ("spike".into(), 0)]
        );
    }
}
