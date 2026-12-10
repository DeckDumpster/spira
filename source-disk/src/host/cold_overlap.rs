//! `cold-overlap.read`, for `cold-overlap-check`: io pressure and how many cold builds hold the
//! cold-build pool.

use std::path::Path;

use deciders::cold_overlap_check::Seen;
use spira_config::admission as adm;

use crate::sentinel::Env;

pub const FACT: &str = "cold-overlap.read";

pub fn read(env: &Env) -> Result<String, String> {
    let run = (env.cfg)("SPIRA_RUN")?;
    let held = adm::read_occupancy(
        Path::new(&run),
        adm::Pool::Cold,
        adm::size_configured(adm::Pool::Cold),
        &adm::RealProcs,
    )
    .map(|o| o.used());
    let seen = Seen {
        io: super::pressure::psi(&super::pressure::psi_dir(env), "io"),
        held,
    };
    super::said(FACT, &seen)
}
