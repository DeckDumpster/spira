//! The record of the binaries a pass built, and the install that trusts nothing else.

use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::ffi::CString;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// Written by [`stage_bins_fn`](crate::run) beside the staged binaries.
pub const MANIFEST_FILE: &str = "round-bins.json";
const SCHEMA: u32 = 1;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BinsManifest {
    pub schema: u32,
    /// The tree the pass tested.
    pub tree: String,
    pub executables: Vec<BuiltExe>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BuiltExe {
    pub name: String,
    pub sha256: String,
}

fn is_executable(p: &Path) -> bool {
    fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// The executables directly in `dir`.
pub(crate) fn executables(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .map(|e| e.path())
                .filter(|p| is_executable(p))
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

fn digest(path: &Path) -> io::Result<String> {
    let mut h = Sha256::new();
    io::copy(&mut fs::File::open(path)?, &mut h)?;
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// Why `path` is not the listed executable, or `None`.
fn differs(path: &Path, exe: &BuiltExe) -> Option<String> {
    let BuiltExe { name, sha256 } = exe;
    if !path.is_file() {
        return Some(format!("{name} is absent (listed sha256 {sha256})"));
    }
    if !is_executable(path) {
        return Some(format!("{name} is not executable (listed sha256 {sha256})"));
    }
    match digest(path) {
        Ok(d) if d == *sha256 => None,
        Ok(d) => Some(format!("{name}: listed sha256 {sha256}, fetched {d}")),
        Err(e) => Some(format!("{name}: cannot be read: {e}")),
    }
}

/// Accepts the collected directory only when it is exactly what the manifest of `tree` lists.
pub fn verify(pulled: &Path, tree: &str) -> Result<BinsManifest, String> {
    let text = fs::read_to_string(pulled.join(MANIFEST_FILE))
        .map_err(|e| format!("no readable {MANIFEST_FILE} came back with the binaries: {e}"))?;
    let manifest: BinsManifest =
        serde_json::from_str(&text).map_err(|e| format!("{MANIFEST_FILE} is malformed: {e}"))?;
    if manifest.schema != SCHEMA {
        return Err(format!(
            "{MANIFEST_FILE} is schema {}, and this release reads {SCHEMA}",
            manifest.schema
        ));
    }
    if manifest.tree != tree {
        return Err(format!(
            "{} {} in {MANIFEST_FILE} does not match expected {tree}",
            spira_config::cut_hold::TREE_MISMATCH,
            manifest.tree
        ));
    }
    if manifest.executables.is_empty() {
        return Err(format!("{MANIFEST_FILE} lists no executables"));
    }
    let mut listed = BTreeSet::new();
    let mut faults = Vec::new();
    for exe in &manifest.executables {
        let plain = Path::new(&exe.name).file_name() == Some(exe.name.as_ref());
        if !plain || exe.name == MANIFEST_FILE || !listed.insert(exe.name.as_str()) {
            return Err(format!(
                "{MANIFEST_FILE} is malformed: {:?} is not a distinct file name",
                exe.name
            ));
        }
        faults.extend(differs(&pulled.join(&exe.name), exe));
    }
    for p in executables(pulled) {
        let name = p.file_name().unwrap_or_default().to_string_lossy();
        if !listed.contains(name.as_ref()) {
            faults.push(format!("{name} is not listed in {MANIFEST_FILE}"));
        }
    }
    if faults.is_empty() {
        Ok(manifest)
    } else {
        Err(format!(
            "the binaries are not the ones built: {}",
            faults.join("; ")
        ))
    }
}

/// Hard-links everything under `from` into `to`, leaving out the executables at the top.
fn carry_over(from: &Path, to: &Path, top: bool) -> io::Result<()> {
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let (src, dst) = (entry.path(), to.join(entry.file_name()));
        let kind = entry.file_type()?;
        if top && is_executable(&src) {
            continue;
        }
        if kind.is_dir() {
            fs::create_dir(&dst)?;
            carry_over(&src, &dst, false)?;
            fs::set_permissions(&dst, entry.metadata()?.permissions())?;
        } else if kind.is_symlink() {
            std::os::unix::fs::symlink(fs::read_link(&src)?, &dst)?;
        } else {
            fs::hard_link(&src, &dst)?;
        }
    }
    Ok(())
}

fn exchange(a: &Path, b: &Path) -> io::Result<()> {
    let c = |p: &Path| CString::new(p.as_os_str().as_bytes()).map_err(io::Error::other);
    let (a, b) = (c(a)?, c(b)?);
    // SAFETY: both arguments are NUL-terminated strings that outlive the call.
    let rc = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            a.as_ptr(),
            libc::AT_FDCWD,
            b.as_ptr(),
            libc::RENAME_EXCHANGE,
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Makes the executables directly in `target` exactly the manifest's, in one step: the new
/// directory is assembled and checked beside it, then swapped for it. A failure leaves `target`
/// as it was.
pub fn replace_executables(
    pulled: &Path,
    manifest: &BinsManifest,
    target: &Path,
) -> Result<(), (PathBuf, io::Error)> {
    let target = match fs::canonicalize(target) {
        Ok(p) => p,
        Err(e) if e.kind() == io::ErrorKind::NotFound => target.to_path_buf(),
        Err(e) => return Err((target.to_path_buf(), e)),
    };
    let mut name = std::ffi::OsString::from(".");
    name.push(target.file_name().unwrap_or_default());
    name.push(".installing");
    let staging = target.with_file_name(&name);
    // One staging name, so a killed install's copy is removed by the next; the lock keeps a
    // second install off a live one.
    name.push(".lock");
    let lock = target.with_file_name(name);
    let held = lock
        .parent()
        .map_or(Ok(()), fs::create_dir_all)
        .and_then(|()| fs::File::create(&lock))
        .and_then(|f| f.lock().map(|()| f))
        .map_err(|e| (lock.clone(), e))?;
    let swapped = assemble(pulled, manifest, &target, &staging).and_then(|()| {
        let moved = if target.exists() {
            exchange(&staging, &target)
        } else {
            fs::rename(&staging, &target)
        };
        moved.map_err(|e| (target.clone(), e))
    });
    // The old directory after a swap, the unfinished one after a failure.
    if let Err(e) = fs::remove_dir_all(&staging) {
        if e.kind() != io::ErrorKind::NotFound {
            eprintln!("round-vm run: could not remove {}: {e}", staging.display());
        }
    }
    drop(held);
    swapped
}

fn assemble(
    pulled: &Path,
    manifest: &BinsManifest,
    target: &Path,
    staging: &Path,
) -> Result<(), (PathBuf, io::Error)> {
    let at = |p: &Path| {
        let p = p.to_path_buf();
        move |e| (p, e)
    };
    let _ = fs::remove_dir_all(staging);
    fs::create_dir(staging).map_err(at(staging))?;
    if target.exists() {
        carry_over(target, staging, true).map_err(at(staging))?;
    }
    for exe in &manifest.executables {
        let to = staging.join(&exe.name);
        // A carried-over file of this name shares its inode with the live one.
        let _ = fs::remove_file(&to);
        fs::copy(pulled.join(&exe.name), &to).map_err(at(&to))?;
        if let Some(why) = differs(&to, exe) {
            return Err((to, io::Error::other(why)));
        }
    }
    Ok(())
}
