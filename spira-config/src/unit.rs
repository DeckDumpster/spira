//! Unit names (wave4-decomposition.md row C7 "deps / units"; bead sp-wqj3o, "wave 4.10:
//! small conf.sh families") — `conf.sh`'s own `spira_unit`, ported so every caller that
//! queries or restarts a unit agrees on which name to address rather than drifting into two
//! formulas. `spira_unit`'s own scar (sp-smbq0,
//! 2026-09-09): strand.sh and doctor.sh addressed units by their un-suffixed plain name
//! while the running units on a post-migration box carried the instance suffix
//! (`spira-sentinel-prod.timer`), which made strand.sh report "sentinel timer: inactive"
//! while the sentinel was firing every two minutes.
//!
//! `resolve_unit` is side-effecting (it queries systemd), so — like
//! [`crate::env_bootstrap`] — it does not live in [`crate::resolve`], which stays a pure function of its [`crate::resolve::ResolveInput`].

use std::process::Stdio;

/// The one system-level lifecycle unit: not instance-suffixed, it runs as its own Unix user.
pub const LC_SYSTEM_SERVICE: &str = "spira-lc.service";

/// The system-level process-start counter: not instance-suffixed, one per machine.
pub const PROC_STARTS_SYSTEM_SERVICE: &str = "spira-proc-starts.service";

/// The installed name of a spira unit: `spira-<base>-<instance>.<kind>`, the form
/// `install` writes. An empty `instance` defaults to `"prod"`.
pub fn unit_name(base: &str, kind: &str, instance: &str) -> String {
    let inst = if instance.is_empty() {
        "prod"
    } else {
        instance
    };
    format!("spira-{base}-{inst}.{kind}")
}

/// The installed names of the timers `install`'s manifest ships.
pub fn shipped_timers() -> [String; 2] {
    ["lc-backup.timer".into(), "lc-backup-drill.timer".into()]
}

/// `spira_unit <base> <kind> <instance> <systemctl>` -> the unit name this installation
/// actually has loaded, or `"?"` when neither form is known to systemd
/// (law-absence-needs-a-positive-control: a unit that cannot be found must not be queried
/// for health, which would report "inactive" about an unrelated subject). Tries the
/// instance-qualified form first (`spira-<base>-<instance>.<kind>`); falls back to the
/// plain form (`spira-<base>.<kind>`) only when the qualified one is neither enabled nor
/// active. An empty `instance` makes the qualified form IDENTICAL to the plain one —
/// matching bash's `${SPIRA_INSTANCE:+-$SPIRA_INSTANCE}` (no default here, unlike
/// [`unit_name`]'s), so the two systemctl queries below collapse to one.
pub fn resolve_unit(base: &str, kind: &str, instance: &str, systemctl: &str) -> String {
    let qualified = if instance.is_empty() {
        format!("spira-{base}.{kind}")
    } else {
        format!("spira-{base}-{instance}.{kind}")
    };
    let plain = format!("spira-{base}.{kind}");
    if loaded(systemctl, &qualified) {
        qualified
    } else if loaded(systemctl, &plain) {
        plain
    } else {
        "?".to_string()
    }
}

/// `systemctl --user is-enabled <unit> || systemctl --user is-active <unit>` — a unit is
/// "known" the moment either check exits 0, exactly as bash's own `if ... || ...; then`
/// reads it. Neither subcommand's stdout is read; only the exit status matters.
fn loaded(systemctl: &str, unit: &str) -> bool {
    let ok = |args: &[&str]| -> bool {
        crate::bounded::bounded(systemctl)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    };
    ok(&["--user", "is-enabled", unit]) || ok(&["--user", "is-active", unit])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(twwjen2)]
    #[test]
    fn unit_name_carries_the_instance_suffix() {
        assert_eq!(
            unit_name("submission", "service", "prod"),
            "spira-submission-prod.service"
        );
        assert_eq!(
            unit_name("submission", "service", "test"),
            "spira-submission-test.service"
        );
        assert_eq!(unit_name("loom", "service", ""), "spira-loom-prod.service");
    }
}
