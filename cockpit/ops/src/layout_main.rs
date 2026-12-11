//! `layout up|down|status|ensure [--window <target>]`, `layout respawn-pane <pane> <command>` — see `src/layout.rs`.

use std::process::ExitCode;

use cockpit_ops::layout::{Conf, Layout};
use cockpit_ops::tmux::Tmux;

fn default_window(tmux: &Tmux) -> String {
    if let Ok(me) = std::env::var("TMUX_PANE") {
        if let Some(w) = tmux.stdout(&[
            "display-message",
            "-p",
            "-t",
            &me,
            "#{session_name}:#{window_index}",
        ]) {
            if !w.is_empty() {
                return w;
            }
        }
    }
    if let Some(list) = tmux.stdout(&[
        "list-panes",
        "-a",
        "-F",
        "#{session_name}:#{window_index} #{pane_current_command}",
    ]) {
        for line in list.lines() {
            let mut it = line.split_whitespace();
            let (Some(target), Some(cmd)) = (it.next(), it.next()) else {
                continue;
            };
            if cmd == "claude" {
                return target.to_string();
            }
        }
    }
    "cockpit:2".to_string()
}

fn main() -> ExitCode {
    cockpit_ops::conf::self_source();

    let mut args = std::env::args().skip(1);
    let action = args.next().unwrap_or_else(|| "status".to_string());
    let mut window: Option<String> = None;
    let rest: Vec<String> = args.collect();
    let mut i = 0;
    while i < rest.len() {
        if rest[i] == "--window" {
            if let Some(w) = rest.get(i + 1) {
                window = Some(w.clone());
            }
            i += 2;
        } else {
            i += 1;
        }
    }

    if action == "respawn-pane" {
        return match rest.as_slice() {
            [pane, cmd] if Tmux::new().respawn_pane(pane, cmd) => ExitCode::SUCCESS,
            [_, _] => ExitCode::from(1),
            _ => {
                eprintln!("usage: layout respawn-pane <pane> <command>");
                ExitCode::from(2)
            }
        };
    }

    let conf = match Conf::from_env() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(1);
        }
    };
    let tmux = Tmux::new();

    if action == "up" {
        cockpit_ops::tmux_env::scrub_here(&tmux);
    }

    let window = if matches!(action.as_str(), "up" | "down" | "status") {
        window.unwrap_or_else(|| default_window(&tmux))
    } else {
        String::new()
    };
    let layout = Layout {
        tmux,
        conf,
        pane_facts: None,
    };

    match action.as_str() {
        "up" => match layout.up(&window) {
            Ok(msg) => {
                println!("{msg}");
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("{e}");
                ExitCode::from(1)
            }
        },
        "down" => match layout.down(&window) {
            Ok(msg) => {
                println!("{msg}");
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("{e}");
                ExitCode::from(1)
            }
        },
        "status" => {
            println!("{}", layout.status(&window));
            ExitCode::SUCCESS
        }
        "ensure" => {
            let installed = std::path::Path::new(&layout.conf.spira_release)
                .join("bin")
                .join("layout");
            let installed = std::fs::canonicalize(&installed).unwrap_or(installed);
            let self_bin = std::env::current_exe().unwrap_or_else(|_| "layout".into());
            let by_hand = rest.iter().any(|a| a == "--now");
            let healed = if by_hand {
                layout.ensure_by_hand(&installed, &self_bin)
            } else {
                layout.ensure(&installed, &self_bin)
            };
            match healed {
                Ok(msg) => {
                    if !msg.is_empty() {
                        println!("{msg}");
                    }
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("{e}");
                    ExitCode::SUCCESS // refusal is exit 0, matching layout.sh's own `exit 0`
                }
            }
        }
        _ => {
            eprintln!("usage: layout up [--window <target>] | down | status | ensure [--now]");
            ExitCode::from(1)
        }
    }
}
