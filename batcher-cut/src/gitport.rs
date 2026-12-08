//! The process port: where every child this crate starts is started. Production runs the command
//! it built; a unit test installs a [`Fake`] (or [`FakeGit`], for git alone) on its own thread
//! and answers instead, so what the crate decides from a program's answers is tested with no
//! process.

use std::cell::RefCell;
use std::ffi::OsStr;
use std::io::{self, Write};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Output};
use std::rc::Rc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use spira_config::bounded::{Bounded, BoundedChild, Counted, Runnable};

/// A command whose words the port can read, and which it can start.
pub trait Argv: Runnable {
    /// The program, then its arguments.
    fn argv(&self) -> Vec<String>;
    /// The variables set on the command itself.
    fn set_vars(&self) -> Vec<(String, String)>;
    fn start_real(&mut self) -> io::Result<Child>;
}

fn words<'a>(program: &'a OsStr, args: impl Iterator<Item = &'a OsStr>) -> Vec<String> {
    std::iter::once(program)
        .chain(args)
        .map(|w| w.to_string_lossy().into_owned())
        .collect()
}

fn set<'a>(vars: impl Iterator<Item = (&'a OsStr, Option<&'a OsStr>)>) -> Vec<(String, String)> {
    vars.filter_map(|(k, v)| {
        Some((
            k.to_string_lossy().into_owned(),
            v?.to_string_lossy().into_owned(),
        ))
    })
    .collect()
}

impl Argv for Command {
    fn argv(&self) -> Vec<String> {
        words(self.get_program(), self.get_args())
    }
    fn set_vars(&self) -> Vec<(String, String)> {
        set(self.get_envs())
    }
    fn start_real(&mut self) -> io::Result<Child> {
        Ok(Child(Kind::Real(self.counted().spawn()?)))
    }
}

impl Argv for Bounded {
    fn argv(&self) -> Vec<String> {
        words(self.get_program(), self.get_args())
    }
    fn set_vars(&self) -> Vec<(String, String)> {
        set(self.get_envs())
    }
    fn start_real(&mut self) -> io::Result<Child> {
        Ok(Child(Kind::Bounded(self.spawn()?)))
    }
}

/// One start: the program's file name, git's `-C` directory, the words after the program (for
/// git, after `-C` and any `-c` settings), the variables set on the command, and its stdin.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Call {
    pub program: String,
    pub dir: PathBuf,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub stdin: Vec<u8>,
}

impl Call {
    /// The words joined by spaces, for a fake to match on.
    pub fn line(&self) -> String {
        self.args.join(" ")
    }

    pub fn var(&self, name: &str) -> Option<&str> {
        self.env
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
}

/// `Ok` is exit 0 with that stdout; `Err` is a non-zero exit with that stderr. For [`start`],
/// `Ok` is a child left running and `Err` a start that failed.
pub type Answer = Result<String, String>;

type Script = Box<dyn Fn(&Call) -> Option<Answer>>;

struct State {
    script: Script,
    calls: RefCell<Vec<Call>>,
    children: RefCell<Vec<FakeChild>>,
}

thread_local! {
    static FAKE: RefCell<Option<Rc<State>>> = const { RefCell::new(None) };
}

/// Scripted programs, in force on the installing thread until dropped.
pub struct Fake(Rc<State>);

impl Fake {
    /// A call `script` answers with `None` panics: an unscripted call must never pass.
    pub fn install(script: impl Fn(&Call) -> Option<Answer> + 'static) -> Fake {
        let state = Rc::new(State {
            script: Box::new(script),
            calls: RefCell::default(),
            children: RefCell::default(),
        });
        let before = FAKE.with(|f| f.replace(Some(state.clone())));
        assert!(
            before.is_none(),
            "a Fake is already installed on this thread"
        );
        Fake(state)
    }

    pub fn calls(&self) -> Vec<Call> {
        self.0.calls.borrow().clone()
    }

    pub fn calls_to(&self, program: &str) -> Vec<Call> {
        self.0
            .calls
            .borrow()
            .iter()
            .filter(|c| c.program == program)
            .cloned()
            .collect()
    }

    pub fn lines(&self) -> Vec<String> {
        self.0.calls.borrow().iter().map(Call::line).collect()
    }

