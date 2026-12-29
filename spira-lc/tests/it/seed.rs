//! `spira/seed.sh` as an install runs it, against a fixture store on the service's socket.

use crate::{home, text, World};
use std::collections::BTreeMap;
use std::io::{BufRead, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::{Arc, Mutex};
use testkit::ClearedEnv as _;

const BUDGET_MS: &str = "1000";

#[derive(Default)]
struct Store {
    held: BTreeMap<String, String>,
    sent: Vec<String>,
    stalled: bool,
}

#[derive(Clone, Copy)]
enum Writes {
    Answered,
    /// Every write is cut at the service's deadline; `lands` says whether it was applied.
    Cut {
        lands: bool,
    },
    /// Cut, and every read after the first write is cut too.
    CutAndUnreadable,
    /// Applied but answered "cannot tell", and the first read after it gets no answer.
    LostThenSlowRead,
}

fn answer(stream: &UnixStream, writes: Writes, store: &Mutex<Store>) -> Option<()> {
    let mut reader = std::io::BufReader::new(stream);
    let mut first = String::new();
    reader.read_line(&mut first).ok()?;
    let head: serde_json::Value = serde_json::from_str(&first).ok()?;
    let argv: Vec<String> =
        serde_json::from_value(head.get("argv").unwrap_or(&head).clone()).ok()?;
    let mut body = vec![0; head["len"].as_u64().unwrap_or(0) as usize];
    reader.read_exact(&mut body).ok()?;
    let body = String::from_utf8(body).ok()?;
    let cut = (2, "cannot tell: deadline".to_string());
    let words: Vec<&str> = argv.iter().map(String::as_str).collect();
    let mut store = store.lock().unwrap();
    if matches!(writes, Writes::LostThenSlowRead)
        && words[1] == "memories"
        && !store.sent.is_empty()
        && !std::mem::replace(&mut store.stalled, true)
    {
        drop(store);
        // Held until the client gives the attempt up.
        return reader.read_to_end(&mut Vec::new()).ok().map(|_| ());
    }
    let (code, out) = match words.as_slice() {
        ["content", "memories", "--json"] => match writes {
            Writes::CutAndUnreadable if !store.sent.is_empty() => cut,
            _ => (0, serde_json::to_string(&store.held).unwrap()),
        },
        ["content", "remember", "--key", key] => {
            store.sent.push(key.to_string());
            if matches!(
                writes,
                Writes::Answered | Writes::Cut { lands: true } | Writes::LostThenSlowRead
            ) {
                store.held.insert(key.to_string(), body);
            }
            match writes {
                Writes::Answered => (0, format!("Remembered [{key}]")),
                Writes::LostThenSlowRead => (2, "cannot tell: the reply was lost".to_string()),
                _ => cut,
            }
        }
        _ => (2, format!("the fixture store does not serve {words:?}")),
    };
    let mut stream = stream;
    write!(
        stream,
        "{{\"exit_code\":{code},\"len\":{}}}\n{out}",
        out.len()
    )
    .ok()
}

struct Seed {
    w: World,
    _db: testkit::TempDir,
    tree: PathBuf,
    store: Arc<Mutex<Store>>,
}

impl Seed {
    /// A harness tree holding the shipped `seed.sh` and two statutes, over a store that
    /// answers writes as `writes` says and already holds `held`.
    fn new(writes: Writes, held: &[(&str, &str)]) -> Seed {
        Seed::with_budget(BUDGET_MS, writes, held)
    }

    fn with_budget(budget_ms: &str, writes: Writes, held: &[(&str, &str)]) -> Seed {
        let data = testkit::TempDir::new("seed-db");
        let db = data.join("db");
        let w = World::new(&[
            ("SPIRA_DB", db.to_str().unwrap()),
            ("SPIRA_LC_RETRY_BUDGET_MS", budget_ms),
        ]);
        std::fs::create_dir_all(db.join(".beads")).unwrap();
        let tree = w.dir.join("tree");
        std::fs::create_dir_all(tree.join("statutes")).unwrap();
        for entry in std::fs::read_dir(home()).unwrap() {
            let name = entry.unwrap().file_name();
            if name != "statutes" {
                std::os::unix::fs::symlink(home().join(&name), tree.join(&name)).unwrap();
            }
        }
        for key in ["law-one", "law-two"] {
            std::fs::write(
                tree.join(format!("statutes/{key}.txt")),
                format!("the text of {key}\n"),
            )
            .unwrap();
        }
        let store = Arc::new(Mutex::new(Store {
            held: held
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            sent: Vec::new(),
            stalled: false,
        }));
        let listener = UnixListener::bind(&w.socket).unwrap();
        let serving = Arc::clone(&store);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let store = Arc::clone(&serving);
                std::thread::spawn(move || answer(&stream, writes, &store));
            }
        });
        Seed {
            w,
            _db: data,
            tree,
            store,
        }
    }

    fn run(&self, args: &[&str]) -> (Option<i32>, String) {
        let lc = self.w.command(&[]);
        let bins = testkit::bin_exe("spira-lc");
        let path = format!(
            "{}:{}",
            bins.parent().unwrap().display(),
            testkit::script_path()
        );
        let Output {
            status,
            stdout,
            stderr,
        } = Command::new("bash")
            .arg(self.tree.join("seed.sh"))
            .args(args)
            .env_cleared()
            .envs(lc.get_envs().filter_map(|(k, v)| Some((k, v?))))
            .env("PATH", path)
            .env("SPIRA_HOME", &self.tree)
            .output()
            .expect("seed.sh runs");
        (status.code(), text(&stdout) + &text(&stderr))
    }

    fn sent(&self) -> Vec<String> {
        self.store.lock().unwrap().sent.clone()
    }
}

