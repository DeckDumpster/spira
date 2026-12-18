//! Registered Concierge profiles over a real tmux server, run by a fake provider program: the
//! cockpit's panes keep their ids, a rotation touches one profile's pane, a replay joins the
//! rotation it names, and a conversation that did not confirm is not lost.

use std::cell::RefCell;
use std::path::PathBuf;
use std::time::Duration;

use cockpit_ops::ensure::conf::{Conf, Profile};
use cockpit_ops::ensure::ports::*;
use cockpit_ops::ensure::profiles::ensure_panes;
use cockpit_ops::ensure::real::{RealCmds, RealEvents, RealPanes};
use cockpit_ops::ensure::record::{self, Outcome};
use cockpit_ops::ensure::rotate::{rotate_op, RotateArgs};

const PROVIDER: &str = r#"#!/bin/sh
d="$1"; verb="$2"; shift 2
cur=$(cat "$d/session" 2>/dev/null)
case "$verb" in
identity)
  s=null; [ -n "$cur" ] && s="\"$cur\""
  printf '{"session":%s,"attach":"echo conversation %s; exec sleep 600"}\n' "$s" "$cur" ;;
status)
  busy='[]'; [ -f "$d/busy" ] && busy='["a round is running"]'
  printf '{"ready":%s,"busy":%s}\n' "$([ -n "$cur" ] && echo true || echo false)" "$busy" ;;
inspect)
  printf '{"exists":%s}\n' "$([ -f "$d/kept/$1" ] && echo true || echo false)" ;;
resume)
  id="${1:-}"; [ -n "$id" ] && [ -f "$d/kept/$id" ] || { n=$(ls "$d/kept" 2>/dev/null | wc -l); id="c$((n+1))"; }
  mkdir -p "$d/kept"; : > "$d/kept/$id"; echo "$id" > "$d/session"; printf '{"session":"%s"}\n' "$id" ;;
start-with-handoff)
  [ -f "$d/fail-start" ] && { echo "no capacity" >&2; exit 1; }
  [ -s "$1" ] || { echo "no handoff" >&2; exit 1; }
  n=$(ls "$d/kept" 2>/dev/null | wc -l); id="c$((n+1))"
  mkdir -p "$d/kept"; : > "$d/kept/$id"; echo "$id" > "$d/session"; echo start >> "$d/log"
  printf '{"session":"%s"}\n' "$id" ;;
confirm)
  printf '{"confirmed":%s,"detail":"read it"}\n' "$([ -f "$d/fail-confirm" ] && echo false || echo true)" ;;
stop) echo stop >> "$d/log"; echo '{}' ;;
esac
"#;

struct World {
    units: RefCell<Vec<(String, Detached)>>,
}

impl Sysd for World {
    fn state(&self, unit: &str) -> Result<UnitState, String> {
        Ok(if self.units.borrow().iter().any(|(u, _)| u == unit) {
            UnitState::Active
        } else {
            UnitState::Absent
        })
    }
    fn processes(&self, _: &str) -> Result<Vec<UnitProcess>, String> {
        Ok(vec![])
    }
    fn wait_end(&self, _: &str, _: Duration) -> Result<bool, String> {
        Ok(true)
    }
    fn main_process(&self, _: &str) -> Result<MainProcess, String> {
        Ok(MainProcess::Unnamed)
    }
    fn start_detached(&self, unit: &str, spec: &Detached) -> Result<(), String> {
        self.units.borrow_mut().push((unit.into(), spec.clone()));
        Ok(())
    }
}

struct Term(Vec<String>);
impl cockpit_ops::ensure::ports::Term for Term {
    fn out(&mut self, l: &str) {
        self.0.push(l.into());
    }
    fn err(&mut self, l: &str) {
        self.0.push(l.into());
    }
}

struct Rig {
    dir: testkit::TempDir,
    sock: PathBuf,
    conf: Conf,
    host: Host,
    units: std::rc::Rc<World>,
}

impl Rig {
    fn tmux(&self, args: &[&str]) -> String {
        let o = std::process::Command::new("tmux")
            .args([
                "-S",
                self.sock.to_str().unwrap(),
                "-f",
                self.dir.join("tmux.conf").to_str().unwrap(),
            ])
            .args(args)
            .env_remove("TMUX")
            .output()
            .unwrap();
        String::from_utf8_lossy(&o.stdout).into_owned()
    }