    /// The children [`start`] left running, in start order.
    pub fn children(&self) -> Vec<FakeChild> {
        self.0.children.borrow().clone()
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        FAKE.with(|f| f.replace(None));
    }
}

/// A [`Fake`] for git alone: a start of any other program is unscripted.
pub struct FakeGit(Fake);

impl FakeGit {
    pub fn install(script: impl Fn(&Call) -> Option<Answer> + 'static) -> FakeGit {
        FakeGit(Fake::install(move |c| {
            if c.program == "git" {
                script(c)
            } else {
                None
            }
        }))
    }
}

impl std::ops::Deref for FakeGit {
    type Target = Fake;
    fn deref(&self) -> &Fake {
        &self.0
    }
}

/// A started fake: it runs until the test, or whoever waits on or signals it, ends it.
#[derive(Clone, Debug)]
pub struct FakeChild(Arc<FakeState>);

#[derive(Debug)]
struct FakeState {
    id: u32,
    code: Mutex<Option<i32>>,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

impl FakeChild {
    fn new(code: Option<i32>, stdout: String, stderr: String) -> FakeChild {
        static NEXT: AtomicU32 = AtomicU32::new(1);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        FakeChild(Arc::new(FakeState {
            id,
            code: Mutex::new(code),
            stdout: stdout.into_bytes(),
            stderr: stderr.into_bytes(),
        }))
    }

    pub fn id(&self) -> u32 {
        self.0.id
    }

    /// Ends it with `code`; one already ended keeps the code it has.
    pub fn exit(&self, code: i32) {
        self.0.code.lock().unwrap().get_or_insert(code);
    }

    pub fn exit_code(&self) -> Option<i32> {
        *self.0.code.lock().unwrap()
    }

    fn status(code: i32) -> ExitStatus {
        ExitStatus::from_raw(code << 8)
    }

    /// A wait on one still running is its release: exit 0.
    fn wait(&self) -> ExitStatus {
        Self::status(*self.0.code.lock().unwrap().get_or_insert(0))
    }
}

/// A started child, real or fake.
pub struct Child(Kind);

enum Kind {
    Real(std::process::Child),
    Bounded(BoundedChild),
    Fake(FakeChild),
}

impl Child {
    pub fn id(&self) -> u32 {
        match &self.0 {
            Kind::Real(c) => c.id(),
            Kind::Bounded(c) => c.id(),
            Kind::Fake(c) => c.id(),
        }
    }

    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        match &mut self.0 {
            Kind::Real(c) => c.try_wait(),
            Kind::Bounded(c) => c.try_wait(),
            Kind::Fake(c) => Ok(c.exit_code().map(FakeChild::status)),
        }
    }

    pub fn wait(&mut self) -> io::Result<ExitStatus> {
        match &mut self.0 {
            Kind::Real(c) => c.wait(),
            Kind::Bounded(c) => c.wait(),
            Kind::Fake(c) => Ok(c.wait()),
        }
    }

    pub fn wait_with_output(self) -> io::Result<Output> {
        match self.0 {
            Kind::Real(c) => c.wait_with_output(),
            Kind::Bounded(c) => c.wait_with_output(),
            Kind::Fake(c) => Ok(Output {
                status: c.wait(),
                stdout: c.0.stdout.clone(),
                stderr: c.0.stderr.clone(),
            }),
        }
    }

    pub fn kill(&mut self) -> io::Result<()> {
        match &mut self.0 {
            Kind::Real(c) => c.kill(),
            Kind::Bounded(c) => c.kill(),
            Kind::Fake(c) => {
                c.exit(128 + libc::SIGKILL);
                Ok(())
            }
        }
    }

    /// SIGTERM. Only for a child not yet reaped: a fake's id is no process's, so it is never
    /// handed to kill(2).
    pub fn terminate(&mut self) {
        match &self.0 {
            Kind::Fake(c) => c.exit(128 + libc::SIGTERM),
            _ => {
                // SAFETY: kill(2) on our own child's pid, which we have not reaped yet.
                let _ = unsafe { libc::kill(self.id() as libc::pid_t, libc::SIGTERM) };
            }
        }
    }

