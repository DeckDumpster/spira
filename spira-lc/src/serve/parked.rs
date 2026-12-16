//! Filings recorded while their repo's contract check was unsettled. Each is made once, by the
//! check's own thread, when the verdict settles; `filing-await` holds a caller until then.

use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use bead::verdicts::{take_unsettled, Pending};
use spira_store::lc_call::{parked_token, FILING_AWAIT_VERB, LOST_FILING_MESSAGE, WATCH_HOLD_MS};

use super::{Request, Work};
use crate::callers::Answer;
use crate::CANNOT_TELL;

/// Filings remembered: far past a burst, so an answer is there for whoever comes for it.
const KEPT: usize = 1_024;

struct Filing {
    token: String,
    request: Request,
    answer: Option<Answer>,
}

struct State {
    filings: std::collections::VecDeque<Filing>,
    /// The last token's number, begun from the clock so no restart hands out one again.
    recorded: u128,
    stopping: bool,
}

impl Default for State {
    fn default() -> Self {
        State {
            filings: Default::default(),
            recorded: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos()),
            stopping: false,
        }
    }
}

#[derive(Default)]
pub(crate) struct Parked {
    state: Mutex<State>,
    changed: Condvar,
}

fn same(a: &Request, b: &Request) -> bool {
    a.argv == b.argv && a.stdin == b.stdin && a.caller == b.caller
}

fn held(token: &str, why: String) -> Answer {
    Answer {
        code: CANNOT_TELL,
        stdout: format!("{token}\n"),
        stderr: why,
        // Not the request's answer: a send of it again is answered from here.
        rejudge: true,
        ..Default::default()
    }
}

fn recorded(token: &str, pending_on: &str) -> Answer {
    held(
        &format!("parked {token}"),
        format!("spira-lc: {pending_on} is still running; the filing is recorded and is made when the verdict settles (`spira-lc {FILING_AWAIT_VERB} {token}`)\n"),
    )
}

/// The answer for a filing this process does not, or will no longer, hold.
fn lost(token: &str) -> Answer {
    Answer {
        code: CANNOT_TELL,
        stderr: format!("cannot tell: {FILING_AWAIT_VERB}: {LOST_FILING_MESSAGE} as {token}, so nothing says it was made; look it up by title, then file it again\n"),
        rejudge: true,
        ..Default::default()
    }
}

fn check_of(p: &Pending) -> String {
    let at = p.state.as_ref().map(|s| s.at()).unwrap_or_default();
    format!("the contract check for {}{at}", p.repo)
}

impl Parked {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The answer to a send of a request already recorded here: that it is still recorded, or,
    /// for a resend of one that was filed, the bead's. A refused one is judged again.
    fn replayed(&self, req: &Request) -> Option<Answer> {
        let state = self.lock();
        let found = state.filings.iter().find(|f| {
            let resent = req.request_id.is_some() && f.request.request_id == req.request_id;
            match &f.answer {
                Some(ans) => resent && ans.code == 0,
                None => resent || same(&f.request, req),
            }
        })?;
        Some(
            found
                .answer
                .clone()
                .unwrap_or_else(|| recorded(&found.token, "its contract check")),
        )
    }

    /// Records `request` to be made by `work` when `pending` settles.
    fn park(self: &Arc<Self>, request: Request, pending: Pending, work: Work) -> Answer {
        let token = {
            let mut state = self.lock();
            if let Some(f) = state
                .filings
                .iter()
                .find(|f| f.answer.is_none() && same(&f.request, &request))
            {
                return recorded(&f.token, &check_of(&pending));
            }
            state.recorded += 1;
            let token = format!("wf-{}", state.recorded);
            state.filings.push_back(Filing {
                token: token.clone(),
                request: request.clone(),
                answer: None,
            });
            while state.filings.len() > KEPT && state.filings[0].answer.is_some() {
                state.filings.pop_front();
            }
            token
        };
        let answer = recorded(&token, &check_of(&pending));
        self.make_when_settled(token, request, pending, work);
        answer
    }

    fn make_when_settled(
        self: &Arc<Self>,
        token: String,
        request: Request,
        pending: Pending,
        work: Work,
    ) {
        let parked = self.clone();
        let waited = pending.clone();
        waited.on_settle(move |settled| {
            let _ = take_unsettled();
            let ans = pending.replaying(settled, || {
                let _request =
                    crate::control::served::client_request_scoped(request.request_id.clone());
                work(request.clone())
            });
            match take_unsettled() {
                // The landing ref moved while it waited: the new commit has its own check.
                Some(next) => parked.make_when_settled(token, request, next, work),
                None => parked.made(&token, ans),
            }
        });
    }

    fn made(&self, token: &str, ans: Answer) {
        eprintln!(
            "spira-lc serve: recorded filing {token} was answered (exit {}): {}",
            ans.code,
            ans.stderr.trim()
        );
        let mut state = self.lock();
        if let Some(f) = state.filings.iter_mut().find(|f| f.token == token) {
            f.answer = Some(ans);
        }
        self.changed.notify_all();
    }

    /// `filing-await <token> [--wait-ms N]`.
    fn await_answer(&self, argv: &[String]) -> Answer {
        let Some(token) = argv
            .get(1)
            .filter(|t| parked_token(&format!("parked {t}")).is_some())
        else {
            return Answer::out(
                CANNOT_TELL,
                format!("usage: {FILING_AWAIT_VERB} <wf-n> [--wait-ms N]"),
            );
        };
        let hold =
            spira_store::lc_call::wait_ms(argv).map_or(WATCH_HOLD_MS, |ms| ms.min(WATCH_HOLD_MS));
        let unmade = |s: &mut State| {
            !s.stopping
                && s.filings
                    .iter()
                    .any(|f| &f.token == token && f.answer.is_none())
        };
        let (state, _) = self
            .changed
            .wait_timeout_while(self.lock(), Duration::from_millis(hold), unmade)
            .unwrap_or_else(|e| e.into_inner());
        match state.filings.iter().find(|f| &f.token == token) {
            Some(Filing {
                answer: Some(ans), ..
            }) => ans.clone(),
            Some(_) if !state.stopping => recorded(token, "its contract check"),
            _ => lost(token),
        }
    }

    /// Ends every held wait, so a stopping service does not drain for the length of one.
    pub(crate) fn end_all(&self) {
        self.lock().stopping = true;
        self.changed.notify_all();
    }
}

/// `work`, with a filing whose contract check is unsettled recorded in `parked` instead of
/// refused.
pub(crate) fn parking(work: Work, parked: Arc<Parked>) -> Work {
    Arc::new(move |req: Request| {
        if req.argv.first().is_some_and(|v| v == FILING_AWAIT_VERB) {
            return parked.await_answer(&req.argv);
        }
        if let Some(ans) = parked.replayed(&req) {
            return ans;
        }
        let _ = take_unsettled();
        let ans = work(req.clone());
        match take_unsettled() {
            Some(pending) => parked.park(req, pending, work.clone()),
            None => ans,
        }
    })
}

/// [`parking`] for a process with no service to hold the filing: `run` waits out its check here.
pub(crate) fn settle_here(run: &mut dyn FnMut() -> Answer) -> Answer {
    let _ = take_unsettled();
    let mut ans = run();
    while let Some(pending) = take_unsettled() {
        let (tx, rx) = std::sync::mpsc::channel();
        pending.on_settle(move |settled| {
            let _ = tx.send(settled);
        });
        // The check is bounded and always settles; a dropped sender is a check that never will.
        let Ok(settled) = rx.recv() else {
            break;
        };
        ans = pending.replaying(settled, &mut *run);
    }
    ans
}
