//! `agy`'s own pre-tool hook, for a tool that does not ask before every call: the socket it asks
//! on from the box, and which of its calls the fences can read.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::sync::mpsc::{channel, Receiver, Sender};

use saga::Kind;
use serde_json::{Map, Value};

/// One call the hook is waiting on.
pub struct Ask {
    pub line: String,
    pub reply: Sender<String>,
}

/// The calls the hook asks about, answered by the session as it runs.
pub struct HookSocket {
    pub asks: Receiver<Ask>,
}

impl HookSocket {
    pub fn bind(path: &Path) -> std::io::Result<HookSocket> {
        let _ = std::fs::remove_file(path);
        let listener = UnixListener::bind(path)?;
        let (to, asks) = channel();
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let to: Sender<Ask> = to.clone();
                std::thread::spawn(move || {
                    let mut line = String::new();
                    let Ok(from) = stream.try_clone() else { return };
                    if BufReader::new(from).read_line(&mut line).is_err() {
                        return;
                    }
                    let (reply, answer) = channel();
                    // A session that has ended drops the reply, and the hook refuses.
                    if to.send(Ask { line, reply }).is_ok() {
                        if let Ok(answer) = answer.recv() {
                            let _ = stream.write_all(answer.as_bytes());
                        }
                    }
                });
            }
        });
        Ok(HookSocket { asks })
    }
}

struct Tool {
    name: &'static str,
    kind: Kind,
    /// The argument the fences judge the call by.
    judged: &'static str,
    /// The others it may carry; any argument not listed makes the call unrecognised.
    also: &'static [&'static str],
}

/// Each of `agy`'s tools a session may use. A read tool's `judged` argument holds its path.
const TOOLS: [Tool; 7] = [
    Tool {
        name: "read_file",
        kind: Kind::Read,
        judged: "Path",
        also: &["StartLine", "EndLine", "ByteOffset"],
    },
    Tool {
        name: "write_file",
        kind: Kind::Edit,
        judged: "Path",
        also: &["Content", "Append", "Overwrite", "ArtifactMetadata"],
    },
    Tool {
        name: "edit_file",
        kind: Kind::Edit,
        judged: "Path",
        also: &["Edits", "Target", "Replacement", "ArtifactMetadata"],
    },
    Tool {
        name: "run_command",
        kind: Kind::Execute,
        judged: "CommandLine",
        also: &[
            "WaitMsBeforeAsync",
            "IsDaemon",
            "NotificationTimeoutSeconds",
        ],
    },
    // No `Input`: what is typed into a running command is a command no fence reads.
    Tool {
        name: "manage_task",
        kind: Kind::Other,
        judged: "Action",
        also: &["TaskId"],
    },
    Tool {
        name: "update_steps",
        kind: Kind::Think,
        judged: "steps",
        also: &[],
    },
    Tool {
        name: "search_web",
        kind: Kind::Fetch,
        judged: "query",
        also: &["domain"],
    },
];

/// Arguments every tool of `agy`'s may carry to describe itself.
const DESCRIBES: [&str; 2] = ["toolSummary", "toolAction"];

/// A call the fences can read.
pub(crate) struct Read {
    pub kind: Kind,
    /// Its arguments with the path a link leads to, where the named one is a link's.
    pub led: Option<Map<String, Value>>,
}

/// What the fences are to judge of a call, else why it is refused. `resolved` is where each of
/// its text arguments leads in the box, `work` the work tree there.
pub(crate) fn recognised(
    name: &str,
    args: &Map<String, Value>,
    resolved: &Value,
    work: &str,
) -> Result<Read, String> {
    let unread = |why: String| format!("unrecognised call: {why}");
    let tool = TOOLS
        .iter()
        .find(|t| t.name == name)
        .ok_or_else(|| unread(format!("no fence knows the tool `{name}`")))?;
    if let Some(key) = args
        .keys()
        .map(String::as_str)
        .find(|k| *k != tool.judged && !tool.also.contains(k) && !DESCRIBES.contains(k))
    {
        return Err(unread(format!("`{name}` has no argument `{key}` here")));
    }
    let judged = args
        .get(tool.judged)
        .ok_or_else(|| unread(format!("`{name}` names no `{}`", tool.judged)))?;
    if tool.kind != Kind::Think && !judged.is_string() {
        return Err(unread(format!("`{name}`'s `{}` is not text", tool.judged)));
    }
    let mut led = None;
    if tool.judged == "Path" {
        // As the box sees it: the work tree, and its scratch.
        let inside = |real: &&str| {
            [work, system_paths::TMP]
                .iter()
                .any(|root| Path::new(real).starts_with(root))
        };
        let real = resolved[tool.judged]
            .as_str()
            .filter(inside)
            .ok_or_else(|| {
                format!(
                    "{} is not a path inside the work tree.",
                    judged.as_str().unwrap_or_default()
                )
            })?;
        if judged.as_str() != Some(real) {
            let mut other = args.clone();
            other.insert(tool.judged.to_string(), real.into());
            led = Some(other);
        }
    }
    Ok(Read {
        kind: tool.kind,
        led,
    })
}
