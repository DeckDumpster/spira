//! The shared readers of the dwarf rows and the slots line, which Loom's Dwarves page draws.

use super::colors::*;
use super::fmt::model_short;
use super::model::Snapshot;

pub(crate) const RATELIM_STALE_SECS: i64 = 900;

/// `slots_line` — live/ceiling/free dwarf slots.
pub fn slots_line(snap: &Snapshot) -> String {
    let free = snap.q("SP_SLOTS_FREE");
    let col = match free {
        "?" => format!("{BAD}{B}"),
        "0" => WARN.to_string(),
        _ => OK.to_string(),
    };
    let pending = match snap.get("SP_SLOTS_PENDING").filter(|p| !p.is_empty()) {
        Some(p) => {
            let waits = snap
                .get("SP_SLOTS_WAITS")
                .filter(|w| !w.is_empty())
                .map(|w| format!(", waiting for {w}"))
                .unwrap_or_default();
            format!("  {WARN}config {p} pending{waits}{RST}")
        }
        None => String::new(),
    };
    let unconfirmed = match snap.get("SP_SLOTS_UNCONFIRMED").map(|u| u.trim()) {
        Some("1") => format!("  {WARN}config file values; scheduler not answering{RST}"),
        _ => String::new(),
    };
    let directed = match snap.get("SP_SLOTS_DIRECTED").map(|d| d.trim()) {
        Some("0") | Some("") | None => String::new(),
        Some(d) => format!("  {DIM}({d} directed){RST}"),
    };
    let held = match snap.get("SP_SLOTS_HELD").map(|h| h.trim()) {
        Some("0") | Some("") | None => String::new(),
        Some("?") => format!("  {WARN}(holds unreadable){RST}"),
        Some(n) => {
            let since = snap
                .get("SP_SLOTS_HELD_SINCE")
                .and_then(|t| t.trim().parse::<i64>().ok())
                .map(|t| format!(" since {}", ctx_meter::fmt::local_hhmm(t)))
                .unwrap_or_default();
            format!("  {WARN}({n} held by an overload slay{since}){RST}")
        }
    };
    format!(
        " {DIM}SLOTS{RST}   {B}{}/{}{RST}  {col}{free} free{RST}{held}{pending}{unconfirmed}{directed}",
        snap.q("SP_SLOTS_LIVE"),
        snap.q("SP_SLOTS_CEILING"),
    )
}

/// One dwarf as NOW reads it from the snapshot: the single source for the pane's rows and
/// Loom's Dwarves page.
#[derive(Debug, Clone)]
pub struct DwarfRow {
    pub name: String,
    pub faith: String,
    pub model: String,
    pub bead: String,
    pub title: String,
    pub priority: String,
    pub repo: String,
    pub phase: String,
    pub minutes: String,
    pub turns: String,
    pub ctx: String,
    pub files: String,
    pub lease: String,
    pub quiet: String,
    pub act: String,
    pub said: String,
    /// Trace moments, oldest first.
    pub trail: Vec<String>,
}

pub fn dwarf_row(snap: &Snapshot, i: usize, working: &[(String, String)]) -> DwarfRow {
    let g = |k: &str| snap.q(&format!("SP_DWARF{i}_{k}")).to_string();
    let o = |k: &str| {
        snap.get(&format!("SP_DWARF{i}_{k}"))
            .unwrap_or("")
            .to_string()
    };
    let md = g("MODEL");
    let fm = g("RUNE_MODEL");
    let mut model = model_short(&md);
    if md != "?" && md != "-" && fm != "?" && fm != "-" && md != fm {
        model = format!("{model} \u{26a0}{}", model_short(&fm));
    }
    if o("MODEL_OVERRIDE") == "1" {
        model.push_str(" (toml)");
    }
    let bead = g("BEAD");
    let phase = working
        .iter()
        .find(|(b, _)| *b == bead)
        .map_or("?", |(_, p)| p.as_str())
        .to_string();
    let mut trail = Vec::new();
    while !o(&format!("ACT{}", trail.len())).is_empty() {
        trail.push(o(&format!("ACT{}", trail.len())));
    }
    DwarfRow {
        name: g("NAME"),
        faith: g("RUNE"),
        model,
        bead,
        title: o("TITLE"),
        priority: g("PRI"),
        repo: g("PARTITION"),
        phase,
        minutes: g("MIN"),
        turns: g("TURNS"),
        ctx: g("CTX"),
        files: g("FILES"),
        lease: g("LEASE"),
        quiet: g("QUIET"),
        act: o("ACT"),
        said: o("SAID"),
        trail,
    }
}

/// Every dwarf in the snapshot, in the order NOW draws them.
pub fn dwarf_rows(snap: &Snapshot, working: &[(String, String)]) -> Vec<DwarfRow> {
    let n: usize = snap
        .get("SP_DWARF_N")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    (0..n).map(|i| dwarf_row(snap, i, working)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: &str = "SP_SLOTS_LIVE='4'\nSP_SLOTS_CEILING='5'\n";

    #[test_id(tfkhvcf)]
    #[test]
    fn a_standing_hold_shows_its_count_and_oldest_time_beside_a_free_that_leaves_it_out() {
        let line = slots_line(&Snapshot::parse(&format!(
            "{BASE}SP_SLOTS_FREE='0'\nSP_SLOTS_HELD='1'\nSP_SLOTS_HELD_SINCE='1764847080'\n"
        )));
        let at = ctx_meter::fmt::local_hhmm(1764847080);
        assert!(
            line.contains(&format!("(1 held by an overload slay since {at})")),
            "{line}"
        );
        assert!(at.ends_with(":18"), "1764847080 is 11:18 UTC; {at}");
        assert!(line.contains("0 free"), "{line}");
        assert!(line.contains(WARN), "{line}");
    }

    #[test_id(tvp8peh)]
    #[test]
    fn with_no_hold_standing_the_line_reads_as_before() {
        let plain = slots_line(&Snapshot::parse(&format!("{BASE}SP_SLOTS_FREE='1'\n")));
        assert_eq!(
            slots_line(&Snapshot::parse(&format!(
                "{BASE}SP_SLOTS_FREE='1'\nSP_SLOTS_HELD='0'\nSP_SLOTS_HELD_SINCE=''\n"
            ))),
            plain
        );
        assert!(!plain.contains("held"), "{plain}");
    }

    #[test_id(t21cnl3)]
    #[test]
    fn an_unreadable_hold_count_says_so_instead_of_showing_no_hold() {
        let line = slots_line(&Snapshot::parse(&format!(
            "{BASE}SP_SLOTS_FREE='?'\nSP_SLOTS_HELD='?'\n"
        )));
        assert!(line.contains("(holds unreadable)"), "{line}");
    }
}
