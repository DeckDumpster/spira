//! The scheduler's real sources (design S9): what submits events to the host from outside it.
//! Each runs as a future under `runtime::sources::Sources::start`, none owns a thread, and each
//! is refused under virtual time, where a `ScriptedSource` stands in. The event shapes and contracts live beside
//! the cockpit tiers in family G (`tasks::g`, which re-exports this module); the real reads
//! live here.
//!
//! | Source | Backend | Module |
//! |---|---|---|
//! | `mail.arrived` | inotify on Linux, a directory listing elsewhere ([`watch`]) | [`mail`] |
//! | `unit.ran` | the unit manager's completions: systemd over D-Bus, or the host's `ProcessUnits` | [`units`] |
//! | `submission` | `spira-submission`'s SMTP listener and sessions as tasks on the loop, delivering through the `mail` crate | [`smtp`] |
//! | `store.changed` | the store's `watch` feed, a socket on the scheduler's loop that keeps the in-process store views current | [`store_changed`] |
//! | `ctx.status` | inotify on the status line's session records; dormant unless this instance writes the cockpit | [`ctx_status`] |
//! | `file.changed` | inotify on every file and directory a task row declares ([`files`]) | [`files`] |
//! | `forge.changed` | a loopback HTTP listener for signed GitHub App deliveries; dormant while its port or secret file is empty; reads GitHub's delivery log on start and when Funnel returns ([`forge_catchup`]) | [`forge_hook`] |
//! | `funnel.state` | `tailscaled`'s LocalAPI notification stream, judged for whether Funnel forwards `/github` to the listener; dormant with the listener; a task holds the condition ([`funnel`]) | [`funnel`] |
//! | `margin.changed` | a long-poll held open on the Margin reader's change feed; dormant while `SPIRA_MARGIN_URL` is empty | [`margin_changed`] |
//! | `topic.changed` | one MQTT subscription to the broker for every filter a task row declares; dormant while none does | [`topic`] |

use std::path::PathBuf;
use std::sync::Arc;

use runtime::ports::Clock;
use runtime::sources::Sources;
use runtime::units::UnitCompletions;

use crate::tasks::g::mail_arrived::MailArrived;
use crate::tasks::g::submission::Submission;

pub mod ctx_status;
pub mod files;
pub mod forge_catchup;
pub mod forge_hook;
pub mod funnel;
pub mod mail;
pub mod margin_changed;
pub mod smtp;
pub mod store_changed;
pub mod topic;
pub mod units;
pub mod watch;

/// Every config key [`real`] reads, so `check-config` (through `Settings::keys`) checks them.
pub const KEYS: &[&str] = &[
    "SPIRA_MAIL_READERS",
    "SPIRA_MAIL",
    "SPIRA_SUBMISSION_ADDR",
    "SPIRA_SUBMISSION_PORT",
    "SPIRA_SUBMISSION_CERT",
    "SPIRA_SUBMISSION_KEY",
    "SPIRA_SUBMISSION_PASSWORD_FILE",
    "SPIRA_SUBMISSION_USER",
    "SPIRA_SUBMISSION_FROM",
    "SPIRA_SUBMISSION_RCPT_DOMAIN",
    "SPIRA_RUN",
    "SPIRA_BROKER_SOCKET",
    "SPIRA_FORGE_HOOK_PORT",
    "SPIRA_FORGE_HOOK_MAX_BYTES",
    "SPIRA_FORGE_HOOK_IO_SECS",
    "SPIRA_FORGE_HOOK_MAX_CONNS",
    "SPIRA_FORGE_HOOK_SECRET_FILE",
    "SPIRA_FORGE_HOOK_FUNNEL_PORT",
    "SPIRA_TAILSCALE_SOCKET",
    "SPIRA_GH_API",
    "SPIRA_GH_APP_ID",
    "SPIRA_GH_APP_KEY",
    "SPIRA_MARGIN_URL",
    "SPIRA_MARGIN_TOKEN_FILE",
    "SPIRA_CTX_WARN",
    "SPIRA_CTX_HIGH",
    "SPIRA_CTX_LIMIT",
    "SPIRA_TOKEN_PROJECTS",
    "SPIRA_CTX_IDLE",
    crate::tasks::g::cockpit::WRITE_KEY,
];

