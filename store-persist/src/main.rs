//! store-persist restore | pass [--offline] | run | gc --full | drop-tracking | seed --from DIR | age
//!
//! Exit 0 done; 1 the operation failed (or `age` is past the bound); 2 usage or config.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use store_persist::history;
use store_persist::ports::{Clock, Conn, Dolt};
use store_persist::{Config, Mode};

const USAGE: &str = "usage: store-persist restore | pass [--offline] | run | gc --full | drop-tracking | seed --from DIR | age | note-stop | serve-prepare FROM TO UNIT_SOCKET | await-socket SERVED";

struct RealClock;

impl Clock for RealClock {
    fn now_ms(&self) -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
    }
    fn sleep(&self, secs: u64) {
        std::thread::sleep(std::time::Duration::from_secs(secs));
    }
}

struct RealDolt;

impl RealDolt {
    fn command(conn: &Conn, data: &Path, db: &str) -> Command {
        let mut cmd = Command::new("dolt");
        match conn {
            Conn::Server { port, secret } => {
                cmd.env("DOLT_CLI_PASSWORD", secret).args([
                    "--host",
                    "127.0.0.1",
                    "--port",
                    &port.to_string(),
                    "--no-tls",
                    "-u",
                    "__dolt_local_user__",
                    "--use-db",
                    db,
                    "sql",
                ]);
            }
            Conn::Offline => {
                cmd.current_dir(data.join(db)).arg("sql");
            }
        }
        cmd
    }

    /// SQL goes on stdin; the server's local-user secret in the environment, never argv.
    fn sql(&self, mut cmd: Command, sql: &str) -> Result<String, String> {
        cmd.envs(spira_config::release_env::child_path_env_for_process()?);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().map_err(|e| format!("cannot run dolt: {e}"))?;
        child
            .stdin
            .take()
            .ok_or("dolt has no stdin")?
            .write_all(sql.as_bytes())
            .map_err(|e| format!("cannot write to dolt: {e}"))?;
        let out = child
            .wait_with_output()
            .map_err(|e| format!("dolt did not finish: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "dolt exited {}: {}",
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }
}

struct Session<'a> {
    dolt: &'a RealDolt,
    conn: &'a Conn,
    data: &'a Path,
    db: &'a str,
}

impl history::Sql for Session<'_> {
    fn run(&self, script: &str, csv: bool) -> Result<String, String> {
        let mut cmd = RealDolt::command(self.conn, self.data, self.db);
        if csv {
            cmd.args(["-r", "csv"]);
        }
        self.dolt.sql(cmd, script)
    }
}

impl Dolt for RealDolt {
    fn sync(&self, conn: &Conn, data: &Path, db: &str, dest: &Path) -> Result<(), String> {
        // batch-job: a sync copies whatever the copy lacks, a whole store when it starts empty
        let cmd = Self::command(conn, data, db);
        let url = format!("file://{}", dest.display());
        if url.contains('\'') {
            return Err(format!(
                "{} cannot be quoted as a backup URL",
                dest.display()
            ));
        }
        self.sql(cmd, &format!("CALL DOLT_BACKUP('sync-url', '{url}');\n"))
            .map(|_| ())
    }

    fn gc(&self, conn: &Conn, data: &Path, db: &str, full: bool) -> Result<(), String> {
        if full {
            // batch-job: a full gc rewrites the whole live store
            return self
                .sql(Self::command(conn, data, db), store_persist::gc_sql(true))
                .map(|_| ());
        }
        let lc = spira_config::release_env::tool("spira-lc")?;
        // batch-job: a gc rewrites the whole live store
        let out = Command::new(&lc)
            .args(["admin-store-gc", "--db", db])
            .envs(spira_config::release_env::child_path_env_for_process()?)
            .output()
            .map_err(|e| format!("cannot run {lc}: {e}"))?;
        if out.status.success() {
            return Ok(());
        }
        let said = [out.stderr, out.stdout]
            .iter()
            .map(|b| String::from_utf8_lossy(b).trim().to_string())
            .find(|s| !s.is_empty())
            .unwrap_or_default();
        Err(format!(
            "spira-lc admin-store-gc exited {}: {said}",
            out.status
        ))
    }

