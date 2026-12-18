//! A resident source program: one instance the scheduler keeps running, started again when it
//! ends, that may publish events unasked as well as answer messages. Both travel its one socket;
//! the scheduler alone decides where an event lands among its others, because the event is
//! submitted on the host's channel like any source's.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc as std_mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use runtime::event::EventKind;
use runtime::host::Submit;
use runtime::programs::{Journaled, Published, Reply, Request, Response};
use runtime::sources::{on_pool, Running, Source};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::unix::OwnedWriteHalf;
use tokio::net::UnixStream;
use tokio::sync::{mpsc, Mutex as AsyncMutex, Notify};
use tokio::task::JoinSet;
use tokio::time::{timeout, Instant};

use crate::programs::Wait;
use crate::programs::{Child, Spawn, Stop};

/// The wait before the first start again after the program ends, doubling to [`BACKOFF_CAP`] while
/// it keeps ending.
pub const BACKOFF_FIRST: Duration = Duration::from_secs(1);
pub const BACKOFF_CAP: Duration = Duration::from_secs(30);

/// How long the program is given to be seen to exit once its socket closed.
const EXIT_GRACE: Duration = Duration::from_millis(500);
/// How long a write to the program, or the journaling of its event, may take.
const IO_BOUND: Duration = Duration::from_millis(runtime::programs::DEADLINE_MAX_MS);

enum Live {
    Up,
    Down(Stop),
}

struct Call {
    request: Request,
    reply: std_mpsc::Sender<Result<String, String>>,
}

/// What the rest of the host sees of a resident program: whether it is up, and how to ask it.
pub struct Handle {
    program: String,
    live: Mutex<Live>,
    /// Told each time the program is found to have ended.
    stopped: Notify,
    busy: Mutex<usize>,
    calls: mpsc::UnboundedSender<Call>,
    ids: AtomicU64,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Handle {
    /// Its state as the status document lists it.
    pub fn state(&self) -> crate::programs::State {
        match (&*lock(&self.live), *lock(&self.busy)) {
            (_, n) if n > 0 => crate::programs::State::Running(n),
            (Live::Down(stop), _) => crate::programs::State::Stopped(stop.clone()),
            (Live::Up, _) => crate::programs::State::Waiting,
        }
    }

    /// Sends `m` and waits for the program's reply under its deadline on `wait`'s clock. A program
    /// that is not running fails the message naming it.
    pub(crate) fn ask(&self, m: &runtime::programs::Message, wait: &Wait<'_>) -> Reply {
        if let Live::Down(stop) = &*lock(&self.live) {
            return Reply::Failed(format!("{} is not running: {}", self.program, stop.how));
        }
        let (reply, answer) = std_mpsc::channel();
        let call = Call {
            request: Request {
                id: self.ids.fetch_add(1, Ordering::Relaxed),
                fact: m.fact.clone(),
                input: m.input.clone(),
                now_ms: m.now_ms,
                deadline_ms: m.deadline_ms,
                because: None,
            },
            reply,
        };
        if self.calls.send(call).is_err() {
            return Reply::Failed(format!("{} is not running: not hosted", self.program));
        }
        *lock(&self.busy) += 1;
        // waits-on: the program's reply, or its end; cap the message's deadline
        let deadline = Duration::from_millis(m.deadline_ms);
        let got = match wait.block_for(deadline) {
            Some(cap) => answer.recv_timeout(cap),
            None => answer
                .recv()
                .map_err(|_| std_mpsc::RecvTimeoutError::Disconnected),
        };
        let got = got.and_then(|reply| match wait.lapsed(deadline) {
            true => Err(std_mpsc::RecvTimeoutError::Timeout),
            false => Ok(reply),
        });
        *lock(&self.busy) -= 1;
        match got {
            Ok(Ok(ok)) => Reply::Answered(ok),
            Ok(Err(why)) => Reply::Failed(why),
            Err(_) => Reply::Failed(format!(
                "{} did not answer within {} ms (the deadline passed)",
                self.program, m.deadline_ms
            )),
        }
    }

    fn up(&self) {
        *lock(&self.live) = Live::Up;
    }

    fn down(&self, how: &str) {
        *lock(&self.live) = Live::Down(Stop {
            how: how.into(),
            at_ms: crate::programs::now_ms(),
        });
        self.stopped.notify_waiters();
    }
}

/// The source that keeps one program running and carries its events.
pub struct Resident {
    handle: Arc<Handle>,
    spawn: Arc<dyn Spawn>,
    start_fact: String,
    calls: mpsc::UnboundedReceiver<Call>,
    backoff: (Duration, Duration),
}

/// A resident program, as its handle and the source that supervises it.
pub fn resident(
    program: &str,
    start_fact: &str,
    spawn: Arc<dyn Spawn>,
    backoff: (Duration, Duration),
) -> (Arc<Handle>, Resident) {
    let (calls_tx, calls) = mpsc::unbounded_channel();
    let handle = Arc::new(Handle {
        program: program.into(),
        live: Mutex::new(Live::Up),
        stopped: Notify::new(),
        busy: Mutex::new(0),
        calls: calls_tx,
        ids: AtomicU64::new(1),
    });
    let source = Resident {
        handle: handle.clone(),
        spawn,
        start_fact: start_fact.into(),
        calls,
        backoff,
    };
    (handle, source)
}

/// How long to wait before starting again: `first`, doubling to `cap` while the program keeps
/// ending, and `first` again once an instance has run for as long as `cap`.
struct Backoff {
    first: Duration,
    cap: Duration,
    next: Duration,
}

impl Backoff {
    fn new((first, cap): (Duration, Duration)) -> Backoff {
        Backoff {
            first,
            cap,
            next: first,
        }
    }

