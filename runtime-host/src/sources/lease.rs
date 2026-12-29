//! `lease.held`: asks lc-serve whether this installation holds the active-installation lease and
//! submits a `scheduler.lease` event each time the answer changes.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use runtime::event::{HALT_STREAM, SCHEDULER_LEASE};
use runtime::host::Submit;
use runtime::sources::{on_pool, Running, Source};
use runtime::EventKind;
use spira_store::lc_call::LcClient;
use tokio::sync::mpsc;

pub const NAME: &str = "lease.held";

const EVERY: Duration = Duration::from_secs(5);
/// What is left of the lease when the hold begins: the next ask would come after it ran out.
const MARGIN_SECS: u64 = 2 * EVERY.as_secs();

/// What the answers so far say.
#[derive(Default)]
struct Held {
    /// How long the last yes holds, for while lc-serve does not answer.
    until: Option<Instant>,
    said: Option<String>,
}

impl Held {
    /// The event body to submit for `answer` (exit code and text) heard at `now`, if it changed:
    /// empty to work, else why not.
    fn hear(&mut self, answer: Result<(i32, String), String>, now: Instant) -> Option<String> {
        let why = match answer {
            Ok((0, said)) => {
                let secs: u64 = said
                    .trim()
                    .strip_prefix("held ")
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0);
                self.until =
                    (secs > MARGIN_SECS).then(|| now + Duration::from_secs(secs - MARGIN_SECS));
                match self.until {
                    Some(_) => String::new(),
                    None => "the lease is running out".into(),
                }
            }
            // lc-serve answered no.
            Ok((spira_store::lc_call::REFUSED, said)) => {
                self.until = None;
                said.trim().to_string()
            }
            // No answer: the last yes stands until it runs out.
            Ok((_, said)) | Err(said) => match self.until {
                Some(until) if now < until => String::new(),
                _ => format!("lc-serve does not say the lease is held: {}", said.trim()),
            },
        };
        let changed = self
            .said
            .as_ref()
            .is_none_or(|said| said.is_empty() != why.is_empty());
        changed.then(|| {
            self.said = Some(why.clone());
            why
        })
    }
}

pub struct LeaseHeld {
    client: LcClient,
}

impl LeaseHeld {
    pub fn on(lc_socket: &Path) -> LeaseHeld {
        LeaseHeld {
            client: LcClient::socket(lc_socket).at_most(EVERY),
        }
    }
}

impl Source for LeaseHeld {
    fn name(&self) -> &str {
        NAME
    }

    fn run(self: Box<Self>, tx: mpsc::Sender<Submit>) -> Running {
        Box::pin(async move {
            let mut held = Held::default();
            let mut sent = 0u64;
            while !tx.is_closed() {
                let client = self.client.clone();
                let asked = Arc::new(move || {
                    client
                        .call(&["lease", "status"])
                        .map(|r| (r.code, r.out))
                        .map_err(|e| e.to_string())
                });
                let answer = on_pool(NAME, asked)
                    .await
                    .unwrap_or_else(|e| Err(e.to_string()));
                if let Some(why) = held.hear(answer, Instant::now()) {
                    let line = match why.as_str() {
                        "" => "the lease is held; work effects run".to_string(),
                        why => format!("work effects are held without the lease: {why}"),
                    };
                    // loop-safe: runs on the offload pool
                    let said = Arc::new(move || eprintln!("spira-runtime: {line}"));
                    let _ = on_pool(NAME, said).await;
                    sent += 1;
                    let id = format!("{NAME}/{sent}");
                    let kind = EventKind::new(SCHEDULER_LEASE, &why);
                    if tx.send(Submit::new(&id, HALT_STREAM, kind)).await.is_err() {
                        return;
                    }
                }
                tokio::time::sleep(EVERY).await;
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tlsh0ld)]
    #[test]
    fn the_hold_follows_the_answers_and_a_silent_lc_serve_only_runs_the_last_yes_out() {
        let t0 = Instant::now();
        let at = |secs| t0 + Duration::from_secs(secs);
        let mut held = Held::default();
        let silent = || Err("no socket".to_string());

        assert!(held.hear(silent(), at(0)).is_some_and(|w| !w.is_empty()));
        assert_eq!(
            held.hear(Ok((0, "held 100".into())), at(1)),
            Some("".into())
        );
        assert_eq!(held.hear(silent(), at(50)), None, "the yes still stands");
        assert!(held.hear(silent(), at(95)).is_some_and(|w| !w.is_empty()));
        assert_eq!(
            held.hear(Ok((0, "held 480".into())), at(99)),
            Some("".into())
        );
        let no = Ok((
            spira_store::lc_call::REFUSED,
            "refused: another holds it".into(),
        ));
        assert_eq!(
            held.hear(no, at(100)),
            Some("refused: another holds it".into())
        );
        assert_eq!(held.hear(silent(), at(101)), None);
        assert_eq!(held.hear(Ok((0, "held 5".into())), at(102)), None);
    }
}