    /// For a child whose stdout and stderr go to files: a fake writes its answer there, as the
    /// real child writes its own.
    pub fn answer_into(&self, out: &Path, err: &Path) -> io::Result<()> {
        if let Kind::Fake(c) = &self.0 {
            std::fs::write(out, &c.0.stdout)?;
            std::fs::write(err, &c.0.stderr)?;
        }
        Ok(())
    }
}

fn parse(argv: &[String]) -> Option<Call> {
    let (program, mut rest) = argv.split_first()?;
    let program = Path::new(program)
        .file_name()?
        .to_string_lossy()
        .into_owned();
    let mut dir = PathBuf::new();
    if program == "git" {
        while let [flag, value, tail @ ..] = rest {
            match flag.as_str() {
                "-C" => dir = value.into(),
                "-c" => {}
                _ => break,
            }
            rest = tail;
        }
    }
    Some(Call {
        program,
        dir,
        args: rest.to_vec(),
        ..Call::default()
    })
}

/// The installed fake's answer to `cmd`, recorded with what it was fed; `None` when no fake is
/// installed.
fn faked(cmd: &impl Argv, stdin: &[u8]) -> Option<(Rc<State>, Answer)> {
    let state = FAKE.with(|f| f.borrow().clone())?;
    let mut call = parse(&cmd.argv())?;
    call.env = cmd.set_vars();
    call.stdin = stdin.to_vec();
    state.calls.borrow_mut().push(call.clone());
    let answer = (state.script)(&call).unwrap_or_else(|| {
        panic!(
            "Fake: unscripted {} call in {}: {}",
            call.program,
            call.dir.display(),
            call.line()
        )
    });
    Some((state, answer))
}

/// An `Err` starting with this is a non-zero exit with the rest on stdout.
pub const ON_STDOUT: &str = "stdout:";

fn ended(answer: Answer) -> FakeChild {
    match answer {
        Ok(out) => FakeChild::new(Some(0), out, String::new()),
        Err(out) if out.starts_with(ON_STDOUT) => {
            FakeChild::new(Some(1), out[ON_STDOUT.len()..].to_string(), String::new())
        }
        Err(err) => FakeChild::new(Some(1), String::new(), err),
    }
}

pub fn output(cmd: &mut impl Argv) -> io::Result<Output> {
    match faked(cmd, b"") {
        Some((_, answer)) => Child(Kind::Fake(ended(answer))).wait_with_output(),
        None => cmd.output(),
    }
}

pub fn status(cmd: &mut impl Argv) -> io::Result<ExitStatus> {
    match faked(cmd, b"") {
        Some((_, answer)) => Ok(ended(answer).wait()),
        None => cmd.status(),
    }
}

/// Starts `cmd` and leaves it running.
pub fn start(cmd: &mut impl Argv) -> io::Result<Child> {
    match faked(cmd, b"") {
        Some((_, Err(e))) => Err(io::Error::other(e)),
        Some((state, Ok(_))) => {
            let child = FakeChild::new(None, String::new(), String::new());
            state.children.borrow_mut().push(child.clone());
            Ok(Child(Kind::Fake(child)))
        }
        None => cmd.start_real(),
    }
}

/// Starts `cmd`, whose stdin the caller has set to a pipe, writes `stdin` to it and closes it.
/// The write's result is the caller's to judge: a child may exit without reading. A fake has
/// already run to its answer.
pub fn start_fed(cmd: &mut impl Argv, stdin: &[u8]) -> io::Result<(Child, io::Result<()>)> {
    if let Some((_, answer)) = faked(cmd, stdin) {
        return Ok((Child(Kind::Fake(ended(answer))), Ok(())));
    }
    let mut child = cmd.start_real()?;
    let pipe: Option<Box<dyn Write>> = match &mut child.0 {
        Kind::Real(c) => c.stdin.take().map(|p| Box::new(p) as Box<dyn Write>),
        Kind::Bounded(c) => c.stdin.take().map(|p| Box::new(p) as Box<dyn Write>),
        Kind::Fake(_) => None,
    };
    let fed = match pipe {
        Some(mut p) => p.write_all(stdin),
        None => Err(io::Error::other("no stdin")),
    };
    Ok((child, fed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(td36l80)]
    #[test]
    fn a_fake_is_handed_the_directory_and_the_words_past_the_global_flags() {
        let git = FakeGit::install(|c| (c.line() == "rev-parse HEAD").then(|| Ok("abc\n".into())));
        let o =
            output(Command::new("git").args(["-C", "w", "-c", "user.name=t", "rev-parse", "HEAD"]))
                .unwrap();
        assert!(o.status.success());
        assert_eq!(o.stdout, b"abc\n");
        assert_eq!(
            git.calls(),
            [Call {
                program: "git".into(),
                dir: "w".into(),
                args: vec!["rev-parse".into(), "HEAD".into()],
                ..Call::default()
            }]
        );
    }

    #[test_id(t1ibozr)]
    #[test]
    #[should_panic(expected = "unscripted git call")]
    fn an_unscripted_call_never_passes() {
        let _git = FakeGit::install(|_| None);
        let _ = status(Command::new("git").arg("push"));
    }

    #[test_id(t7dmkxb)]
    #[test]
    fn a_fake_records_and_answers_any_program_with_what_it_was_fed() {
        let port = Fake::install(|c| (c.program == "queue").then(|| Ok("pr=1\n".into())));
        let mut cmd = Command::new("bin/queue");
        cmd.args(["batch", "open"]).env("K", "v");
        let (child, fed) = start_fed(&mut cmd, b"the body").unwrap();
        fed.unwrap();
        assert_eq!(child.wait_with_output().unwrap().stdout, b"pr=1\n");
        let want = Call {
            program: "queue".into(),
            args: vec!["batch".into(), "open".into()],
            env: vec![("K".into(), "v".into())],
            stdin: b"the body".to_vec(),
            ..Call::default()
        };
        assert_eq!(port.calls(), [want]);
    }

    #[test_id(t8c4589)]
    #[test]
    #[should_panic(expected = "unscripted tsd-write call")]
    fn an_unscripted_call_to_another_program_never_passes() {
        let _port = Fake::install(|_| None);
        let _ = status(Command::new("tsd-write").arg("--family"));
    }
}