    fn after_run(&mut self, ran: Duration) -> Duration {
        if ran >= self.cap {
            self.next = self.first;
        }
        let wait = self.next;
        self.next = (wait * 2).min(self.cap);
        wait
    }
}

type Pending = Arc<Mutex<HashMap<u64, std_mpsc::Sender<Result<String, String>>>>>;

impl Source for Resident {
    fn name(&self) -> &str {
        &self.handle.program
    }

    fn run(self: Box<Self>, tx: mpsc::Sender<Submit>) -> Running {
        Box::pin(self.supervise(tx))
    }
}

impl Resident {
    async fn supervise(mut self, tx: mpsc::Sender<Submit>) {
        let program = self.handle.program.clone();
        let mut backoff = Backoff::new(self.backoff);
        loop {
            while let Ok(call) = self.calls.try_recv() {
                let _ = call.reply.send(Err(format!("{program} is not running")));
            }
            if tx.is_closed() {
                return;
            }
            let began = Instant::now();
            let how = match self.spawn.start(&program) {
                Ok(started) => {
                    self.handle.up();
                    self.serve(started.socket, started.child, &tx).await
                }
                Err(why) => Some(format!("{program} could not be started: {why}")),
            };
            let Some(how) = how else { return };
            self.handle.down(&how);
            say(format!("spira-runtime: {program} ended: {how}")).await;
            let wait = backoff.after_run(began.elapsed());
            tokio::select! {
                _ = tokio::time::sleep(wait) => {} // clock-safe: paces the restart of a program that ended, on the source's own task
                _ = tx.closed() => return,
            }
        }
    }

