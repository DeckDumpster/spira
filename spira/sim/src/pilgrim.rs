use crate::drive::{parse_scenario, seed_steps, ProcessExec};
use crate::world::{self, Steps};
use std::path::Path;
use std::process::{Command, Output};

pub const FIXTURE: &str = include_str!("../fixtures/pilgrim-world.toml");
pub const FIXTURE_REPO: &str = "fixture:queue.forge";
const SHELL_DEADLINE: std::time::Duration = std::time::Duration::from_secs(600); // batch-job: a tool run in a world, Loom and lc-view's loop for a whole suite

/// A command under the world's own environment and PATH — its config, socket and release — so a
/// tool run through it reads the world's store and never production's.
pub fn bound_command(world: &Path, shell: &str) -> Result<Command, String> {
    ProcessExec {
        world: world.to_path_buf(),
        epoch: parse_scenario(FIXTURE)?.epoch,
    }
    .command_with(shell, 0, false)
}

pub fn exec(world: &Path, shell: &str) -> Result<Output, String> {
    let mut cmd = bound_command(world, shell)?;
    let (status, stdout, stderr) = world::run_capture(&mut cmd, SHELL_DEADLINE)?;
    Ok(Output {
        status,
        stdout: stdout.into_bytes(),
        stderr: stderr.into_bytes(),
    })
}

