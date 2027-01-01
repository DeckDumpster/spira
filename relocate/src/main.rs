//! `spira-move ship` and `spira-move arrive`.

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use relocate::arrive::{arrive, Arrive};
use relocate::carry::Source;
use relocate::handover::handover;
use relocate::host::Live;
use relocate::{config, ship};
use state_store_sqlite::durability::put::{Dest, S3Creds, Uploader};

const USAGE: &str =
    "usage: spira-move ship | spira-move handover | spira-move arrive --from <old backup url> --to <new backup url>
  ship    upload the settings, project list, review records, mail and the Concierge's conversation,
          if changed, to spira.lc_backup_url (lc-backup.sh run does this)
  handover  on the machine being left, halted and with both stores uploaded: record what it holds,
          so that `arrive` can later bring Spira back to it
  arrive  on a machine with a release installed and its config written: bring it from the backup at
          --from to ready to start, halted. --to is an address nothing was ever uploaded to. Run it
          again to go on after a failure.";

const VERBS: &[&str] = &["ship", "handover", "arrive"];

// batch-job: one object's upload, bounded by its size
const PUT_DEADLINE: Duration = Duration::from_secs(3_600);

fn env(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|v| !v.is_empty())
}

fn spec(home: &str) -> String {
    env(spira_config::process::TOML_ENV)
        .unwrap_or_else(|| format!("{home}/.config/spira/{}", spira_config::FILE_NAME))
}

/// The one file `arrive` writes.
fn config_path(home: &str) -> Result<PathBuf, String> {
    let spec = spec(home);
    match spec.contains(':') {
        true => Err(format!(
            "{spec}: a move reads and writes one config file, not layers"
        )),
        false => Ok(PathBuf::from(spec)),
    }
}

fn cmd_ship() -> Result<String, String> {
    let home = env("HOME").ok_or("HOME is not set")?;
    // Read, never written: layers are loaded as every other program loads them.
    let doc = config::load(&PathBuf::from(spec(&home)))?;
    let url = config::value(&doc, "lc_backup_url");
    if url.is_empty() {
        return Err("spira.lc_backup_url is empty: there is nowhere to ship to".into());
    }
    let dest = Dest::parse(&url)?;
    let creds = match dest {
        Dest::S3 { .. } => Some(S3Creds::from_env()?),
        Dest::File(_) => None,
    };
    let up = Uploader {
        dest,
        creds,
        deadline: PUT_DEADLINE,
    };
    // What a destination holds is remembered per destination.
    let state = config::path(&doc, "run")?
        .join("carried-ship")
        .join(&ship::sha256(url.as_bytes())[..16]);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_secs();
    let source = Source {
        doc: &doc,
        host: &Live,
    };
    ship::ship(&source, &home, &up, &state, now)
}

/// The programs a move runs are the installed release's.
fn use_release(release: &std::path::Path, toml: &std::path::Path) -> Result<(), String> {
    let path = env("PATH").unwrap_or_default();
    let dirs = [release.join("bin"), release.join("spira")]
        .into_iter()
        .chain(std::env::split_paths(&path));
    let path = std::env::join_paths(dirs).map_err(|e| e.to_string())?;
    std::env::set_var("PATH", path);
    std::env::set_var(spira_config::process::TOML_ENV, toml);
    std::env::set_var(spira_config::RELEASE_ENV, release);
    std::env::set_var(spira_config::process::HOME_ENV, release.join("spira"));
    Ok(())
}

fn release() -> Result<PathBuf, String> {
    Ok(match env(spira_config::RELEASE_ENV) {
        Some(r) => PathBuf::from(r),
        // The release this program is in: <release>/bin/spira-move.
        None => std::env::current_exe()
            .map_err(|e| e.to_string())?
            .ancestors()
            .nth(2)
            .ok_or("cannot tell which release this is")?
            .to_path_buf(),
    })
}

fn cmd_handover() -> Result<String, String> {
    let home = env("HOME").ok_or("HOME is not set")?;
    let toml = config_path(&home)?;
    let release = release()?;
    use_release(&release, &toml)?;
    handover(&Live, &toml, &release)
}

fn cmd_arrive(args: &[String]) -> Result<(String, bool), String> {
    let (mut from, mut to) = (None, None);
    let mut args = args.iter();
    while let Some(flag) = args.next() {
        let slot = match flag.as_str() {
            "--from" => &mut from,
            "--to" => &mut to,
            other => return Err(format!("{other}: not a flag of arrive\n{USAGE}")),
        };
        *slot = args.next().cloned();
    }
    let (Some(from), Some(to)) = (from, to) else {
        return Err(USAGE.into());
    };
    let home = env("HOME").ok_or("HOME is not set")?;
    let toml = config_path(&home)?;
    let release = release()?;
    let runtime_dir = match env("XDG_RUNTIME_DIR") {
        Some(d) => PathBuf::from(d),
        None if cfg!(target_os = "macos") => std::env::temp_dir(),
        None => return Err("XDG_RUNTIME_DIR is not set; systemctl --user needs it".into()),
    };
    std::env::set_var("XDG_RUNTIME_DIR", &runtime_dir);
    use_release(&release, &toml)?;
    let units = env("XDG_CONFIG_HOME").unwrap_or_else(|| format!("{home}/.config"));
    let supervisor: &[&str] = match cfg!(target_os = "macos") {
        true => &["unitctl"],
        false => &["systemctl", "--user"],
    };
    let report = arrive(&Arrive {
        host: &Live,
        toml,
        from,
        to,
        unit_dir: PathBuf::from(units).join("systemd/user"),
        runtime_dir,
        supervisor: supervisor.iter().map(|s| s.to_string()).collect(),
        release,
        home,
    })?;
    Ok((report.text, report.ready))
}

fn main() -> ExitCode {
    if spira_config::verbs::answered(VERBS.iter().copied()) {
        return ExitCode::SUCCESS;
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    let op = args.first().map(String::as_str).unwrap_or("usage");
    let to = spira_config::process::metrics_endpoint();
    spira_otel::metrics::process::begin(to.as_deref(), "spira-move", op);
    let done = match args.first().map(String::as_str) {
        Some("ship") if args.len() == 1 => {
            cmd_ship().map(|said| (format!("spira-move: {said}"), true))
        }
        Some("handover") if args.len() == 1 => {
            cmd_handover().map(|said| (format!("spira-move: {said}"), true))
        }
        Some("arrive") => cmd_arrive(&args[1..]),
        _ => Err(USAGE.to_string()),
    };
    let code: u8 = match done {
        Ok((text, ok)) => {
            println!("{text}");
            u8::from(!ok)
        }
        Err(e) => {
            eprintln!("spira-move: {e}");
            2
        }
    };
    spira_otel::metrics::process::finish(code.into());
    ExitCode::from(code)
}
