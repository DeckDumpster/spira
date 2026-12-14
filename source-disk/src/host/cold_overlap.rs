//! `cold-overlap.read`, for `cold-overlap-check`: io pressure and how many cold builds hold the
//! cold-build pool.

use std::path::{Path, PathBuf};

use deciders::cold_overlap_check::Seen;
use spira_config::admission as adm;

use crate::sentinel::Env;

pub const FACT: &str = "cold-overlap.read";

/// The `full avg60` of a PSI file.
fn psi_full_avg60(text: &str) -> Option<f64> {
    let line = text.lines().find(|l| l.starts_with("full "))?;
    line.split_whitespace()
        .find_map(|w| w.strip_prefix("avg60="))?
        .parse()
        .ok()
}

/// The `full avg60` of `resource` under the PSI directory.
fn psi(dir: &Path, resource: &str) -> Option<f64> {
    std::fs::read_to_string(dir.join(resource))
        .ok()
        .and_then(|t| psi_full_avg60(&t))
}

/// The PSI directory the sentinel reads.
fn psi_dir(env: &Env) -> PathBuf {
    (env.getenv)("SPIRA_PSI_DIR")
        .unwrap_or_else(|| system_paths::PROC_PRESSURE.into())
        .into()
}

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
        io: psi(&psi_dir(env), "io"),
        held,
    };
    super::said(FACT, &seen)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(t0l32zy)]
    #[test]
    fn psi_reads_the_full_avg60_of_each_resource_and_an_absent_one_is_none() {
        let dir = testkit::TempDir::new("source-pressure-psi");
        std::fs::write(
            dir.path().join("io"),
            "some avg10=1.00 avg60=2.00 avg300=3.00 total=9\nfull avg10=4.00 avg60=12.50 avg300=6.00 total=9\n",
        )
        .unwrap();
        assert_eq!(psi(dir.path(), "io"), Some(12.5));
        assert_eq!(psi(dir.path(), "memory"), None);
    }
}
