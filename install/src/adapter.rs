//! While the host names a deployment adapter, the adapter owns the unit files: the writers in
//! this crate leave the unit directory alone and say who installs units instead.

use std::path::PathBuf;

pub const INSTALLER: &str = "`release activate <sha>`";

/// The adapter `value` (`SPIRA_DEPLOY_ADAPTER`) names; `Err` names the key when it is not an
/// executable path.
pub fn owner(value: &str) -> Result<Option<PathBuf>, String> {
    release::deploy::adapter_path(value)
}

/// The line `writer` prints in place of writing units, when an adapter owns them.
pub fn aside(writer: &str, value: &str) -> Result<Option<String>, String> {
    Ok(owner(value)?.map(|a| {
        format!(
            "{writer}: the deployment adapter {} owns the units; nothing written here, {INSTALLER} installs them",
            a.display()
        )
    }))
}

/// Refuses `writer`, which installs units, when an adapter owns them.
pub fn refuse(writer: &str, value: &str) -> Result<(), String> {
    match aside(writer, value)? {
        Some(line) => Err(line),
        None => Ok(()),
    }
}