/// Files the fixture's beads in the world's own store.
pub fn seed(world: &Path, fixture: &str) -> Result<(), String> {
    let scenario = parse_scenario(fixture)?;
    for (_, shell) in seed_steps(&scenario.seeds)? {
        let out = exec(world, &shell)?;
        if !out.status.success() {
            return Err(format!(
                "seeding the pilgrim world: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
    }
    Ok(())
}

/// A loopback address nothing listens on, for the world's own Loom.
fn free_addr() -> Result<String, String> {
    let l = std::net::TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
    l.local_addr()
        .map(|a| a.to_string())
        .map_err(|e| e.to_string())
}

const RELEASE_REASON: &str = "sim world up --pilgrim";
/// The tasks a pilgrim world's runtime acts on; every other one only observes.
const ACTING_TASKS: [&str; 2] = [spira_runtime::tasks::e::watch_transitions::NAME, spira_runtime::tasks::b::mail_reconcile::NAME];

/// Records `commit` as the activated release under `run_dir`: without a record
/// `watch.transitions` reads the store as BLIND.
fn record_release(run_dir: &Path, commit: &str) -> Result<(), String> {
    use release::machine::ReleaseState::*;
    let at = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_err(|e| e.to_string())?.as_secs();
    let mut record = release::machine::Release::new(commit);
    for to in [Cut, Accepted, Published, Activated] {
        record.record(to, RELEASE_REASON, at)?;
    }
    release::machine::save(&run_dir.join("release"), &record)
}

/// The commit the walked release was built from. There is no fallback commit.
fn walked_commit(release: &Path) -> Result<String, String> {
    release::manifest::Manifest::load(release)
        .map(|m| m.commit)
        .map_err(|e| format!("{}: {e}", release.join(release::manifest::FILE).display()))
}

/// `SPIRA_TASK_MODES` over the whole registry: any other task acting would run a lifecycle request
/// a second time beside `work-run`, or work the loop on the world's behalf.
fn task_modes() -> String {
    spira_runtime::tasks::all()
        .chain(spira_runtime::tasks::pending())
        .map(|t| format!("{}={}", t.name, if ACTING_TASKS.contains(&t.name) { "act" } else { "observe" }))
        .collect::<Vec<_>>()
        .join("\n")
}

/// What the world's runtime needs over the config the world was built with.
fn runtime_settings(world: &Path) -> Vec<(String, String)> {
    vec![
        ("spira.units".to_string(), world::RUNTIME_UNITS.to_string()),
        ("spira.task_modes".to_string(), task_modes()),
        ("spira.runtime_socket".to_string(), world::runtime_socket(world).display().to_string()),
    ]
}

/// The world's Loom: an address of its own, and no held factory floor, since a walk reads right
/// after it writes.
fn loom_settings(addr: String) -> Vec<(String, String)> {
    vec![("spira.loom_addr".to_string(), addr), ("spira.loom_cache_s".to_string(), "0".to_string())]
}

/// Marks `world` a pilgrim world, records its release, seeds its store from `fixture`, gives its
/// Loom an address of its own, so `lc-view` and `loom` run through [`exec`] read this world's
/// socket, and starts the world's runtime.
pub fn up(world: &Path, fixture: &str, steps: &dyn Steps) -> Result<(), String> {
    world::make_pilgrim_world(world)?;
    let release = world.join("release");
    record_release(&world.join("run"), &walked_commit(&release)?)?;
    let mut settings = runtime_settings(world);
    settings.extend(loom_settings(free_addr()?));
    steps.config_set_all(&release, &world.join("config/sim.toml"), &settings)?;
    crate::pilgrim_land::install_tree(&world.join("work"), world::LANDING_BASE)?;
    seed(world, fixture)?;
    world::start_runtime(world)
}

use crate::world::{lc_socket, REPO_NAME};
use std::io::{BufRead, BufReader};
use std::process::{Child, Stdio};
use std::time::Instant;

const LOOM_START: std::time::Duration = std::time::Duration::from_secs(60); // batch-job: Loom binds its port and answers
const LOOM_NEEDS_LOGS_URL: &str = "http://127.0.0.1:9";

/// One `work <verb>` call as the pilgrim, over the world's own socket: `(exit code, stdout)`.
pub fn work(world: &Path, verb: &str, args: &[&str]) -> Result<(i32, String), String> {
    send(world, verb, args, None)
}

fn send(world: &Path, verb: &str, args: &[&str], body: Option<&str>) -> Result<(i32, String), String> {
    let mut argv = vec!["work", "-", verb];
    argv.extend_from_slice(args);
    argv.extend_from_slice(&["--actor", "pilgrim"]);
    // The client follows a `queued wr-<n>` receipt to the recorded request's own answer.
    let client = spira_store::lc_call::LcClient::socket(lc_socket(world));
    let reply = match body {
        Some(body) => client.call_stdin(&argv, body),
        None => client.call(&argv),
    }
    .map_err(|e| format!("work {verb}: {e:?}"))?;
    Ok((reply.code, reply.out))
}

fn ok(world: &Path, verb: &str, args: &[&str]) -> Result<String, String> {
    accepted(verb, args, work(world, verb, args)?)
}

fn accepted(verb: &str, args: &[&str], answer: (i32, String)) -> Result<String, String> {
    match answer {
        (0, out) => Ok(out),
        (code, out) => Err(format!(
            "work {verb} {args:?} exited {code}: {}",
            out.trim()
        )),
    }
}

const WALK_BODY: &str = "## Build\nNothing: a bead a pilgrim files to walk the loop.\n";

/// Files a builder bead as the pilgrim and returns its id.
pub fn file_bead(world: &Path, title: &str) -> Result<String, String> {
    let args = [title, "--for", "builder", "--repo", REPO_NAME, "--body-file", "-"];
    let out = accepted("file", &args, send(world, "file", &args, Some(WALK_BODY))?)?;
    out.lines()
        .rev()
        .find_map(|l| l.split_whitespace().last())
        .map(str::to_string)
        .ok_or_else(|| format!("work file printed no id: {out:?}"))
}

pub fn link(world: &Path, bead: &str, depends_on: &str) -> Result<(), String> {
    ok(world, "dep-add", &[bead, depends_on]).map(|_| ())
}

pub fn close(world: &Path, bead: &str, evidence: &str) -> Result<(), String> {
    ok(world, "close-other", &[bead, "--evidence", evidence]).map(|_| ())
}

/// The id the fixture's standing bead was filed under.
pub fn standing_bead(world: &Path) -> Result<String, String> {
    let out = exec(world, "cat \"$SPIRA_RUN/seeds/standing.id\"")?;
    String::from_utf8_lossy(&out.stdout).lines().next().map(str::to_string).filter(|id| !id.is_empty()).ok_or_else(|| "the world filed no standing bead".to_string())
}

/// Takes `bead` as a builder in the world.
pub fn claim(world: &Path, bead: &str) -> Result<(), String> {
    ok(world, "claim", &[bead]).map(|_| ())
}

/// One `work <verb>` run from `worktree` under `session` (the variables that bind it to a bead
/// and a persona), through the `work` client a builder uses: `(exit code, output)`.
pub fn work_bound(world: &Path, session: &[(&str, &str)], worktree: &Path, verb: &str) -> Result<(i32, String), String> {
    let mut cmd = bound_command(world, &format!("exec work {verb}"))?;
    cmd.current_dir(worktree).envs(session.iter().copied());
    let (status, stdout, stderr) = world::run_capture(&mut cmd, SHELL_DEADLINE)?;
    Ok((status.code().unwrap_or(-1), stdout + &stderr))
}

/// An `lc-view` render without what changes while the store does not: the banner's clock, pass
/// duration and failure count, and the tallies a just-started store is still filling.
fn stable_render(render: &str) -> String {
    let banner = |line: &str| {
        let (title, rest) = line.split_once(" \u{1b}[2m")?;
        let (_clock, fields) = rest.split_once("\u{1b}[0m")?;
        let (fields, _timing) = fields.split_once("  \u{1b}[2mrefresh ")?;
        Some(format!("{title}{fields}"))
    };
    render.lines().filter(|l| !(l.contains("source failed: ") && l.contains(" is filling: "))).map(|l| format!("{}\n", banner(l).unwrap_or_else(|| l.to_string()))).collect()
}

/// [`stable_render`] of `lc-view once` under the world's own config and socket, over a document
/// published just before.
pub fn lc_view_once(world: &Path) -> Result<String, String> {
    world::publish_view(world)?;
    let out = exec(world, "lc-view once")?;
    if out.status.success() {
        Ok(stable_render(&String::from_utf8_lossy(&out.stdout)))
    } else {
        Err(format!(
            "lc-view once: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

/// A Loom serving the world's store on an ephemeral port; killed when dropped.
pub struct Loom {
    world: std::path::PathBuf,
    child: Child,
    addr: String,
}

impl Loom {
    pub fn start(world: &Path) -> Result<Loom, String> {
        let mut cmd = bound_command(world, "exec loom")?;
        let mut child = cmd
            .env("SPIRA_LOOM_ADDR", "127.0.0.1:0")
            .env("SPIRA_VICTORIALOGS_URL", LOOM_NEEDS_LOGS_URL)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("loom: {e}"))?;
        let stderr = child.stderr.take().ok_or("loom: no stderr")?;
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                if let Some(addr) = line
                    .strip_prefix("loom: serving http://")
                    .and_then(|r| r.split('/').next())
                {
                    let _ = tx.send(addr.to_string());
                }
            }
        });
        let addr = rx
            .recv_timeout(LOOM_START)
            .map_err(|_| "loom did not say where it serves".to_string());
        match addr {
            Ok(addr) => Ok(Loom { world: world.to_path_buf(), child, addr }),
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                Err(e)
            }
        }
    }

    /// `GET /api/factory`, parsed.
    pub fn factory(&self) -> Result<serde_json::Value, String> {
        let url = format!("http://{}/api/factory", self.addr);
        let deadline = Instant::now() + LOOM_START;
        loop {
            world::publish_view(&self.world)?;
            let out = Command::new("curl")
                .args(["-fsS", "--max-time", "30", &url])
                .output()
                .map_err(|e| format!("curl: {e}"))?;
            if out.status.success() {
                return serde_json::from_slice(&out.stdout).map_err(|e| format!("{url}: {e}"));
            }
            if Instant::now() >= deadline {
                return Err(format!(
                    "{url}: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                ));
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
    }
}

impl Drop for Loom {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// `(claimable, blocked)` from the summary an lc-view pass prints; a part it leaves out is 0.
pub fn view_counts(text: &str) -> (u32, u32) {
    let after = |key: &str| {
        text.split(key)
            .nth(1)
            .and_then(|r| r.split(|c: char| !c.is_ascii_digit()).next())
            .and_then(|n| n.parse().ok())
            .unwrap_or(0)
    };
    (after("claimable "), after("blocked "))
}

/// `(claimable, blocked)` from Loom's `bead.READY` belt: the floor's own count of the same beads.
pub fn loom_counts(floor: &serde_json::Value) -> Option<(u64, u64)> {
    fn find(v: &serde_json::Value) -> Option<&serde_json::Value> {
        match v {
            serde_json::Value::Object(m) => {
                if m.get("id").and_then(|i| i.as_str()) == Some("bead.READY")
                    && m.contains_key("parts")
                {
                    return m.get("parts");
                }
                m.values().find_map(find)
            }
            serde_json::Value::Array(a) => a.iter().find_map(find),
            _ => None,
        }
    }
    let parts = find(floor)?;
    Some((parts["claimable"].as_u64()?, parts["blocked"].as_u64()?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use release::machine::ReleaseState;

    #[test_id(t8cfjpj)]
    #[test]
    fn the_fixture_is_a_scenario_with_a_claimable_bead_for_the_pilgrim_to_stand_beside() {
        let seeds = parse_scenario(FIXTURE).unwrap().seeds;
        assert_eq!(seeds.len(), 1);
        assert_eq!(seed_steps(&seeds).unwrap().len(), 1);
    }

    #[test_id(t9tw8y6)]
    #[test]
    fn the_walked_releases_record_reads_back_activated_for_its_manifest_commit() {
        let t = testkit::TempDir::new("pw-record");
        let commit = format!("abc{}", "0".repeat(37));
        record_release(t.path(), &commit).unwrap();
        let got = release::machine::all(&t.join("release")).unwrap();
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!((got[0].sha.as_str(), got[0].state()), (commit.as_str(), Some(ReleaseState::Activated)));
        let path: Vec<_> = got[0].events.iter().map(|e| (e.to, e.reason.as_str())).collect();
        use ReleaseState::*;
        assert_eq!(path, [Cut, Accepted, Published, Activated].map(|s| (s, "sim world up --pilgrim")));
    }

    #[test_id(tdf1oqa)]
    #[test]
    fn a_worlds_runtime_acts_only_on_the_two_publishing_tasks_and_names_every_task() {
        let table = spira_runtime::modes::parse(&task_modes()).unwrap();
        let all: Vec<_> = spira_runtime::tasks::all().map(|t| t.name).collect();
        assert!(all.contains(&"broker.exec"), "{all:?}");
        assert!(all.iter().chain(spira_runtime::tasks::pending().map(|t| &t.name)).all(|n| table.contains_key(*n)));
        let regs = all.iter().map(|n| runtime::Registration::new(n, Idle)).collect();
        let applied = spira_runtime::modes::apply(regs, &table).unwrap();
        let mut acting: Vec<_> = applied.iter().filter(|r| r.mode == runtime::Mode::Act).map(|r| r.name.as_str()).collect();
        acting.sort_unstable();
        assert_eq!(acting, ["mail.reconcile", "watch.transitions"]);
        assert_eq!(table.values().filter(|m| **m == runtime::Mode::Act).count(), 2, "a pending row never acts");
        let settings = runtime_settings(Path::new("w"));
        assert!(settings.contains(&("spira.units".to_string(), "process".to_string())), "{settings:?}");
        assert!(settings.contains(&("spira.task_modes".to_string(), task_modes())));
    }

    #[test_id(tlhftqf)]
    #[test]
    fn a_pilgrim_worlds_loom_holds_no_floor_so_a_read_after_a_write_sees_it() {
        let settings = loom_settings("127.0.0.1:7".to_string());
        assert!(settings.contains(&("spira.loom_cache_s".to_string(), "0".to_string())), "{settings:?}");
        assert!(settings.contains(&("spira.loom_addr".to_string(), "127.0.0.1:7".to_string())), "{settings:?}");
    }

    #[test_id(thih5nh)]
    #[test]
    fn two_renders_of_one_store_read_the_same_and_a_source_that_failed_stays_named() {
        let render = |clock: &str, ms: u32, label: &str, filling: &str| {
            format!("\u{1b}[1mLIFECYCLE\u{1b}[0m \u{1b}[2m{clock}\u{1b}[0m  release r  world ?  \u{1b}[2mrefresh {ms}ms\u{1b}[0m  {label}\n  source failed: git: exit 1\n{filling}READY 1  claimable 1\n")
        };
        let first = stable_render(&render("23:09Z", 12, "2 sources failing", "  source failed: the edge tally is filling: covered from none\n"));
        assert_eq!(first, stable_render(&render("23:10Z", 7, "1 source failing", "")));
        assert_eq!(first, "\u{1b}[1mLIFECYCLE\u{1b}[0m  release r  world ?\n  source failed: git: exit 1\nREADY 1  claimable 1\n");
        assert_eq!(stable_render("lc-view: cannot read the document\n"), "lc-view: cannot read the document\n");
    }

    #[test_id(tthgkyg)]
    #[test]
    fn a_manifest_that_does_not_parse_is_refused_naming_its_path() {
        let t = testkit::TempDir::new("pw-manifest");
        std::fs::write(t.join("MANIFEST"), "built yesterday\n").unwrap();
        let e = walked_commit(t.path()).unwrap_err();
        assert!(e.contains(&t.join("MANIFEST").display().to_string()), "{e}");
    }

    struct Idle;
    impl runtime::Handler for Idle {
        fn interests(&self) -> &[runtime::EventKindTag] {
            &[]
        }
        fn handle(&self, _: &runtime::Ctx, _: &runtime::Projection, _: &runtime::Event) -> Vec<runtime::Command> {
            vec![]
        }
    }

    #[test_id(tvgh0bq)]
    #[test]
    fn the_counts_are_read_from_the_summary_and_a_missing_part_is_zero() {
        assert_eq!(
            view_counts("next: claimable 2 · blocked 1 ← sp-b · held 0"),
            (2, 1)
        );
        assert_eq!(view_counts("claimable 3"), (3, 0));
        assert_eq!(view_counts("nothing"), (0, 0));
    }

    #[test_id(txemdxu)]
    #[test]
    fn the_ready_belts_parts_are_found_wherever_the_floor_nests_them() {
        let floor = serde_json::json!({"factory": {"belts": [{"id": "bead.DONE", "parts": {"claimable": 9, "blocked": 9}}, {"id": "bead.READY", "parts": {"claimable": 1, "blocked": 2}}]}});
        assert_eq!(loom_counts(&floor), Some((1, 2)));
        assert_eq!(loom_counts(&serde_json::json!({})), None);
    }
}
