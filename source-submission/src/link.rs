//! The program's end of its socket: what it writes to the scheduler, replies and events alike, and
//! the answers it waits for to the events it asked to have journaled.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use runtime::event::EventKind;
use runtime::programs::{Journaled, Published, Response};
use tokio::io::AsyncWriteExt;
use tokio::net::unix::OwnedWriteHalf;
use tokio::sync::{oneshot, Mutex as AsyncMutex};
use tokio::time::timeout;

type Heard = oneshot::Sender<Result<(), String>>;

pub struct Link {
    write: AsyncMutex<OwnedWriteHalf>,
    waiting: Mutex<HashMap<u64, Heard>>,
    events: AtomicU64,
    io: Duration,
}

impl Link {
    pub fn new(write: OwnedWriteHalf, io: Duration) -> Link {
        Link {
            write: AsyncMutex::new(write),
            waiting: Mutex::default(),
            events: AtomicU64::new(1),
            io,
        }
    }

    async fn line(&self, text: String) -> Result<(), String> {
        let wrote = timeout(self.io, async {
            let mut w = self.write.lock().await;
            w.write_all(text.as_bytes()).await?;
            w.write_all(b"\n").await?;
            w.flush().await
        })
        .await;
        match wrote {
            Ok(Ok(())) => Ok(()),
            Ok(Err(e)) => Err(format!("the scheduler cannot be written to: {e}")),
            Err(_) => Err("the scheduler did not take the line in time".into()),
        }
    }

    pub async fn reply(&self, response: &Response) {
        if let Ok(text) = serde_json::to_string(response) {
            let _ = self.line(text).await;
        }
    }

    /// Says `kind` to the scheduler. With `wait`, returns once the scheduler has journaled it, or
    /// why it has not by `within`; without, once the line is written.
    pub async fn publish(
        &self,
        id: &str,
        stream: &str,
        kind: EventKind,
        wait: bool,
        within: Duration,
    ) -> Result<(), String> {
        let event = self.events.fetch_add(1, Ordering::Relaxed);
        let heard = wait.then(|| {
            let (tx, rx) = oneshot::channel();
            self.waiting
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(event, tx);
            rx
        });
        let published = Published {
            event,
            id: id.into(),
            stream: stream.into(),
            tag: kind.tag,
            body: kind.body,
            wait,
        };
        let text = serde_json::to_string(&serde_json::json!({ "published": published }))
            .map_err(|e| e.to_string())?;
        let wrote = self.line(text).await;
        let outcome = match (wrote, heard) {
            (Err(e), _) => Err(e),
            (Ok(()), None) => Ok(()),
            (Ok(()), Some(rx)) => match timeout(within, rx).await {
                Ok(Ok(r)) => r,
                Ok(Err(_)) => Err("the scheduler is gone".into()),
                Err(_) => Err("the scheduler did not journal the event in time".into()),
            },
        };
        self.waiting
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&event);
        outcome
    }

    /// The scheduler's word on an event that waited.
    pub fn journaled(&self, j: Journaled) {
        let heard = self
            .waiting
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&j.event);
        if let Some(heard) = heard {
            let _ = heard.send(j.err.map_or(Ok(()), Err));
        }
    }
}
