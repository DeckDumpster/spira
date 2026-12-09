//! The `store.changed` source: the store's one watch, held as a socket on the scheduler's loop.
//! Each answer it applies becomes a memory-only event naming the keys that changed; applying runs
//! on the offload pool, and no thread belongs to the source.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use reconciler_engine::decision::{decision_of, Decision};
use runtime::host::Submit;
use runtime::sources::{on_pool, Running, Source};
use runtime::StoreChanged as Body;
use spira_store::lc_call::{
    as_task, call_wait, connect_failure, encode_request, Fail, LcError, ReplyHead,
};
use store_view::{Polled, Projection, RETRY};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::mpsc;

use crate::store::ChangeTable;

pub const NAME: &str = "store.changed";
const SECTIONS: &str = "telemetry/sections/";
const TASK: &str = "store-watch";

pub struct StoreChanged {
    pub views: Arc<Projection>,
    pub table: Arc<ChangeTable>,
    pub socket: PathBuf,
}

impl Source for StoreChanged {
    fn name(&self) -> &str {
        NAME
    }

    fn run(self: Box<Self>, tx: mpsc::Sender<Submit>) -> Running {
        Box::pin(watch(self.views, self.table, self.socket, tx))
    }
}

/// The sections the store holds, as the tasks last decided from them.
type Held = Arc<Mutex<BTreeMap<String, Decision>>>;

/// What an answer's section writes decide: the keys every write of which carried nothing new, and what each key then holds.
#[derive(Default)]
struct Judged {
    unmoved: Vec<String>,
    held: BTreeMap<String, Option<Decision>>,
}

fn judge(answer: &str, held: &BTreeMap<String, Decision>) -> Judged {
    let Ok(watch) = serde_json::from_str::<serde_json::Value>(answer) else {
        return Judged::default();
    };
    let mut out = Judged::default();
    let mut moved: BTreeMap<String, bool> = BTreeMap::new();
    for e in watch["events"].as_array().into_iter().flatten() {
        let Some(key) = e["key"].as_str().filter(|k| k.starts_with(SECTIONS)) else {
            continue;
        };
        let now = e
            .get("value")
            .filter(|v| !v.is_null())
            .and_then(|v| decision_of(&v["data"]));
        let before = out
            .held
            .get(key)
            .cloned()
            .unwrap_or_else(|| held.get(key).cloned());
        let this = match (&now, &before) {
            (Some(n), Some(b)) => n.moves(b),
            _ => true,
        };
        *moved.entry(key.to_string()).or_default() |= this;
        out.held.insert(key.to_string(), now);
    }
    out.unmoved = moved
        .into_iter()
        .filter(|(_, m)| !m)
        .map(|(k, _)| k)
        .collect();
    out
}

enum Prev {
    First,
    Answer(Option<Result<String, LcError>>),
}

struct Step {
    polled: Option<Result<Polled, LcError>>,
    argv: Option<Vec<String>>,
    judged: Judged,
}

/// A quiet answer is applied here, with no pool job: it moves a revision and reads nothing.
async fn step(views: &Arc<Projection>, held: &Held, prev: Prev) -> Result<Step, String> {
    if let Prev::Answer(Some(Ok(text))) = &prev {
        if let Some(polled) = views.apply_quiet(text) {
            return Ok(Step {
                polled: Some(Ok(polled)),
                argv: views.watch_argv(),
                judged: Judged::default(),
            });
        }
    }
    let (views, held, prev) = (
        views.clone(),
        held.clone(),
        Arc::new(Mutex::new(Some(prev))),
    );
    let done = on_pool(
        NAME,
        Arc::new(move || {
            let prev = prev
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take()
                .expect("a step runs once");
            as_task(TASK, || {
                let (polled, judged) = match prev {
                    Prev::First => (None, Judged::default()),
                    Prev::Answer(from) => {
                        let judged = match &from {
                            Some(Ok(text)) => {
                                judge(text, &held.lock().unwrap_or_else(|e| e.into_inner()))
                            }
                            _ => Judged::default(),
                        };
                        (Some(views.apply_watch(from)), judged)
                    }
                };
                Step {
                    polled,
                    argv: views.watch_argv(),
                    judged,
                }
            })
        }),
    )
    .await;
    done.map_err(|e| e.to_string())
}

fn into_error(f: Fail) -> LcError {
    match f {
        Fail::NotRunning(m) => LcError::NotRunning(m),
        f => LcError::Fault(f.into_text()),
    }
}

