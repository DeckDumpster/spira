//! A session on a tool that speaks the Agent Client Protocol: the shipped adapter is the client,
//! outside the box, and the tool is inside it.

use std::path::{Path, PathBuf};

use spira_config::ToolSection;
use system_paths::boxed::{SIGNIN, WORK};

use crate::box_review::{Reviewer, REVIEWER_PROMPT};
use crate::boxed::{Address, BoxSpec, Declares, COMMAND_UID};
use crate::executor::ExecutorBox;

pub struct Ask<'a> {
    /// The `[tool.<name>]` and its declared name.
    pub name: &'a str,
    pub tool: &'a ToolSection,
    /// The host directory or podman volume of the sign-in the session runs on.
    pub signin: &'a Path,
    pub bead: &'a str,
    pub id_prefix: &'a str,
    pub run: &'a Path,
    pub home: &'a Path,
    pub prod: Option<&'a Path>,
    pub work: &'a Path,
    pub rules: Option<(&'a str, &'a str)>,
    /// How much of the session's input is the persona's instructions.
    pub system_bytes: usize,
    pub silence_secs: i64,
    /// The saga on this host; `None` when a registered executor's `run` carries it on stdout.
    pub saga: Option<&'a Path>,
    pub adapter: String,
    pub init: String,
}

/// What `tool` declares of its box, for the sign-in at `signin`; its hook is not installed.
pub fn declared(tool: &ToolSection, signin: &Path) -> Result<Declares, String> {
    let addresses = tool
        .addresses
        .iter()
        .map(|a| {
            let (host, port) = a.rsplit_once(':').ok_or(format!("{a}: not host:port"))?;
            Ok(Address {
                host: host.to_string(),
                port: port.parse().map_err(|e| format!("{a}: {e}"))?,
            })
        })
        .collect::<Result<_, String>>()?;
    Ok(Declares {
        signin: signin.display().to_string(),
        addresses,
        dirs: tool.dirs.iter().map(PathBuf::from).collect(),
        env: tool.env.clone(),
        hook: false,
    })
}

#[derive(Debug, Clone)]
pub struct Launch {
    /// The adapter's arguments, `acp` to `--`.
    pub adapter: Vec<String>,
    /// The box on this host.
    pub boxed: BoxSpec,
    tool: Vec<String>,
}

impl Launch {
    pub fn new(ask: Ask) -> Result<Launch, String> {
        // The fences are named by the release as it is now, so that an activation during the
        // session changes nothing in how it is judged.
        // A home that cannot be resolved registers no fence, and the adapter refuses every call.
        let home = std::fs::canonicalize(ask.home).unwrap_or_else(|_| ask.home.to_path_buf());
        let fences = crate::run::fence_commands(
            &home,
            ask.run,
            ask.prod,
            Some((ask.run, ask.work)),
            ask.rules,
        );
        let state = ask.run.join(format!("{}.box", ask.bead));
        let here = ask.saga.is_some();
        let work_mail = if here {
            state.join("mail")
        } else {
            ask.run.join(format!("{}.work-mail", ask.bead))
        };
        let hooked = ask.tool.hook.is_some();
        if hooked && !here {
            return Err("a registered executor's box installs no hook for the tool".to_string());
        }
        let mut adapter: Vec<String> = ["acp", "--cwd", WORK].map(String::from).to_vec();
        let mut flag = |name: &str, value: String| adapter.extend([name.to_string(), value]);
        if let Some(mode) = &ask.tool.ask_mode {
            flag("--ask-mode", mode.clone());
        }
        flag("--tool", ask.name.to_string());
        flag("--system-bytes", ask.system_bytes.to_string());
        // Under the lease, so that the adapter says the tool stopped before the lease lapses.
        flag(
            "--silence-secs",
            (ask.silence_secs * 3 / 4).max(1).to_string(),
        );
        flag("--work-mail", work_mail.display().to_string());
        if let Some(saga) = ask.saga {
            flag("--saga", saga.display().to_string());
        }
        if hooked {
            let socket = state.join("sock").join(system_paths::boxed::HOOK_SOCKET);
            flag("--hook", socket.display().to_string());
        }
        for fence in &fences {
            flag("--fence", fence.clone());
        }
        adapter.push("--".to_string());

        let inside = |word: &String| match word.strip_prefix("~/") {
            Some(rest) => format!("{SIGNIN}/{rest}"),
            None => word.clone(),
        };
        let declares = declared(ask.tool, ask.signin)?;
        if ask.tool.command.is_empty() {
            return Err("the tool names no command".to_string());
        }
        let command: Vec<String> = ask.tool.command.iter().map(inside).collect();
        let reviewer = ask.saga.map(|_| {
            let state = ask.run.join(format!("{}.review-box", ask.bead));
            let saga = ask.run.join(format!("{}.review.saga", ask.bead));
            let mut outer = vec![ask.adapter.clone()];
            outer.extend(["acp", "--cwd", WORK].map(String::from));
            let mut flag = |name: &str, value: String| outer.extend([name.to_string(), value]);
            if let Some(mode) = &ask.tool.ask_mode {
                flag("--ask-mode", mode.clone());
            }
            flag("--tool", ask.name.to_string());
            flag("--system-bytes", REVIEWER_PROMPT.len().to_string());
            flag(
                "--silence-secs",
                (ask.silence_secs * 3 / 4).max(1).to_string(),
            );
            flag("--saga", saga.display().to_string());
            if hooked {
                let socket = state.join("sock").join(system_paths::boxed::HOOK_SOCKET);
                flag("--hook", socket.display().to_string());
            }
            for fence in &fences {
                flag("--fence", fence.clone());
            }
            outer.push("--".to_string());
            Reviewer {
                outer,
                prog: command[0].clone(),
                args: command[1..].to_vec(),
                state,
                saga,
            }
        });
        let mut outer = vec![ask.adapter];
        outer.extend(adapter.iter().cloned());
        Ok(Launch {
            adapter,
            boxed: BoxSpec {
                tool: Declares {
                    hook: hooked,
                    ..declares
                },
                bead: ask.bead.to_string(),
                id_prefix: ask.id_prefix.to_string(),
                state,
                init: ask.init.into(),
                command_uid: COMMAND_UID,
                outer,
                read_only: false,
                reviewer,
                builds: None,
                usage: (here && !ask.tool.usage_command.is_empty()).then(|| {
                    crate::boxed::UsageCheck {
                        dir: ask.run.join(spira_config::tool_usage::DIR),
                        source: crate::restrict::usage_source(ask.name, ask.tool, ask.signin),
                    }
                }),
            },
            tool: command,
        })
    }