    fn history_len(&self, conn: &Conn, data: &Path, db: &str) -> Result<u64, String> {
        history::len(&Session {
            dolt: self,
            conn,
            data,
            db,
        })
    }

    fn drop_tracking(&self, conn: &Conn, data: &Path, db: &str) -> Result<Vec<String>, String> {
        history::drop_tracking(&Session {
            dolt: self,
            conn,
            data,
            db,
        })
    }

    fn squash_history(
        &self,
        conn: &Conn,
        data: &Path,
        db: &str,
        keep: u64,
    ) -> Result<String, String> {
        // batch-job: a rebase replays every commit it squashes, about 30 ms each
        history::squash(
            &Session {
                dolt: self,
                conn,
                data,
                db,
            },
            keep,
        )
    }

    fn graft_history(&self, conn: &Conn, data: &Path, db: &str, tip: &str) -> Result<(), String> {
        history::graft(
            &Session {
                dolt: self,
                conn,
                data,
                db,
            },
            tip,
        )
    }

    fn abandon_history(&self, conn: &Conn, data: &Path, db: &str) -> Result<(), String> {
        history::abandon(&Session {
            dolt: self,
            conn,
            data,
            db,
        })
    }

    fn verify(&self, db_dir: &Path) -> Result<String, String> {
        // batch-job: opening a store loads its table-file indexes, proportional to its size
        let mut cmd = Command::new("dolt");
        cmd.current_dir(db_dir).args(["sql", "-r", "csv"]);
        let out = self.sql(cmd, "SELECT dolt_hashof_db() AS h;\n")?;
        out.lines()
            .nth(1)
            .map(str::to_string)
            .filter(|h| !h.is_empty())
            .ok_or_else(|| format!("no hash from {}", db_dir.display()))
    }

    fn alive(&self, pid: u32) -> bool {
        std::fs::read_to_string(format!("{}/{pid}/comm", system_paths::PROC))
            .map(|c| c.trim() == "dolt")
            .unwrap_or(false)
    }
}

fn config() -> Result<Config, String> {
    let env: BTreeMap<String, String> = std::env::vars().collect();
    let home = spira_config::resolve::locate_home(&env)?;
    let repo = spira_config::resolve::derive_home_repo(&home, &env);
    let r = spira_config::resolve::resolve_for_process(&home, &repo, &env)?;
    Config::from_values(|k| r.values.get(k).cloned())
}

fn main() -> ExitCode {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let sink = spira_otel::metrics::MetricsSink::for_component(
        spira_config::process::cfg("SPIRA_METRICS_ENDPOINT")
            .ok()
            .as_deref(),
        "spira-store-persist",
    );
    let operation = argv.first().map_or("none", String::as_str).to_string();
    let metered = spira_otel::metrics::Run::on(sink.clone(), "store-persist", &operation);
    ExitCode::from(metered.finish(i32::from(run(&argv, &sink))) as u8)
}

/// The unit's start steps around Dolt: neither needs the persist config.
fn serve_step(argv: &[String]) -> Option<u8> {
    let args: Vec<&str> = argv.iter().map(String::as_str).collect();
    let result = match args.as_slice() {
        ["serve-prepare", from, to, unit_socket] => {
            store_persist::ready::prepare(Path::new(from), Path::new(to), Path::new(unit_socket))
                .map(|_| ())
        }
        ["await-socket", served] => return Some(await_socket(Path::new(served))),
        _ => return None,
    };
    Some(match result {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("store-persist: {e}");
            1
        }
    })
}

