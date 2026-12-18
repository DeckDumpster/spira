//! `cockpit-remote attach|status|rotate` — the one command a remote operator's ssh runs, from the
//! release it sits in, with no login profile behind it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::ensure::cli::{self, Mode};
use crate::ensure::follow;
use crate::ensure::up::UpArgs;

pub const USAGE: &str = "usage: cockpit-remote [attach|status|rotate [--profile NAME] [--request KEY] [--force] [--dry-run]]\n  attach   build or repair the cockpit and attach this terminal to it (the default)\n  status   say what is there and change nothing\n  rotate   replace the Concierge with a fresh session, show its progress, then attach\n           --force    rotate even while round work runs inside the session (it will die)\n           --dry-run  write the handoff and print what would be done; change nothing else\n           --profile  rotate the registered Concierge profile NAME, not the built-in one\n           --request  your key for this rotation: run it again after a lost reply and it finds that rotation\n";

/// `brain` and `hunk` are what the dialer that predates `attach` passed.
pub fn parse(args: &[String]) -> Result<Mode, String> {
    match args {
        [] => Ok(Mode::Up(UpArgs::default())),
        [a] if matches!(a.as_str(), "attach" | "brain" | "hunk") => Ok(Mode::Up(UpArgs::default())),
        [a] if a == "status" => Ok(Mode::Status),
        [a, flags @ ..] if a == "rotate" => cli::rotate_args(flags, false)
            .map(Mode::Rotate)
            .map_err(|e| {
                if e.ends_with("needs a value") {
                    e
                } else {
                    unknown(&e)
                }
            }),
        [a, ..] => Err(unknown(a)),
    }
}

fn unknown(a: &str) -> String {
    format!("unknown argument '{a}'; the modes are attach, status and rotate")
}

/// The release a `cockpit-remote` binary belongs to: the directory holding its `bin/`.
pub fn release_of(exe: &Path) -> Result<PathBuf, String> {
    let real = exe
        .canonicalize()
        .map_err(|e| format!("cannot resolve {}: {e}", exe.display()))?;
    real.parent()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .ok_or_else(|| format!("{} is not inside a release's bin/", real.display()))
}

/// The environment the cockpit runs under: the caller's, with the release this program sits in,
/// and the config at its canonical place unless the caller already names one.
pub fn environment(
    caller: &BTreeMap<String, String>,
    release: &Path,
) -> Result<BTreeMap<String, String>, String> {
    let mut env = caller.clone();
    env.insert(
        spira_config::RELEASE_ENV.to_string(),
        release.display().to_string(),
    );
    if env
        .get(spira_config::process::TOML_ENV)
        .is_none_or(|t| t.is_empty())
    {
        let toml = spira_config::init::default_out(caller)?;
        if !toml.is_file() {
            return Err(format!(
                "no config at {}; set {} to the file in force",
                toml.display(),
                spira_config::process::TOML_ENV
            ));
        }
        env.insert(
            spira_config::process::TOML_ENV.to_string(),
            toml.display().to_string(),
        );
    }
    Ok(env)
}

