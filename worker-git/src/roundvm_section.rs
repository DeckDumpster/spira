//! The runners of `roundvm.section`: the pool's hourly reading, and its publish as the
//! `VmPool/pool` section, through the `round_vm::section` library.

pub use deciders::roundvm_section::{OBSERVE, PUBLISH};

/// The runner of [`OBSERVE`]: the hour's reading, as JSON.
pub fn observe(cfg: &round_vm::config::Config, now_secs: u64) -> Result<String, String> {
    let reading = round_vm::section::read(cfg, now_secs)?;
    serde_json::to_string(&reading).map_err(|e| e.to_string())
}

/// The runner of [`PUBLISH`]: `round_vm::section::publish` over the store client; answers with
/// the reading it published.
pub fn publish(
    cfg: &round_vm::config::Config,
    lc: spira_store::lc_call::LcClient,
    now_secs: u64,
) -> Result<String, String> {
    let reading = round_vm::section::publish(cfg, &round_vm::section::SpiraLc(lc), now_secs)?;
    serde_json::to_string(&reading).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    #[test_id(ttuklym)]
    #[test]
    fn the_deciders_age_limit_and_reading_are_the_librarys() {
        assert_eq!(
            deciders::roundvm_section::MAX_AGE_SECS,
            round_vm::section::MAX_AGE_SECS
        );
        let reading = round_vm::section::Reading {
            passes: 2,
            infra_incomplete_share: 0.5,
            over_cap_share: 0.25,
            slots_in_use: vec![("a".into(), 1)],
            oldest_leaves_in: Some(7),
        };
        let text = serde_json::to_string(&reading).unwrap();
        let read: deciders::roundvm_section::Reading = serde_json::from_str(&text).unwrap();
        assert_eq!(serde_json::to_string(&read).unwrap(), text);
    }
}