/// Returns when Dolt has bound; fails when `$MAINPID` exits first, or at systemd's start
/// deadline (SIGTERM).
fn await_socket(served: &Path) -> u8 {
    use store_persist::ready::{await_ready, on_sigterm};
    let result = on_sigterm().and_then(|stop| {
        let mainpid = std::env::var("MAINPID").ok();
        await_ready(mainpid.as_deref(), served, std::os::fd::AsFd::as_fd(&stop))
    });
    match result {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("store-persist: {e}");
            1
        }
    }
}

fn run(argv: &[String], sink: &spira_otel::metrics::MetricsSink) -> u8 {
    if argv.first().map(String::as_str) == Some("check-config") {
        return spira_config::process::check_config_verb("store-persist", &[]) as u8;
    }
    if argv.first().map(String::as_str) == Some("run") {
        if let Err(e) = spira_config::process::check_config(&[]) {
            eprintln!("store-persist: {e}");
            return 1;
        }
    }
    if argv == ["note-stop"] {
        let result = std::env::var("SERVICE_RESULT").unwrap_or_default();
        store_persist::push_oom_stop(sink, &result);
        return 0;
    }
    if let Some(code) = serve_step(argv) {
        return code;
    }
    let cfg = match config() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("store-persist: {e}");
            return 2;
        }
    };
    let (dolt, clock) = (RealDolt, RealClock);
    let args: Vec<&str> = argv.iter().map(String::as_str).collect();
    let result: Result<Vec<String>, String> = match args.as_slice() {
        ["restore"] => store_persist::restore(&cfg, &dolt).map(|r| {
            let mut out = vec![format!("store-persist: restored [{}], kept [{}]", r.restored.join(","), r.kept.join(","))];
            out.extend(r.notes);
            out
        }),
        ["pass"] | ["pass", "--offline"] if cfg.durable.is_none() => store_persist::unconfigured(&cfg).map(|n| vec![format!("store-persist: {n}")]),
        ["pass"] | ["pass", "--offline"] => {
            let mode = if args.len() == 2 { Mode::Offline } else { Mode::Online };
            store_persist::pass(&cfg, mode, &dolt, &clock).map(|st| vec![format!("store-persist: pass {}..{} synced {}", st.start_ms, st.finish_ms, st.dbs.join(","))])
        }
        ["run"] => {
            store_persist::run(&cfg, &dolt, &clock, None, sink, &mut |l| eprintln!("{l}"));
            Ok(vec![])
        }
        ["seed", "--from", dir] => store_persist::seed(&cfg, &PathBuf::from(dir), &dolt, &clock)
            .map(|st| vec![format!("store-persist: seeded {} from {dir}", st.dbs.join(","))]),
        ["gc", "--full"] => store_persist::gc(&cfg, &dolt, true)
            .map(|lines| lines.into_iter().map(|l| format!("store-persist: {l}")).collect()),
        ["drop-tracking"] => store_persist::drop_tracking_first(&cfg, &dolt).and_then(|c| {
            let lines = c.lines.into_iter().map(|l| format!("store-persist: {l}")).collect();
            if c.failures.is_empty() { Ok(lines) } else { Err(c.failures.join("; ")) }
        }),
        ["age"] => store_persist::age(&cfg, clock.now_ms()).and_then(|(lag, stale)| {
            store_persist::push_lag(sink, lag);
            if stale {
                Err(format!("newest pass began {lag} ms ago, past the {}s bound — writes since then are not durable", cfg.max_lag_secs))
            } else {
                Ok(vec![format!("store-persist: newest pass began {lag} ms ago (bound {}s)", cfg.max_lag_secs)])
            }
        }),
        _ => {
            eprintln!("store-persist: {USAGE}");
            return 2;
        }
    };
    match result {
        Ok(lines) => {
            for l in lines {
                println!("{l}");
            }
            0
        }
        Err(e) => {
            eprintln!("store-persist: {e}");
            1
        }
    }
}