    /// Serves one instance until it ends; how it ended, or `None` when the scheduler is stopping.
    async fn serve(
        &mut self,
        socket: std::os::unix::net::UnixStream,
        child: Box<dyn Child>,
        tx: &mpsc::Sender<Submit>,
    ) -> Option<String> {
        let program = self.handle.program.clone();
        let child = Arc::new(Mutex::new(Some(child)));
        let ended = |why: String| {
            let child = child.clone();
            async move {
                let status = on_pool(
                    "resident stop",
                    Arc::new(move || {
                        lock(&child)
                            .take()
                            .map_or_else(|| "gone".into(), |mut c| c.stop(EXIT_GRACE))
                    }),
                )
                .await
                .unwrap_or_default();
                Some(format!("{program} {why}: {status}"))
            }
        };
        let stream = socket
            .set_nonblocking(true)
            .and_then(|()| UnixStream::from_std(socket)); // loop-safe: adopts a descriptor, no I/O
        let Ok(stream) = stream else {
            return ended("socket unusable".into()).await;
        };
        let (read, write) = stream.into_split();
        let write = Arc::new(AsyncMutex::new(write));
        let pending: Pending = Arc::default();
        let mut lines = BufReader::new(read).lines();
        let mut events = JoinSet::new();
        let first = Call {
            request: Request {
                id: 0,
                fact: self.start_fact.clone(),
                input: String::new(),
                now_ms: crate::programs::now_ms(),
                deadline_ms: IO_BOUND.as_millis() as u64,
                because: None,
            },
            reply: std_mpsc::channel().0,
        };
        if !send(&write, &pending, first).await {
            return ended("exited".into()).await;
        }
        let why = loop {
            tokio::select! {
                _ = tx.closed() => return None,
                line = lines.next_line() => match line {
                    Ok(Some(line)) => {
                        if let Ok(r) = serde_json::from_str::<Response>(&line) {
                            let sent = lock(&pending).remove(&r.id);
                            if let Some(sent) = sent {
                                let _ = sent.send(match (r.ok, r.err) {
                                    (Some(ok), _) => Ok(ok),
                                    (None, err) => Err(format!("{}: {}", self.handle.program, err.unwrap_or_default())),
                                });
                            }
                        } else if let Ok(p) = serde_json::from_str::<PublishedLine>(&line) {
                            events.spawn(journal(p.published, tx.clone(), write.clone()));
                        }
                    }
                    _ => break "exited",
                },
                Some(call) = self.calls.recv() => {
                    if !send(&write, &pending, call).await {
                        break "exited";
                    }
                }
                Some(_) = events.join_next(), if !events.is_empty() => {}
            }
        };
        let gone = format!("{} exited", self.handle.program);
        for (_, sent) in lock(&pending).drain() {
            let _ = sent.send(Err(gone.clone()));
        }
        events.abort_all();
        ended(why.into()).await
    }
}

#[derive(serde::Deserialize)]
struct PublishedLine {
    published: Published,
}

/// Writes `call`'s request, remembering who hears the reply; `false` when the program cannot be written to.
async fn send(write: &Arc<AsyncMutex<OwnedWriteHalf>>, pending: &Pending, call: Call) -> bool {
    let Ok(line) = serde_json::to_string(&call.request) else {
        let _ = call.reply.send(Err("the message cannot be written".into()));
        return true;
    };
    lock(pending).insert(call.request.id, call.reply);
    let wrote = timeout(IO_BOUND, async {
        let mut w = write.lock().await;
        w.write_all(format!("{line}\n").as_bytes()).await?;
        w.flush().await
    })
    .await;
    matches!(wrote, Ok(Ok(())))
}

/// Submits one event of the program's and, when it waits, tells it whether it was journaled.
async fn journal(p: Published, tx: mpsc::Sender<Submit>, write: Arc<AsyncMutex<OwnedWriteHalf>>) {
    let kind = EventKind::new(&p.tag, &p.body);
    let (submit, heard) = if p.wait {
        let (s, rx) = Submit::with_reply(&p.id, &p.stream, kind);
        (s, Some(rx))
    } else {
        (Submit::new(&p.id, &p.stream, kind), None)
    };
    let sent = tx.send(submit).await;
    let Some(heard) = heard else { return };
    let err = match sent {
        Err(_) => Some("the scheduler is not taking submissions".to_string()),
        Ok(()) => match timeout(IO_BOUND, heard).await {
            Ok(Ok(Ok(()))) => None,
            Ok(Ok(Err(e))) => Some(e),
            Ok(Err(_)) => Some("the scheduler dropped the submission".into()),
            Err(_) => Some("the scheduler did not journal the submission in time".into()),
        },
    };
    let Ok(line) = serde_json::to_string(&Journaled {
        event: p.event,
        err,
    }) else {
        return;
    };
    let _ = timeout(IO_BOUND, async {
        let mut w = write.lock().await;
        w.write_all(format!("{line}\n").as_bytes()).await?;
        w.flush().await
    })
    .await;
}

async fn say(line: String) {
    let _ = on_pool(
        "source",
        Arc::new(move || eprintln!("{}", crate::stamped(&line))),
    )
    .await;
}

#[cfg(test)]
mod tests {

