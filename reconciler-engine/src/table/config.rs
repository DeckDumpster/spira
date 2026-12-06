//! The engine's three keys. Each is read through the caller's lookup and refused when absent,
//! unparsable or zero: there is no fallback value in code.

pub const BACKSTOP_KEY: &str = "SPIRA_RUNTIME_RECONCILER_BACKSTOP_SECS";
pub const STEP_BUDGET_KEY: &str = "SPIRA_RECONCILER_STEP_BUDGET";
pub const HANDOFF_KEY: &str = "SPIRA_RECONCILER_INEFFECTUAL_HANDOFF";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EngineConfig {
    pub backstop_ms: u64,
    pub step_budget: usize,
    pub handoff: u32,
}

impl EngineConfig {
    pub const KEYS: &'static [&'static str] = &[BACKSTOP_KEY, STEP_BUDGET_KEY, HANDOFF_KEY];

    pub fn from_lookup(get: &dyn Fn(&str) -> Result<String, String>) -> Result<EngineConfig, String> {
        fn positive<T: std::str::FromStr + PartialEq + Default>(get: &dyn Fn(&str) -> Result<String, String>, key: &str) -> Result<T, String> {
            let raw = get(key)?;
            raw.trim().parse::<T>().ok().filter(|n| *n != T::default()).ok_or_else(|| format!("{key} must be a positive integer: {raw:?}"))
        }
        let backstop_secs: u64 = positive(get, BACKSTOP_KEY)?;
        Ok(EngineConfig {
            backstop_ms: backstop_secs.checked_mul(1000).ok_or_else(|| format!("{BACKSTOP_KEY} is too large: {backstop_secs}"))?,
            step_budget: positive(get, STEP_BUDGET_KEY)?,
            handoff: positive(get, HANDOFF_KEY)?,
        })
    }
}
