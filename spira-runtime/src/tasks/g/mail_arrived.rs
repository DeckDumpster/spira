//! The real `mail.arrived` source: one watch per registered mailbox directory, over the event
//! shape `tasks_cockpit::mail_arrived` defines.

pub use tasks_cockpit::mail_arrived::*;

use std::path::PathBuf;

use runtime::host::Submit;
use runtime::sources::{Running, Source};
use tokio::sync::mpsc;

/// The real source: one watch per registered mailbox directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MailArrived {
    pub mailboxes: Vec<(String, PathBuf)>,
}

impl Source for MailArrived {
    fn name(&self) -> &str {
        NAME
    }

    fn run(self: Box<Self>, tx: mpsc::Sender<Submit>) -> Running {
        Box::pin(async move {
            if tx.is_closed() {
                return;
            }
            match crate::sources::watch::platform() {
                Ok(watch) => crate::sources::mail::run(&self.mailboxes, watch, tx).await,
                Err(e) => {
                    let _ = runtime::sources::on_pool(
                        NAME,
                        std::sync::Arc::new(move || eprintln!("spira-runtime: source {NAME}: {e}")),
                    )
                    .await;
                }
            }
        })
    }
}