    use runtime::ports::{AlarmClock as _, Clock as _, WallClock};
    use runtime::programs::Message;

    use super::*;

    struct Ends(Arc<Mutex<Vec<Instant>>>, mpsc::UnboundedSender<()>);

    struct Gone;

    impl Child for Gone {
        fn exited(&mut self) -> Option<String> {
            Some("exit status: 1".into())
        }

        fn stop(&mut self, _: Duration) -> String {
            "exit status: 1".into()
        }
    }

    impl Spawn for Ends {
        fn start(&self, _: &str) -> Result<crate::programs::Started, String> {
            self.0.lock().unwrap().push(Instant::now());
            let _ = self.1.send(());
            let (ours, _theirs) =
                std::os::unix::net::UnixStream::pair().map_err(|e| e.to_string())?;
            Ok(crate::programs::Started {
                socket: ours,
                child: Box::new(Gone),
            })
        }
    }

    fn message() -> Message {
        Message {
            program: "source-fixture".into(),
            fact: "f".into(),
            input: String::new(),
            now_ms: 0,
            deadline_ms: 1_000,
        }
    }

    #[test_id(tr7p64e)]
    #[test]
    fn the_wait_before_a_start_again_doubles_from_1s_to_30s_and_begins_again_after_a_long_run() {
        let mut backoff = Backoff::new((BACKOFF_FIRST, BACKOFF_CAP));
        let waits: Vec<u64> = (0..8)
            .map(|_| backoff.after_run(Duration::ZERO).as_secs())
            .collect();
        assert_eq!(waits, [1, 2, 4, 8, 16, 30, 30, 30]);
        assert_eq!(backoff.after_run(BACKOFF_CAP).as_secs(), 1);
        assert_eq!(backoff.after_run(Duration::from_secs(29)).as_secs(), 2);
    }

    #[test_id(txj98si)]
    #[tokio::test(start_paused = true)]
    async fn a_supervised_program_that_ends_is_started_again_after_1s_then_2s_then_4s() {
        let starts = Arc::new(Mutex::new(vec![]));
        let (told, mut started) = mpsc::unbounded_channel();
        let (_, source) = resident(
            "source-fixture",
            "listen",
            Arc::new(Ends(starts.clone(), told)),
            (BACKOFF_FIRST, BACKOFF_CAP),
        );
        let (tx, rx) = mpsc::channel(1);
        let running = tokio::spawn(Box::new(source).run(tx));
        for _ in 0..4 {
            started.recv().await.expect("the supervisor starts it");
        }
        drop(rx);
        running.await.unwrap();
        let at = starts.lock().unwrap().clone();
        let gaps: Vec<u64> = at.windows(2).map(|w| (w[1] - w[0]).as_secs()).collect();
        assert_eq!(gaps, [1, 2, 4]);
    }

    #[test_id(tu2l93h)]
    #[tokio::test(start_paused = true)]
    async fn a_message_to_a_resident_program_that_is_down_fails_naming_it_at_once() {
        let starts = Arc::new(Mutex::new(vec![]));
        let (handle, source) = resident(
            "source-fixture",
            "listen",
            Arc::new(Ends(starts.clone(), mpsc::unbounded_channel().0)),
            (BACKOFF_FIRST, BACKOFF_CAP),
        );
        let (tx, _rx) = mpsc::channel(1);
        let stopped = handle.stopped.notified();
        let _running = tokio::spawn(Box::new(source).run(tx));
        // Real time: the program is stopped on a pool thread, which paused time would run past.
        tokio::select! {
            () = stopped => {}
            () = WallClock.reached(WallClock.now_ms() + 30_000) => {
                panic!("the supervisor never said the program ended")
            }
        }
        let asked = handle.clone();
        let reply = tokio::task::spawn_blocking(move || asked.ask(&message(), &Wait::begin(None)))
            .await
            .unwrap();
        let Reply::Failed(why) = reply else {
            panic!("a program that is down answers nothing")
        };
        assert!(
            why.contains("source-fixture") && why.contains("exit status: 1"),
            "{why}"
        );
    }
}