/// The real sources, from pinned config read once here: the registered mailboxes
/// (`SPIRA_MAIL_READERS` under `SPIRA_MAIL`), the unit manager's completions (`completions`, the
/// same instance the host's `unit.*` effects run on), and the submission listener (dormant when
/// `SPIRA_SUBMISSION_ADDR` or its certificate settings are empty), and, when the store views
/// were installed at boot, the watch that keeps them current (`store.changed`), and the status line's
/// status files (`ctx.status`, in `ctx_status_dir`), and the watch over the `declared` files (`file.changed`) and the subscription to
/// the `declared` topics (`topic.changed`).
pub fn real(
    cfg: &dyn Fn(&str) -> Result<String, String>,
    completions: Arc<dyn UnitCompletions>,
    clock: Arc<dyn Clock>,
    store: Option<crate::StoreViews>,
    ctx_status_dir: PathBuf,
    declared: (Vec<PathBuf>, Vec<String>),
    forge: forge_hook::Admit,
) -> Result<Sources, String> {
    let mut s = Sources::default();
    let (declared_files, declared_topics) = declared;
    let mailboxes = mail::mailboxes(
        &cfg("SPIRA_MAIL_READERS")?,
        &PathBuf::from(cfg("SPIRA_MAIL")?),
    );
    s.register(Box::new(MailArrived { mailboxes }))
        .map_err(|e| e.to_string())?;
    s.register(Box::new(units::over(completions, clock.clone())))
        .map_err(|e| e.to_string())?;
    let (addr, port) = match spira_submission::Config::from_values(cfg)? {
        Some(c) => (c.addr.to_string(), c.port),
        None => (String::new(), 0),
    };
    s.register(Box::new(Submission { addr, port }))
        .map_err(|e| e.to_string())?;
    if let Some((views, table, socket)) = store {
        s.register(Box::new(store_changed::StoreChanged {
            views,
            table,
            socket,
        }))
        .map_err(|e| e.to_string())?;
    }
    s.register(Box::new(ctx_status::CtxStatus::configured(
        cfg,
        ctx_status_dir,
    )?))
    .map_err(|e| e.to_string())?;
    s.register(Box::new(margin_changed::MarginChanged::configured(cfg)?))
        .map_err(|e| e.to_string())?;
    s.register(Box::new(files::FileChanges {
        declared: declared_files,
        content_only: vec![],
    }))
    .map_err(|e| e.to_string())?;
    s.register(Box::new(topic::TopicSource::configured(
        cfg,
        declared_topics,
    )?))
    .map_err(|e| e.to_string())?;
    s.register(Box::new(forge_hook::ForgeHook::configured(
        cfg,
        forge,
        clock.clone(),
    )?))
    .map_err(|e| e.to_string())?;
    s.register(Box::new(funnel::Funnel::configured(cfg)?))
        .map_err(|e| e.to_string())?;
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use runtime::ports::VirtualClock;
    use runtime::units::ScriptedUnits;

    #[test_id(tfqz0sr)]
    #[test]
    fn the_real_set_names_all_eight_with_store_views_and_seven_without_and_refuses_virtual_time() {
        let clock = Arc::new(VirtualClock::new(0));
        let cfg = |k: &str| -> Result<String, String> {
            Ok(match k {
                "SPIRA_MAIL_READERS" => "concierge=".into(),
                "SPIRA_MAIL" => "m".into(),
                "SPIRA_FORGE_HOOK_MAX_BYTES"
                | "SPIRA_FORGE_HOOK_IO_SECS"
                | "SPIRA_FORGE_HOOK_MAX_CONNS"
                | "SPIRA_FORGE_HOOK_FUNNEL_PORT" => "1".into(),
                "SPIRA_CTX_WARN" | "SPIRA_CTX_HIGH" | "SPIRA_CTX_LIMIT" | "SPIRA_CTX_IDLE" => {
                    "1".into()
                }
                _ => String::new(),
            })
        };
        let units = || Arc::new(ScriptedUnits::new(clock.clone()));
        let s = real(
            &cfg,
            units(),
            Arc::new(runtime::ports::WallClock),
            None,
            PathBuf::new(),
            (vec![], vec![]),
            Default::default(),
        )
        .unwrap();
        assert_eq!(
            s.names(),
            [
                "mail.arrived",
                "unit.ran",
                "submission",
                "ctx.status",
                "margin.changed",
                "file.changed",
                "topic.changed",
                "forge.changed",
                "funnel.state"
            ]
        );
        let views = Arc::new(store_view::Projection::new(
            spira_store::lc_call::LcClient::socket("no-such-socket"),
            std::time::Duration::from_secs(1),
            Arc::new(std::time::Instant::now),
        ));
        let s = real(
            &cfg,
            units(),
            Arc::new(runtime::ports::WallClock),
            Some((
                views,
                Arc::new(crate::store::ChangeTable::default()),
                "no-such-socket".into(),
            )),
            PathBuf::new(),
            (vec![], vec![]),
            Default::default(),
        )
        .unwrap();
        assert_eq!(
            s.names(),
            [
                "mail.arrived",
                "unit.ran",
                "submission",
                "store.changed",
                "ctx.status",
                "margin.changed",
                "file.changed",
                "topic.changed",
                "forge.changed",
                "funnel.state"
            ]
        );
        let err = s
            .into_scripted()
            .err()
            .expect("real sources are refused under virtual time");
        assert!(
            [
                "mail.arrived",
                "unit.ran",
                "submission",
                "store.changed",
                "ctx.status",
                "margin.changed",
                "file.changed",
                "topic.changed",
                "forge.changed",
                "funnel.state"
            ]
            .iter()
            .all(|n| err.0.contains(n)),
            "{err}"
        );
    }

    #[test_id(t9p33pf)]
    #[test]
    fn an_unresolvable_key_refuses_the_set_naming_it() {
        let cfg = |k: &str| -> Result<String, String> { Err(format!("{k} is not set")) };
        let units = Arc::new(ScriptedUnits::new(Arc::new(VirtualClock::new(0))));
        let err = real(
            &cfg,
            units,
            Arc::new(runtime::ports::WallClock),
            None,
            PathBuf::new(),
            (vec![], vec![]),
            Default::default(),
        )
        .err()
        .unwrap();
        assert!(err.contains("SPIRA_MAIL_READERS"), "{err}");
    }
}