async fn exchange(socket: &Path, argv: &[String]) -> Result<String, LcError> {
    let wait = call_wait(argv);
    let call = async {
        let stream = UnixStream::connect(socket)
            .await
            .map_err(|e| into_error(connect_failure(socket, &e)))?; // loop-safe: tokio's non-blocking socket
        let request = encode_request(argv, None, Some(TASK), None).map_err(into_error)?;
        let (read, mut write) = stream.into_split();
        let lost = |why: &str| {
            LcError::Fault(format!("cannot tell: the lifecycle service took the request but its reply was lost ({why})"))
        };
        write.write_all(&request).await.map_err(|_| lost("write"))?;
        let mut reader = BufReader::with_capacity(1 << 20, read);
        let mut head = String::new();
        if !matches!(reader.read_line(&mut head).await, Ok(n) if n > 0) {
            return Err(lost("no reply"));
        }
        let head = ReplyHead::parse(&head).map_err(into_error)?;
        let mut body = vec![0u8; head.body_len()];
        reader
            .read_exact(&mut body)
            .await
            .map_err(|_| lost("truncated reply"))?;
        head.reply(body).map_err(into_error)?.into_answer()
    };
    match tokio::time::timeout(wait, call).await {
        Ok(answer) => answer,
        Err(_) => Err(LcError::Fault(format!(
            "cannot tell: no answer on {} within {}s",
            socket.display(),
            wait.as_secs()
        ))),
    }
}

/// Whether the source goes on: false once the host's channel has closed.
async fn observe(
    polled: &Polled,
    judged: Judged,
    held: &Held,
    table: &ChangeTable,
    tx: &mpsc::Sender<Submit>,
    announced: &mut Option<u64>,
) -> bool {
    let (rev, body) = match polled {
        Polled::Quiet { rev } => {
            table.settle(*rev);
            return true;
        }
        Polled::Applied { through, keys } => {
            let mut held = held.lock().unwrap_or_else(|e| e.into_inner()); // loop-safe: a map update, never held across an await
            for (key, decision) in judged.held {
                match decision {
                    Some(d) => held.insert(key, d),
                    None => held.remove(&key),
                };
            }
            let unmoved = judged
                .unmoved
                .into_iter()
                .filter(|k| keys.contains(k))
                .collect();
            (
                *through,
                Body {
                    rev: *through,
                    keys: keys.clone(),
                    reload: false,
                    after: *announced,
                    unmoved,
                },
            )
        }
        Polled::Reloaded { rev } => {
            held.lock().unwrap_or_else(|e| e.into_inner()).clear(); // loop-safe: a map clear, never held across an await
            (
                *rev,
                Body {
                    rev: *rev,
                    keys: Vec::new(),
                    reload: true,
                    after: *announced,
                    unmoved: vec![],
                },
            )
        }
    };
    table.set(rev);
    *announced = Some(rev);
    tx.send(body.submit()).await.is_ok()
}

/// Runs until `tx` closes. A watch is sent only after the last answer is applied and its event
/// sent, so a full channel holds the next watch back and it resumes from the revision held.
async fn watch(
    views: Arc<Projection>,
    table: Arc<ChangeTable>,
    socket: PathBuf,
    tx: mpsc::Sender<Submit>,
) {
    let _watching = views.hold_watching();
    let mut prev = Prev::First;
    let mut announced = None;
    let held = Held::default();
    // Views loaded before this source ran are said once: what moved while stopped is in them.
    if let Some(rev) = views.loaded_rev() {
        let loaded = Polled::Reloaded { rev };
        if !observe(
            &loaded,
            Judged::default(),
            &held,
            &table,
            &tx,
            &mut announced,
        )
        .await
        {
            return;
        }
    }
    loop {
        let Step {
            polled,
            argv,
            judged,
        } = match step(&views, &held, prev).await {
            Ok(step) => step,
            Err(why) => {
                prev = Prev::Answer(Some(Err(LcError::Fault(format!(
                    "the store views' step failed: {why}"
                )))));
                let _ = on_pool(
                    NAME,
                    Arc::new(move || eprintln!("spira-runtime: source {NAME}: {why}")),
                )
                .await;
                continue;
            }
        };
        match polled {
            Some(Ok(polled)) => {
                if !observe(&polled, judged, &held, &table, &tx, &mut announced).await {
                    return;
                }
            }
            Some(Err(_)) => {
                tokio::select! {
                    _ = tx.closed() => return,
                    _ = tokio::time::sleep(RETRY) => {} // clock-safe: paces a retry of a store that did not answer on the source's own task
                }
            }
            None => {}
        }
        prev = Prev::Answer(match argv {
            None => None,
            Some(argv) => Some(tokio::select! {
                _ = tx.closed() => return,
                answer = exchange(&socket, &argv) => answer,
            }),
        });
    }
}

