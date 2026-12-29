//! What one program's test calls to show its cost grows with the beads being worked and nothing
//! else: a count of the file, folder and program calls the kernel is asked for, a history to
//! seed, and the shape the counts must have.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub file_opens: u64,
    pub file_checks: u64,
    pub folder_reads: u64,
    pub programs: u64,
}

impl Counts {
    fn classes(self) -> [(&'static str, u64); 4] {
        [
            ("file opens", self.file_opens),
            ("file checks", self.file_checks),
            ("folder reads", self.folder_reads),
            ("programs started", self.programs),
        ]
    }
}

#[derive(Default)]
struct Totals {
    file_opens: AtomicU64,
    file_checks: AtomicU64,
    folder_reads: AtomicU64,
    programs: AtomicU64,
}

enum Class {
    Open,
    Check,
    Folder,
    Program,
}

fn trapped() -> Vec<(libc::c_long, Class)> {
    let mut calls = vec![
        (libc::SYS_openat, Class::Open),
        (libc::SYS_openat2, Class::Open),
        (libc::SYS_newfstatat, Class::Check),
        (libc::SYS_statx, Class::Check),
        (libc::SYS_faccessat, Class::Check),
        (libc::SYS_faccessat2, Class::Check),
        (libc::SYS_readlinkat, Class::Check),
        (libc::SYS_getdents64, Class::Folder),
        (libc::SYS_execve, Class::Program),
        (libc::SYS_execveat, Class::Program),
    ];
    #[cfg(target_arch = "x86_64")]
    calls.extend([
        (libc::SYS_open, Class::Open),
        (libc::SYS_stat, Class::Check),
        (libc::SYS_lstat, Class::Check),
        (libc::SYS_access, Class::Check),
        (libc::SYS_readlink, Class::Check),
        (libc::SYS_getdents, Class::Folder),
    ]);
    calls
}

const RET_ALLOW: u32 = 0x7fff_0000;
const RET_USER_NOTIF: u32 = 0x7fc0_0000;
const SET_MODE_FILTER: libc::c_uint = 1;
const FLAG_NEW_LISTENER: libc::c_uint = 1 << 3;
const CONTINUE: u32 = 1;

const fn iowr(nr: u64, size: usize) -> u64 {
    (3 << 30) | ((size as u64) << 16) | (0x21 << 8) | nr
}

/// Traps this thread, and every thread and process it starts from now on, to the returned listener.
fn install() -> io::Result<libc::c_int> {
    let insn = |code: u32, jt: u8, jf: u8, k: u32| libc::sock_filter {
        code: code as u16,
        jt,
        jf,
        k,
    };
    let mut program = vec![insn(libc::BPF_LD | libc::BPF_W | libc::BPF_ABS, 0, 0, 0)];
    for (nr, _) in trapped() {
        program.push(insn(
            libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K,
            0,
            1,
            nr as u32,
        ));
        program.push(insn(libc::BPF_RET | libc::BPF_K, 0, 0, RET_USER_NOTIF));
    }
    program.push(insn(libc::BPF_RET | libc::BPF_K, 0, 0, RET_ALLOW));
    let prog = libc::sock_fprog {
        len: program.len() as u16,
        filter: program.as_mut_ptr(),
    };
    // SAFETY: takes no pointer; it only lets an unprivileged thread install a filter.
    if unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `prog` points at `program`, which outlives the call; the kernel copies it.
    let fd = unsafe {
        libc::syscall(
            libc::SYS_seccomp,
            SET_MODE_FILTER,
            FLAG_NEW_LISTENER,
            &prog as *const libc::sock_fprog,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(fd as libc::c_int)
}

/// Counts and lets through each trapped call, until nothing carries the filter. It makes no
/// trapped call and allocates nothing: a thread it holds may own the allocator.
fn serve(listener: libc::c_int, classes: &[(libc::c_long, Class)], totals: &Totals) {
    let recv = iowr(0, std::mem::size_of::<libc::seccomp_notif>());
    let send = iowr(1, std::mem::size_of::<libc::seccomp_notif_resp>());
    loop {
        let mut wait = libc::pollfd {
            fd: listener,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one pollfd this frame owns.
        if unsafe { libc::poll(&mut wait, 1, -1) } < 0 {
            continue;
        }
        if wait.revents & libc::POLLIN == 0 {
            break;
        }
        // SAFETY: plain data, which the kernel requires zeroed.
        let mut call: libc::seccomp_notif = unsafe { std::mem::zeroed() };
        // SAFETY: the request's size is that of `call`.
        if unsafe { libc::ioctl(listener, recv as _, &mut call) } != 0 {
            continue;
        }
        let nr = libc::c_long::from(call.data.nr);
        if let Some((_, class)) = classes.iter().find(|(n, _)| *n == nr) {
            let total = match class {
                Class::Open => &totals.file_opens,
                Class::Check => &totals.file_checks,
                Class::Folder => &totals.folder_reads,
                Class::Program => &totals.programs,
            };
            total.fetch_add(1, Ordering::SeqCst);
        }
        let mut answer = libc::seccomp_notif_resp {
            id: call.id,
            val: 0,
            error: 0,
            flags: CONTINUE,
        };
        // SAFETY: the request's size is that of `answer`.
        unsafe { libc::ioctl(listener, send as _, &mut answer) };
    }
    // SAFETY: the listener is this thread's alone.
    unsafe { libc::close(listener) };
}

/// Runs `f` on a thread of its own and counts what it asks the kernel for, its threads and the
/// programs it starts included.
pub fn count<T: Send>(f: impl FnOnce() -> T + Send) -> (T, Counts) {
    let totals = Arc::new(Totals::default());
    let classes = trapped();
    let (give, take) = mpsc::channel::<libc::c_int>();
    let served = totals.clone();
    std::thread::Builder::new()
        .name("scaling-count".into())
        .spawn(move || {
            if let Ok(listener) = take.recv() {
                serve(listener, &classes, &served);
            }
        })
        .expect("start the counting thread");
    let out = std::thread::scope(|s| {
        s.spawn(move || {
            let listener = install().expect("this kernel lets a test count its own system calls");
            give.send(listener).expect("the counting thread is waiting");
            f()
        })
        .join()
    });
    let out = out.unwrap_or_else(|panic| std::panic::resume_unwind(panic));
    let read = |n: &AtomicU64| n.load(Ordering::SeqCst);
    let counts = Counts {
        file_opens: read(&totals.file_opens),
        file_checks: read(&totals.file_checks),
        folder_reads: read(&totals.folder_reads),
        programs: read(&totals.programs),
    };
    (out, counts)
}

pub const BEADS: [usize; 4] = [0, 1, 4, 16];

/// The most of any one class a program may ask for with no bead being worked.
pub const IDLE_MOST: u64 = 100;

/// What a count may differ by and still be the same shape.
const SLACK: u64 = 2;

/// How much old work the host has behind it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum History {
    Small,
    Large,
}

impl History {
    /// Files of finished items in the run folder.
    pub fn finished_files(self) -> usize {
        match self {
            History::Small => 10,
            History::Large => 100_000,
        }
    }

    pub fn archived_mail(self) -> usize {
        match self {
            History::Small => 10,
            History::Large => 20_000,
        }
    }

    /// Old worktrees, and as many build directories.
    pub fn old_trees(self) -> usize {
        match self {
            History::Small => 2,
            History::Large => 100,
        }
    }

    pub fn files_per_tree(self) -> usize {
        match self {
            History::Small => 2,
            History::Large => 50,
        }
    }

    /// Mail read and put away under `mail_root`.
    pub fn seed_mail(self, mail_root: &Path) {
        let archive = mail_root.join("archive").join("cur");
        std::fs::create_dir_all(&archive).expect("make the mail archive");
        for n in 0..self.archived_mail() {
            let text = format!("Message-ID: <old{n}@spira>\nSubject: old\n\nbody\n");
            std::fs::write(archive.join(format!("old{n}:2,S")), text).expect("seed a mail");
        }
    }

    /// What finished items leave under `run`: a folder each in `run/history`.
    pub fn seed_run(self, run: &Path) {
        const KINDS: [&str; 5] = ["log", "task.md", "system.md", "saga", "jsonl"];
        std::fs::create_dir_all(run).expect("make the run folder");
        for n in 0..self.finished_files() {
            let id = format!("sp-old{}", n / KINDS.len());
            let item = run.join("history").join(&id);
            if n % KINDS.len() == 0 {
                std::fs::create_dir_all(&item).expect("make a finished item's folder");
            }
            let name = format!("{id}.{}", KINDS[n % KINDS.len()]);
            std::fs::File::create(item.join(name)).expect("seed a finished item's file");
        }
    }

    /// The old trees under `base`, each with its files two levels down.
    pub fn seed_trees(self, base: &Path) -> Vec<PathBuf> {
        (0..self.old_trees())
            .map(|t| {
                let tree = base.join(format!("sp-old{t}"));
                let inner = tree.join("src");
                std::fs::create_dir_all(&inner).expect("make an old tree");
                for f in 0..self.files_per_tree() {
                    std::fs::File::create(inner.join(format!("f{f}.rs"))).expect("seed a file");
                }
                tree
            })
            .collect()
    }
}

/// One host of each history, seeded once however often it is measured.
pub struct Seeded<T> {
    small: T,
    large: T,
}

impl<T> Seeded<T> {
    pub fn new(mut seed: impl FnMut(History) -> T) -> Self {
        Seeded {
            small: seed(History::Small),
            large: seed(History::Large),
        }
    }

    pub fn at(&self, history: History) -> &T {
        match history {
            History::Small => &self.small,
            History::Large => &self.large,
        }
    }
}

/// Makes `run` hold a live builder on each of exactly `beads` items, `zz-live0` on; this process
/// stands for each of them.
pub fn live_builders(run: &Path, beads: usize) -> Vec<String> {
    let ids: Vec<String> = (0..BEADS[BEADS.len() - 1])
        .map(|n| format!("zz-live{n}"))
        .collect();
    for (n, id) in ids.iter().enumerate() {
        let pidfile = run.join(format!("dwarf-builder-{id}.pid"));
        let files = [
            ("pid", std::process::id().to_string()),
            ("lease", "99999999999".to_string()),
            ("name", format!("name{n}")),
        ];
        for (extension, text) in files {
            let file = pidfile.with_extension(extension);
            if n < beads {
                std::fs::write(file, text).expect("write a live builder's file");
            } else {
                let _ = std::fs::remove_file(file);
            }
        }
    }
    ids[..beads].to_vec()
}

/// `measure` counts one program's work over `history` with `beads` being worked. `Err` names the
/// program and each line it breaks: a small constant at none, a constant plus so much a bead, and
/// the same for any history.
pub fn shape(
    program: &str,
    mut measure: impl FnMut(History, usize) -> Counts,
) -> Result<(), String> {
    let small = BEADS.map(|n| measure(History::Small, n));
    let large = BEADS.map(|n| measure(History::Large, n));
    let mut broken = Vec::new();
    for class in 0..4 {
        let of = |c: Counts| c.classes()[class];
        let name = of(Counts::default()).0;
        let s = small.map(|c| of(c).1);
        let l = large.map(|c| of(c).1);
        let table = format!("beads {BEADS:?}: small history {s:?}, large history {l:?}");
        if s[0] > IDLE_MOST {
            broken.push(format!(
                "{program}: {name}: not a small constant at idle; {table}"
            ));
        }
        let one = s[1].saturating_sub(s[0]);
        if BEADS
            .iter()
            .zip(s)
            .any(|(&n, got)| got > s[0] + n as u64 * one + SLACK)
        {
            broken.push(format!(
                "{program}: {name}: more than linear in beads; {table}"
            ));
        }
        if s.iter().zip(l).any(|(&s, l)| l > s + SLACK) {
            broken.push(format!("{program}: {name}: grows with history; {table}"));
        }
    }
    if broken.is_empty() {
        return Ok(());
    }
    Err(broken.join("\n"))
}