    fn state(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    fn new() -> Rig {
        let dir = testkit::TempDir::new("profiles-real-tmux");
        let sock = dir.join("tmux.sock");
        std::fs::write(dir.join("tmux.conf"), "").unwrap();
        let provider = dir.join("provider");
        testkit::write_exe(&provider, PROVIDER);
        let profiles = ["alpha", "beta"].map(|n| {
            std::fs::create_dir_all(dir.join(n)).unwrap();
            Profile {
                name: n.into(),
                provider: vec![
                    provider.display().to_string(),
                    dir.join(n).display().to_string(),
                ],
            }
        });
        let conf = Conf {
            release: dir.join("rel"),
            toml: dir.join("config").display().to_string(),
            run: dir.join("run"),
            dash_session: "dash".into(),
            profiles: profiles.to_vec(),
            ..Conf::default()
        };
        let units = std::rc::Rc::new(World {
            units: RefCell::new(vec![]),
        });
        struct Shared(std::rc::Rc<World>);
        impl Sysd for Shared {
            fn state(&self, u: &str) -> Result<UnitState, String> {
                self.0.state(u)
            }
            fn processes(&self, u: &str) -> Result<Vec<UnitProcess>, String> {
                self.0.processes(u)
            }
            fn wait_end(&self, u: &str, m: Duration) -> Result<bool, String> {
                self.0.wait_end(u, m)
            }
            fn main_process(&self, u: &str) -> Result<MainProcess, String> {
                self.0.main_process(u)
            }
            fn start_detached(&self, u: &str, s: &Detached) -> Result<(), String> {
                self.0.start_detached(u, s)
            }
        }
        let host = Host {
            cmds: Box::new(RealCmds {
                release: conf.release.clone(),
                toml: conf.toml.clone(),
            }),
            sysd: Box::new(Shared(units.clone())),
            panes: Box::new(RealPanes {
                socket: "none".into(),
                session: "none".into(),
                dash: "dash".into(),
                layout_args: vec![
                    "-S".into(),
                    sock.display().to_string(),
                    "-f".into(),
                    dir.join("tmux.conf").display().to_string(),
                ],
            }),
            events: Box::new(RealEvents),
            now_unix: Box::new(|| 1_796_660_455),
        };
        let rig = Rig {
            dir,
            sock,
            conf,
            host,
            units,
        };
        rig.tmux(&[
            "new-session",
            "-d",
            "-s",
            "dash",
            "-x",
            "200",
            "-y",
            "50",
            "sleep 600",
        ]);
        rig.tmux(&["set-option", "-p", "-t", "dash:0", "@cockpit", "health"]);
        rig.tmux(&["split-window", "-d", "-t", "dash:0", "sleep 600"]);
        rig.tmux(&["new-session", "-d", "-s", "cockpit", "sleep 600"]);
        rig
    }

    fn ids(&self) -> String {
        self.tmux(&[
            "list-panes",
            "-s",
            "-t",
            "dash",
            "-F",
            "#{@cockpit}#{@cockpit_profile}|#{pane_id}",
        ])
    }

    fn pane_text(&self, profile: &str) -> String {
        let id = self
            .ids()
            .lines()
            .find_map(|l| l.strip_prefix(&format!("{profile}|")).map(str::to_string))
            .unwrap();
        for _ in 0..50 {
            let t = self.tmux(&["capture-pane", "-p", "-t", &id]);
            if t.contains("conversation") {
                return t;
            }
            std::thread::sleep(Duration::from_millis(100)); // clock-safe: waits for the pane's shell to print
        }
        String::new()
    }

    fn with<R>(&self, profile: Option<&str>, body: impl FnOnce(&mut Ctx) -> R) -> (R, Vec<String>) {
        let conf = match profile {
            Some(p) => self.conf.for_profile(p),
            None => self.conf.clone(),
        };
        let mut term = Term(vec![]);
        let mut x = Ctx {
            conf: &conf,
            host: &self.host,
            term: &mut term,
            deadlines: Deadlines::default(),
        };
        let r = body(&mut x);
        (r, term.0)
    }

    fn rotate(&self, profile: &str, a: &RotateArgs) -> (i32, Option<String>) {
        self.with(Some(profile), |x| rotate_op(x, a)).0
    }

    /// Runs the unit the outer call started, as the unit manager would, then frees its name.
    fn run_unit(&self, profile: &str, op: &str) -> i32 {
        let a = RotateArgs {
            in_unit: true,
            operation: Some(op.into()),
            ..RotateArgs::default()
        };
        let code = self.rotate(profile, &a).0;
        self.units.units.borrow_mut().clear();
        code
    }

    fn started(&self) -> usize {
        self.units.units.borrow().len()
    }

    fn last(&self, profile: &str) -> record::Last {
        record::last(&self.conf.for_profile(profile)).expect("a record")
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.tmux(&["kill-server"]);
    }
}

fn kept(rig: &Rig, profile: &str, id: &str) -> bool {
    rig.with(None, |x| {
        let p = rig
            .conf
            .profiles
            .iter()
            .find(|p| p.name == profile)
            .unwrap()
            .clone();
        cockpit_ops::ensure::provider::Provider { profile: &p }
            .inspect(x, id)
            .unwrap()
    })
    .0
}

fn session(rig: &Rig, profile: &str) -> String {
    std::fs::read_to_string(rig.state(profile).join("session"))
        .unwrap()
        .trim()
        .to_string()
}

#[test_id(t8q3mzc)]
#[test]
fn healthy_up_keeps_every_pane_and_a_rotation_changes_only_its_own_profiles_pane() {
    let rig = Rig::new();
    let (ok, said) = rig.with(None, ensure_panes);
    assert!(ok, "{said:?}");
    let before = rig.ids();
    assert!(
        before.contains("alpha|") && before.contains("beta|"),
        "{before}"
    );
    let (alpha_then, beta_then) = (rig.pane_text("alpha"), rig.pane_text("beta"));
    let (ok, said) = rig.with(None, ensure_panes);
    assert!(ok, "{said:?}");
    assert_eq!(rig.ids(), before, "a healthy up rewrites no pane");

    let (code, op) = rig.rotate("alpha", &RotateArgs::default());
    assert_eq!(code, 0);
    let op = op.expect("an operation");
    assert_eq!(rig.run_unit("alpha", &op), 0);
    assert_eq!(
        rig.ids(),
        before,
        "the cockpit, the Ops pane and every pane keep their ids"
    );
    assert_ne!(
        rig.pane_text("alpha"),
        alpha_then,
        "the target's pane shows the new conversation"
    );
    assert_eq!(rig.pane_text("beta"), beta_then);
    assert_eq!(
        rig.last("alpha").ended.map(|e| e.1),
        Some(Outcome::Confirmed)
    );
    assert!(record::last(&rig.conf.for_profile("beta")).is_none());
    assert!(rig.tmux(&["has-session", "-t", "=cockpit"]).is_empty());
    assert!(rig
        .tmux(&["list-windows", "-t", "cockpit", "-F", "#{window_name}"])
        .contains("profile-alpha"));
}

#[test_id(t4w7nhd)]
#[test]
fn a_replayed_request_joins_the_rotation_it_named_and_a_later_one_takes_the_next_generation() {
    let rig = Rig::new();
    let (ok, said) = rig.with(None, ensure_panes);
    assert!(ok, "{said:?}");
    let first_generation = session(&rig, "alpha");
    let a = RotateArgs {
        request: Some("key-1".into()),
        ..RotateArgs::default()
    };

    let (_, op) = rig.rotate("alpha", &a);
    let op = op.unwrap();
    assert_eq!(
        rig.rotate("alpha", &a),
        (0, Some(op.clone())),
        "the replay while it runs follows it"
    );
    assert_eq!(rig.started(), 1, "one unit");
    assert_eq!(rig.run_unit("alpha", &op), 0);
    assert_eq!(
        rig.rotate("alpha", &a),
        (0, Some(op.clone())),
        "the replay after it ended returns it"
    );
    assert_eq!(rig.started(), 0, "and starts nothing");
    let log = std::fs::read_to_string(rig.state("alpha").join("log")).unwrap();
    assert_eq!(
        log.matches("start").count(),
        1,
        "one committed replacement: {log}"
    );
    let second_generation = session(&rig, "alpha");
    assert_ne!(first_generation, second_generation);
    assert_eq!(
        rig.last("alpha").generation.as_deref(),
        Some(first_generation.as_str())
    );

    let (_, next) = rig.rotate("alpha", &RotateArgs::default());
    let next = next.unwrap();
    assert_eq!(
        rig.last("alpha").generation.as_deref(),
        Some(second_generation.as_str())
    );
    assert_eq!(rig.run_unit("alpha", &next), 0);
    assert_ne!(session(&rig, "alpha"), second_generation);
}

#[test_id(t9d5kpe)]
#[test]
fn a_busy_session_refuses_the_rotation_and_a_failed_start_or_confirmation_keeps_the_old_conversation(
) {
    let rig = Rig::new();
    let (ok, said) = rig.with(None, ensure_panes);
    assert!(ok, "{said:?}");
    let old = session(&rig, "alpha");

    std::fs::write(rig.state("alpha").join("busy"), "").unwrap();
    assert_eq!(rig.rotate("alpha", &RotateArgs::default()), (1, None));
    assert_eq!(rig.started(), 0);
    assert!(
        record::last(&rig.conf.for_profile("alpha")).is_none(),
        "nothing was begun"
    );
    std::fs::remove_file(rig.state("alpha").join("busy")).unwrap();

    std::fs::write(rig.state("alpha").join("fail-start"), "").unwrap();
    let (_, op) = rig.rotate("alpha", &RotateArgs::default());
    assert_eq!(rig.run_unit("alpha", &op.unwrap()), 1);
    assert_eq!(rig.last("alpha").ended.map(|e| e.1), Some(Outcome::Failed));
    assert_eq!(
        session(&rig, "alpha"),
        old,
        "the old conversation is the one running again"
    );
    std::fs::remove_file(rig.state("alpha").join("fail-start")).unwrap();

    std::fs::write(rig.state("alpha").join("fail-confirm"), "").unwrap();
    let (_, op) = rig.rotate("alpha", &RotateArgs::default());
    assert_eq!(rig.run_unit("alpha", &op.unwrap()), 1);
    let (_, outcome, detail) = rig.last("alpha").ended.unwrap();
    assert_eq!(outcome, Outcome::Unconfirmed);
    assert!(detail.contains(&old), "{detail}");
    assert!(
        kept(&rig, "alpha", &old),
        "the old conversation is still there to resume"
    );
}
