//! A session on a tool that speaks the Agent Client Protocol: the shipped adapter is the client,
//! outside the box, and the tool is inside it.

use std::path::{Path, PathBuf};

use spira_config::ToolSection;
use system_paths::boxed::{SIGNIN, WORK};

use crate::boxed::{Address, BoxSpec, Declares, COMMAND_UID};
use crate::executor::ExecutorBox;

pub struct Ask<'a> {
    pub tool: &'a ToolSection,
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
        let home =
            std::fs::canonicalize(ask.home).map_err(|e| format!("{}: {e}", ask.home.display()))?;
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
        let mut adapter: Vec<String> = ["acp", "--cwd", WORK].map(String::from).to_vec();
        let mut flag = |name: &str, value: String| adapter.extend([name.to_string(), value]);
        if let Some(mode) = &ask.tool.ask_mode {
            flag("--ask-mode", mode.clone());
        }
        flag("--system-bytes", ask.system_bytes.to_string());
        flag("--silence-secs", ask.silence_secs.to_string());
        flag("--work-mail", work_mail.display().to_string());
        if let Some(saga) = ask.saga {
            flag("--saga", saga.display().to_string());
        }
        for fence in fences {
            flag("--fence", fence);
        }
        adapter.push("--".to_string());

        let inside = |word: &String| match word.strip_prefix("~/") {
            Some(rest) => format!("{SIGNIN}/{rest}"),
            None => word.clone(),
        };
        let addresses = ask
            .tool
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
        if ask.tool.command.is_empty() {
            return Err("the tool names no command".to_string());
        }
        let mut outer = vec![ask.adapter];
        outer.extend(adapter.iter().cloned());
        Ok(Launch {
            adapter,
            boxed: BoxSpec {
                tool: Declares {
                    signin: ask.tool.signin.clone(),
                    addresses,
                    dirs: ask.tool.dirs.iter().map(PathBuf::from).collect(),
                    env: ask.tool.env.clone(),
                },
                bead: ask.bead.to_string(),
                id_prefix: ask.id_prefix.to_string(),
                state,
                init: ask.init.into(),
                command_uid: COMMAND_UID,
                outer,
            },
            tool: ask.tool.command.iter().map(inside).collect(),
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
        }
    }
}
