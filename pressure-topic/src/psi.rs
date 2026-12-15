//! The `/proc/pressure/<resource>` readings the pressure topic and the host section take.

/// The `full avg300` of a `/proc/pressure/<resource>` file.
pub fn psi_full_avg300(text: &str) -> Option<f64> {
    let line = text.lines().find(|l| l.starts_with("full "))?;
    line.split_whitespace()
        .find_map(|w| w.strip_prefix("avg300="))?
        .parse()
        .ok()
}

/// The `full avg60` of a `/proc/pressure/<resource>` file.
pub fn psi_full_avg60(text: &str) -> Option<f64> {
    let line = text.lines().find(|l| l.starts_with("full "))?;
    line.split_whitespace()
        .find_map(|w| w.strip_prefix("avg60="))?
        .parse()
        .ok()
}

/// The `some avg300` of a `/proc/pressure/<resource>` file.
pub fn psi_some_avg300(text: &str) -> Option<f64> {
    let line = text.lines().find(|l| l.starts_with("some "))?;
    line.split_whitespace()
        .find_map(|w| w.strip_prefix("avg300="))?
        .parse()
        .ok()
}
