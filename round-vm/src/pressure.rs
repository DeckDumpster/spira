//! The host's pressure readings, recorded with a round's placement and never judged.

pub const PSI_IO: &str = system_paths::PSI_IO;

/// The `field=` of the `kind` (`some` or `full`) line of a PSI body.
pub fn parse_psi(text: &str, kind: &str, field: &str) -> Option<f64> {
    let line = text
        .lines()
        .find(|l| l.split_whitespace().next() == Some(kind))?;
    let prefix = format!("{field}=");
    line.split_whitespace()
        .find_map(|f| f.strip_prefix(prefix.as_str()))
        .and_then(|v| v.parse().ok())
}

/// The host's `/proc/meminfo` text; empty when it cannot be read.
pub fn meminfo() -> String {
    std::fs::read_to_string(format!("{}/meminfo", system_paths::PROC)).unwrap_or_default()
}

pub fn read_psi(path: &str, kind: &str, field: &str) -> Option<f64> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|t| parse_psi(&t, kind, field))
}

/// A pressure reading: the kernel's own `avg300`, its five-minute average.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pressure {
    pub value: f64,
}

impl std::fmt::Display for Pressure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "avg300 {:.1}", self.value)
    }
}

/// The host's io `full` and cpu `some` pressure.
pub fn host_load() -> HostLoad {
    host_load_with(
        read_psi(PSI_IO, "full", "avg300"),
        read_psi(PSI_CPU, "some", "avg300"),
    )
}

pub fn host_load_with(io_avg300: Option<f64>, cpu_avg300: Option<f64>) -> HostLoad {
    HostLoad {
        io_full: io_avg300.map(|value| Pressure { value }),
        cpu_some: cpu_avg300.map(|value| Pressure { value }),
    }
}

pub const PSI_CPU: &str = system_paths::PSI_CPU;

/// The host's pressure as read when a round is placed on it: recorded, never judged.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct HostLoad {
    pub io_full: Option<Pressure>,
    pub cpu_some: Option<Pressure>,
}

#[cfg(test)]
mod tests {
    use super::*;

    const PSI: &str = "some avg10=1.00 avg60=2.00 avg300=3.00 total=10\nfull avg10=0.50 avg60=41.25 avg300=9.00 total=5\n";

    #[test_id(t0uhznp)]
    #[test]
    fn psi_reads_the_named_line_and_field() {
        assert_eq!(parse_psi(PSI, "full", "avg10"), Some(0.5));
        assert_eq!(parse_psi(PSI, "some", "avg300"), Some(3.0));
        assert_eq!(parse_psi("nonsense", "full", "avg10"), None);
    }
}