pub fn main_exit() -> std::process::ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mode = match parse(&args) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("cockpit-remote: {e}");
            eprint!("{USAGE}");
            return std::process::ExitCode::from(2);
        }
    };
    let env = std::env::current_exe()
        .map_err(|e| e.to_string())
        .and_then(|exe| release_of(&exe))
        .and_then(|release| environment(&std::env::vars().collect(), &release));
    match env {
        Ok(env) => {
            for key in [spira_config::RELEASE_ENV, spira_config::process::TOML_ENV] {
                std::env::set_var(key, &env[key]);
            }
            match mode {
                Mode::Rotate(a) => {
                    let caller_tmux = env.get("TMUX").map(String::as_str);
                    cli::with_ctx(&env, "cockpit-remote", "rotate", |x| {
                        let profile = a.profile.clone();
                        cli::in_profile(x, profile.as_deref(), |x| {
                            follow::rotate_and_follow(x, &a, caller_tmux)
                        })
                    })
                }
                mode => cli::run(mode, &env),
            }
        }
        Err(e) => {
            eprintln!("cockpit-remote: {e}");
            std::process::ExitCode::from(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ensure::rotate::RotateArgs;

    fn args(words: &str) -> Vec<String> {
        words.split_whitespace().map(str::to_string).collect()
    }

    // covers: UC-operator-launchers-14
    #[test_id(tnev9vj)]
    #[test]
    fn no_argument_attach_and_the_old_dialers_words_each_build_repair_and_attach() {
        for a in ["", "attach", "brain", "hunk"] {
            assert_eq!(parse(&args(a)), Ok(Mode::Up(UpArgs::default())), "{a:?}");
        }
        assert!(!UpArgs::default().no_attach);
    }

    // covers: UC-operator-launchers-14
    #[test_id(tw3m24q)]
    #[test]
    fn status_is_the_read_only_mode_and_anything_else_names_the_two_modes() {
        assert_eq!(parse(&args("status")), Ok(Mode::Status));
        let e = parse(&args("frobnicate")).unwrap_err();
        assert!(
            e.contains("attach") && e.contains("status") && e.contains("frobnicate"),
            "{e}"
        );
        assert!(parse(&args("attach extra")).is_err());
    }

    // covers: UC-operator-launchers-14
    #[test_id(te9vnm1)]
    #[test]
    fn rotate_takes_force_and_dry_run_and_an_unknown_argument_names_all_three_modes() {
        for (words, force, dry_run) in [
            ("rotate", false, false),
            ("rotate --force", true, false),
            ("rotate --dry-run", false, true),
            ("rotate --force --dry-run", true, true),
        ] {
            let want = RotateArgs {
                force,
                dry_run,
                ..RotateArgs::default()
            };
            assert_eq!(parse(&args(words)), Ok(Mode::Rotate(want)), "{words}");
        }
        for words in ["frobnicate", "rotate --in-unit"] {
            let e = parse(&args(words)).unwrap_err();
            assert!(
                e.contains("attach") && e.contains("status") && e.contains("rotate"),
                "{words}: {e}"
            );
        }
    }

    // covers: UC-operator-launchers-14
    #[test_id(tril20s)]
    #[test]
    fn the_release_is_the_one_the_binary_sits_in_and_the_config_is_found_from_home() {
        let dir = testkit::TempDir::new("cockpit-remote-env");
        let bin = dir.join("rel/bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("cockpit-remote"), "").unwrap();
        std::os::unix::fs::symlink(dir.join("rel"), dir.join("live")).unwrap();
        let release = release_of(&dir.join("live/bin/cockpit-remote")).unwrap();
        assert_eq!(release, dir.join("rel").canonicalize().unwrap());

        let home = dir.join("home");
        let toml = home.join(".config/spira").join(spira_config::FILE_NAME);
        std::fs::create_dir_all(toml.parent().unwrap()).unwrap();
        let bare: BTreeMap<String, String> =
            [("HOME".to_string(), home.display().to_string())].into();
        assert!(environment(&bare, &release)
            .unwrap_err()
            .contains("no config"));
        std::fs::write(&toml, "").unwrap();
        let env = environment(&bare, &release).unwrap();
        assert_eq!(env["SPIRA_RELEASE"], release.display().to_string());
        assert_eq!(env["SPIRA_TOML"], toml.display().to_string());

        let mut pinned = bare.clone();
        let pin = dir
            .join("pinned")
            .join(spira_config::FILE_NAME)
            .display()
            .to_string();
        pinned.insert("SPIRA_TOML".into(), pin.clone());
        pinned.insert(
            "SPIRA_RELEASE".into(),
            dir.join("other").display().to_string(),
        );
        let env = environment(&pinned, &release).unwrap();
        assert_eq!(env["SPIRA_TOML"], pin);
        assert_eq!(env["SPIRA_RELEASE"], release.display().to_string());
    }
}