    /// The tool's program and arguments.
    pub fn command(&self) -> (String, Vec<String>) {
        (self.tool[0].clone(), self.tool[1..].to_vec())
    }

    pub fn executor_box(&self) -> ExecutorBox {
        ExecutorBox {
            signin: self.boxed.tool.signin.clone(),
            addresses: self
                .boxed
                .tool
                .addresses
                .iter()
                .map(|a| format!("{}:{}", a.host, a.port))
                .collect(),
            dirs: self
                .boxed
                .tool
                .dirs
                .iter()
                .map(|d| d.display().to_string())
                .collect(),
            env: self.boxed.tool.env.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // covers: UC-safety-fences-39
    #[test_id(tacpd03)]
    #[test]
    fn a_release_activated_mid_session_does_not_change_the_fences_it_is_judged_by() {
        let d = testkit::TempDir::new("acp-activation");
        for release in ["a", "b"] {
            let hooks = d.join(release).join("spira/hooks");
            std::fs::create_dir_all(&hooks).unwrap();
            testkit::write_exe(hooks.join("dwarf-fence.sh"), "#!/bin/sh\n");
        }
        let current = d.join("current");
        std::os::unix::fs::symlink(d.join("a"), &current).unwrap();
        let launch = Launch::new(Ask {
            name: "a",
            signin: Path::new("s"),
            tool: &ToolSection {
                command: vec!["a".into()],
                ..ToolSection::default()
            },
            bead: "sp-x",
            id_prefix: "sp",
            run: &d.join("run"),
            home: &current.join("spira"),
            prod: None,
            work: &d.join("tree"),
            rules: None,
            system_bytes: 0,
            silence_secs: 600,
            saga: None,
            adapter: "adapter".into(),
            init: "init".into(),
        })
        .unwrap();
        std::fs::remove_file(&current).unwrap();
        std::os::unix::fs::symlink(d.join("b"), &current).unwrap();
        let at = launch.adapter.iter().position(|a| a == "--fence").unwrap();
        let fence = &launch.adapter[at + 1];
        let started_under = std::fs::canonicalize(d.join("a")).unwrap();
        assert!(
            fence.contains(&started_under.display().to_string()) && !fence.contains("current"),
            "{fence}"
        );
    }

    // covers: UC-safety-fences-39
    #[test_id(tacph01)]
    #[test]
    fn a_hooked_tool_is_asked_on_the_boxs_socket_and_never_runs_on_a_registered_executor() {
        let d = testkit::TempDir::new("acp-hook");
        let tool = ToolSection {
            command: vec!["~/bin/agy".into()],
            hook: Some("agy".into()),
            ..ToolSection::default()
        };
        let saga = d.join("saga");
        let launch = |saga: Option<&Path>| {
            Launch::new(Ask {
                name: "a",
                signin: Path::new("s"),
                tool: &tool,
                bead: "sp-x",
                id_prefix: "sp",
                run: &d.join("run"),
                home: &d.join("spira"),
                prod: None,
                work: &d.join("tree"),
                rules: None,
                system_bytes: 0,
                silence_secs: 600,
                saga,
                adapter: "adapter".into(),
                init: "init".into(),
            })
        };
        let here = launch(Some(&saga)).unwrap();
        assert!(here.boxed.tool.hook);
        let at = here.adapter.iter().position(|a| a == "--hook").unwrap();
        assert_eq!(
            Path::new(&here.adapter[at + 1]),
            d.join("run/sp-x.box/sock/hook.sock")
        );
        let reviewer = here.boxed.reviewer.unwrap();
        let at = reviewer.outer.iter().position(|a| a == "--hook").unwrap();
        assert_eq!(
            Path::new(&reviewer.outer[at + 1]),
            d.join("run/sp-x.review-box/sock/hook.sock")
        );
        assert_eq!(reviewer.prog, here.tool[0]);
        assert!(launch(None).unwrap_err().contains("installs no hook"));
    }
}
