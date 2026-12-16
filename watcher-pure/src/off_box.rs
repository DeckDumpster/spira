//! The off-box shipper's worst healthy cycle, which `watch.off_box` judges a wait by and lc-serve
//! pushes beside the wait it measures.

/// The longest one upload may take: the shipper's put deadline.
pub const PUT_DEADLINE_S: u64 = 300;

/// The shipper's worst healthy cycle, in seconds, for the configured freshness bound and ship
/// tick: a run is staged at most once per quarter of the bound, never more often than a tick,
/// counted in milliseconds as the shipper counts it.
pub fn cycle_s(max_age_s: u64, ship_s: u64) -> u64 {
    let stage_s = ship_s.max(max_age_s / 4).saturating_mul(1_000) / 1_000;
    PUT_DEADLINE_S
        .saturating_add(stage_s)
        .saturating_add(ship_s.saturating_mul(2))
}
