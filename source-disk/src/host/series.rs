//! `series.push`, for `pressure-check`: pushes the series the alert rules read.

use crate::sentinel::Env;

pub const FACT: &str = "series.push";

pub fn read(env: &Env) -> Result<String, String> {
    super::landing_waiting::push_for(env);
    super::lanes::push_for(env);
    super::rounds::push_undriven(env);
    super::batch_waits::push_for(env);
    super::unit_facts::push_for(env);
    super::pr_unopened::push_for(env);
    Ok("{}".into())
}