#[test_id(tcu4d6v)]
#[test]
fn a_write_the_store_keeps_cutting_fails_carrying_the_clients_verdict() {
    let s = Seed::new(Writes::Cut { lands: false }, &[]);
    let (rc, out) = s.run(&[]);
    assert_eq!(rc, Some(1), "{out}");
    let failed = out.split("FAILED law-two").next().unwrap();
    assert!(failed.contains("FAILED law-one"), "{out}");
    for said in [
        "the retry budget spent",
        "whether the write landed",
        "read back: law-one is not in force",
    ] {
        assert!(failed.contains(said), "{said}: {out}");
    }
    assert!(
        out.contains("0 written, 0 already in force, 2 failed"),
        "{out}"
    );
}

#[test_id(tkxehz4)]
#[test]
fn a_write_the_store_cut_but_applied_is_counted_written() {
    let s = Seed::new(Writes::Cut { lands: true }, &[]);
    let (rc, out) = s.run(&[]);
    assert_eq!(rc, Some(0), "{out}");
    assert!(
        out.contains("wrote law-one") && out.contains("wrote law-two"),
        "{out}"
    );
    assert!(
        out.contains("2 written, 0 already in force, 0 failed"),
        "{out}"
    );
}

#[test_id(t46xg2f)]
#[test]
fn a_cut_write_whose_read_back_fails_reports_both_answers() {
    let s = Seed::new(Writes::CutAndUnreadable, &[]);
    let (rc, out) = s.run(&[]);
    assert_eq!(rc, Some(1), "{out}");
    assert!(
        out.contains("whether the write landed") && out.contains("the store does not answer"),
        "{out}"
    );
}

#[test_id(t3ivyv0)]
#[test]
fn a_read_back_slower_than_one_attempt_is_waited_out_by_the_client() {
    let s = Seed::with_budget("8000", Writes::LostThenSlowRead, &[("law-two", "held\n")]);
    let (rc, out) = s.run(&[]);
    assert_eq!(rc, Some(0), "{out}");
    assert!(out.contains("wrote law-one"), "{out}");
}

#[test_id(tgytx34)]
#[test]
fn a_cut_overwrite_is_written_only_when_the_new_text_is_in_force() {
    let old: &[(&str, &str)] = &[("law-one", "the old text\n")];
    let lost = Seed::new(Writes::Cut { lands: false }, old);
    let (rc, out) = lost.run(&["--force", "one"]);
    assert_eq!(rc, Some(1), "{out}");
    assert!(out.contains("FAILED law-one"), "{out}");

    let applied = Seed::new(Writes::Cut { lands: true }, old);
    let (rc, out) = applied.run(&["--force", "one"]);
    assert_eq!(rc, Some(0), "{out}");
    assert!(out.contains("wrote law-one"), "{out}");
}

#[test_id(t0y8czl)]
#[test]
fn an_answering_store_is_written_once_and_a_key_in_force_is_never_sent() {
    let s = Seed::new(Writes::Answered, &[("law-one", "amended here\n")]);
    let (rc, out) = s.run(&[]);
    assert_eq!(rc, Some(0), "{out}");
    assert!(out.contains("wrote law-two"), "{out}");
    assert!(
        out.contains("1 written, 1 already in force, 0 failed"),
        "{out}"
    );
    assert_eq!(s.sent(), ["law-two"]);
}
