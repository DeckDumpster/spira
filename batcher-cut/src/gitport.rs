//! The git port: where this crate's git commands are executed. Production runs the command it
//! built; a unit test installs a [`FakeGit`] on its own thread and answers instead, so what the
//! crate decides from git's answers is tested with no process.

use std::cell::RefCell;
use std::ffi::OsStr;
use std::io;
use std::os::unix::process::ExitStatusExt;
use std::path::PathBuf;
use std::process::{Command, ExitStatus, Output};
use std::rc::Rc;

use spira_config::bounded::{Bounded, Runnable};

/// A command whose words the port can read before it runs.
pub trait Argv: Runnable {
    fn argv(&self) -> Vec<String>;
}

fn words<'a>(program: &'a OsStr, args: impl Iterator<Item = &'a OsStr>) -> Vec<String> {
    std::iter::once(program).chain(args).map(|w| w.to_string_lossy().into_owned()).collect()
}

impl Argv for Command {
    fn argv(&self) -> Vec<String> {
        words(self.get_program(), self.get_args())
    }
}

impl Argv for Bounded {
    fn argv(&self) -> Vec<String> {
        words(self.get_program(), self.get_args())
    }
}

/// One git call: the `-C` directory, and the words after it and any `-c` settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Call {
    pub dir: PathBuf,
    pub args: Vec<String>,
}

impl Call {
    /// The words joined by spaces, for a fake to match on.
    pub fn line(&self) -> String {
        self.args.join(" ")
    }
}

/// `Ok` is exit 0 with that stdout; `Err` is a non-zero exit with that stderr.
pub type Answer = Result<String, String>;

type Script = Box<dyn Fn(&Call) -> Option<Answer>>;

struct State {
    script: Script,
    calls: RefCell<Vec<Call>>,
}

thread_local! {
    static FAKE: RefCell<Option<Rc<State>>> = const { RefCell::new(None) };
}

/// A scripted git, in force on the installing thread until dropped.
pub struct FakeGit(Rc<State>);

impl FakeGit {
    /// A call `script` answers with `None` panics: an unscripted call must never pass.
    pub fn install(script: impl Fn(&Call) -> Option<Answer> + 'static) -> FakeGit {
        let state = Rc::new(State { script: Box::new(script), calls: RefCell::default() });
        let before = FAKE.with(|f| f.replace(Some(state.clone())));
        assert!(before.is_none(), "a FakeGit is already installed on this thread");
        FakeGit(state)
    }

    pub fn calls(&self) -> Vec<Call> {
        self.0.calls.borrow().clone()
    }

    pub fn lines(&self) -> Vec<String> {
        self.0.calls.borrow().iter().map(Call::line).collect()
    }
}

impl Drop for FakeGit {
    fn drop(&mut self) {
        FAKE.with(|f| f.replace(None));
    }
}

fn parse(argv: &[String]) -> Option<Call> {
    let mut rest = argv.strip_prefix(&["git".to_string()])?;
    let mut dir = PathBuf::new();
    while let [flag, value, tail @ ..] = rest {
        match flag.as_str() {
            "-C" => dir = value.into(),
            "-c" => {}
            _ => break,
        }
        rest = tail;
    }
    Some(Call { dir, args: rest.to_vec() })
}

/// The installed fake's answer to `cmd`; `None` when no fake is installed or `cmd` is not git.
fn faked(cmd: &impl Argv) -> Option<Output> {
    let state = FAKE.with(|f| f.borrow().clone())?;
    let call = parse(&cmd.argv())?;
    state.calls.borrow_mut().push(call.clone());
    let answer = (state.script)(&call).unwrap_or_else(|| panic!("FakeGit: unscripted git call in {}: {}", call.dir.display(), call.line()));
    let (code, stdout, stderr) = match answer {
        Ok(out) => (0, out, String::new()),
        Err(err) => (1, String::new(), err),
    };
    Some(Output { status: ExitStatus::from_raw(code << 8), stdout: stdout.into_bytes(), stderr: stderr.into_bytes() })
}

/// Before a git command fed on stdin, which the port cannot answer: under a fake it must not
/// reach real git.
pub fn refuse_under_fake(what: &str) {
    assert!(FAKE.with(|f| f.borrow().is_none()), "FakeGit: git {what} is fed on stdin and cannot be faked");
}

pub fn output(cmd: &mut impl Argv) -> io::Result<Output> {
    match faked(cmd) {
        Some(o) => Ok(o),
        None => cmd.output(),
    }
}

pub fn status(cmd: &mut impl Argv) -> io::Result<ExitStatus> {
    match faked(cmd) {
        Some(o) => Ok(o.status),
        None => cmd.status(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(td36l80)]
    #[test]
    fn a_fake_is_handed_the_directory_and_the_words_past_the_global_flags() {
        let git = FakeGit::install(|c| (c.line() == "rev-parse HEAD").then(|| Ok("abc\n".into())));
        let o = output(Command::new("git").args(["-C", "w", "-c", "user.name=t", "rev-parse", "HEAD"])).unwrap();
        assert!(o.status.success());
        assert_eq!(o.stdout, b"abc\n");
        assert_eq!(git.calls(), [Call { dir: "w".into(), args: vec!["rev-parse".into(), "HEAD".into()] }]);
    }

    #[test_id(t1ibozr)]
    #[test]
    #[should_panic(expected = "unscripted git call")]
    fn an_unscripted_call_never_passes() {
        let _git = FakeGit::install(|_| None);
        let _ = status(Command::new("git").arg("push"));
    }
}
