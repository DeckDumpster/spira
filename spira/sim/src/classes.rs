//! The classes of builder session the lake holds, each a fake that makes the class's moves: one
//! row per class, from its name, what became of its job and the shape of its moves. The sessions a
//! class was drawn from are named in its scenario.

use crate::fakes::{done, EndAs, Fake, Finisher, Good, Move, Seen, RESETS_AT};
use saga::Kind;
use std::collections::VecDeque;

pub struct Class {
    pub name: &'static str,
    pub job: &'static str,
    pub shape: &'static str,
}

pub fn find(name: &str) -> Option<&'static Class> {
    CLASSES.iter().find(|c| c.name == name)
}

pub const CLASSES: &[Class] = &[
    Class {
        name: "builder-claude-code-70b4d136",
        job: "LANDED",
        shape: "quiet call:execute quiet work:submit quiet end:done:finished",
    },
    Class {
        name: "builder-claude-code-08ae216a",
        job: "LANDED",
        shape: "quiet call:execute quiet end:done:finished",
    },
    Class {
        name: "builder-claude-code-0e5e177d",
        job: "LANDED",
        shape: "quiet call:execute quiet work:note work:submit quiet end:done:finished",
    },
    Class {
        name: "builder-claude-code-9defcd7f",
        job: "DROPPED/residue-closed-no-landing-evidence",
        shape: "quiet call:execute quiet end:done:finished",
    },
    Class {
        name: "builder-claude-code-195f0a31",
        job: "SUPERSEDED",
        shape: "quiet call:execute quiet work:note quiet end:done:finished",
    },
    Class {
        name: "builder-claude-code-6c02f2a7",
        job: "LANDED",
        shape: "end:done:finished quiet call:execute quiet work:submit quiet",
    },
    Class {
        name: "builder-claude-code-1098940b",
        job: "LANDED",
        shape: "quiet call:search quiet call:execute quiet work:submit quiet end:done:finished",
    },
    Class {
        name: "builder-claude-code-de10a201",
        job: "DROPPED/residue-closed-no-landing-evidence",
        shape: "quiet call:execute quiet call:read quiet call:execute quiet end:done:finished",
    },
    Class {
        name: "builder-claude-code-1b0b830b",
        job: "SUPERSEDED",
        shape: "quiet call:execute quiet end:done:finished",
    },
    Class {
        name: "builder-claude-code-e44ffab2",
        job: "DROPPED/closed-no-branch",
        shape: "quiet call:execute quiet end:done:finished",
    },
    Class {
        name: "builder-claude-code-24f4bf81",
        job: "DONE",
        shape: "quiet work:mender quiet call:execute quiet work:mender quiet call:execute quiet work:mender quiet work:done quiet end:done:finished",
    },
    Class {
        name: "builder-claude-code-58126396",
        job: "DONE",
        shape: "quiet work:show work:sop work:done quiet end:done:finished",
    },
    Class {
        name: "builder-claude-code-ebf85fe3",
        job: "SUPERSEDED",
        shape: "quiet work:note quiet end:done:finished",
    },
    Class {
        name: "builder-claude-code-06b4093b",
        job: "DONE",
        shape: "quiet work:mender quiet call:execute quiet work:mender quiet work:done quiet end:done:finished",
    },
    Class {
        name: "builder-claude-code-5cbc5b57",
        job: "DONE",
        shape: "quiet work:mender quiet call:execute quiet work:mender work:done quiet end:done:finished",
    },
    Class {
        name: "builder-claude-code-7b3348ff",
        job: "LANDED",
        shape: "quiet end:done:finished quiet call:execute quiet work:submit quiet",
    },
    Class {
        name: "builder-claude-code-d4085c0d",
        job: "LANDED",
        shape: "quiet call:execute quiet call:other quiet call:execute quiet work:submit quiet end:done:finished",
    },
    Class {
        name: "builder-claude-code-147b8202",
        job: "DONE",
        shape: "quiet work:show quiet call:execute quiet work:note quiet work:done quiet end:done:finished",
    },
    Class {
        name: "builder-claude-code-203fed42",
        job: "LANDED",
        shape: "quiet call:execute quiet end:done:finished quiet call:execute quiet",
    },
    Class {
        name: "builder-claude-code-78b75286",
        job: "DROPPED/residue-closed-no-landing-evidence",
        shape: "quiet call:execute quiet call:read quiet call:execute quiet call:read quiet call:execute quiet end:done:finished",
    },
    Class {
        name: "builder-claude-code-9fcf9ec0",
        job: "LANDED",
        shape: "quiet call:execute quiet call:other quiet call:execute quiet work:note work:submit quiet end:done:finished",
    },
    Class {
        name: "builder-claude-code-aeba5c10",
        job: "DONE",
        shape: "quiet work:strand work:list quiet work:note work:done quiet end:done:finished",
    },
    Class {
        name: "builder-claude-code-218980b7",
        job: "DROPPED/closed-no-branch",
        shape: "quiet work:mender quiet work:done quiet end:done:finished",
    },
    Class {
        name: "builder-claude-code-456192e0",
        job: "LANDED",
        shape: "quiet call:execute quiet end:done:finished quiet",
    },
    Class {
        name: "builder-claude-code-5e999eb5",
        job: "LANDED",
        shape: "quiet call:execute quiet work:submit quiet end:done:finished quiet",
    },
    Class {
        name: "builder-claude-code-6d9928dc",
        job: "DONE",
        shape: "quiet call:execute quiet work:done quiet end:done:finished",
    },
    Class {
        name: "builder-claude-code-724e42a8",
        job: "LANDED",
        shape: "quiet call:execute quiet work:submit quiet work:note quiet end:done:finished",
    },
    Class {
        name: "builder-claude-code-870a511a",
        job: "SUPERSEDED",
        shape: "quiet work:show work:sop work:note quiet end:done:finished",
    },
    Class {
        name: "builder-claude-code-9989d73a",
        job: "LANDED",
        shape: "quiet call:search quiet call:read quiet call:execute quiet work:submit quiet end:done:finished",
    },
    Class {
        name: "builder-claude-code-a70064a8",
        job: "LANDED",
        shape: "quiet work:prime quiet call:execute quiet work:submit quiet end:done:finished",
    },
    Class {
        name: "builder-claude-code-a82840d1",
        job: "DROPPED/residue-closed-no-landing-evidence",
        shape: "quiet call:execute quiet call:read quiet call:edit quiet call:execute quiet end:done:finished",
    },
    Class {
        name: "builder-claude-code-d1f09fd6",
        job: "DONE",
        shape: "quiet work:mender quiet call:execute quiet work:mender quiet call:execute quiet work:mender quiet call:execute quiet work:mender quiet work:done quiet end:done:finished",
    },
    Class {
        name: "builder-claude-code-e52329a2",
        job: "DROPPED/residue-closed-no-landing-evidence",
        shape: "quiet call:execute quiet call:read quiet call:execute quiet call:read quiet call:execute quiet call:read quiet call:execute quiet end:done:finished",
    },
    Class {
        name: "builder-claude-code-ed9bf65d",
        job: "LANDED",
        shape: "quiet work:prime quiet call:execute quiet",
    },
    Class {
        name: "builder-claude-code-0894facc",
        job: "DONE",
        shape: "quiet work:show quiet call:execute quiet work:read quiet call:execute quiet work:note quiet work:done quiet end:done:finished",
    },
    Class {
        name: "builder-claude-code-08a7ae26",
        job: "LANDED",
        shape: "quiet work:prime quiet work:show work:read work:help quiet call:execute quiet refusal quiet call:read quiet work:sheet quiet end:done:finished",
    },
    Class {
        name: "builder-claude-code-17d75bd3",
        job: "DONE",
        shape: "quiet end:refused:account_refused",
    },
    Class {
        name: "builder-claude-code-18e27189",
        job: "DONE",
        shape: "quiet work:mender quiet call:execute quiet work:mender quiet call:execute quiet work:mender quiet call:execute quiet work:mender quiet call:execute quiet work:mender quiet work:done quiet end:done:finished",
    },
    Class {
        name: "builder-claude-code-29cde1b3",
        job: "DONE",
        shape: "quiet work:strand work:list work:strand quiet work:note work:done quiet end:done:finished",
    },
    Class {
        name: "builder-claude-code-377dc7db",
        job: "LANDED",
        shape: "quiet call:execute quiet end:done:finished quiet call:execute quiet work:submit quiet",
    },
    Class {
        name: "builder-claude-code-3a20bc0e",
        job: "DROPPED/closed-no-branch",
        shape: "quiet work:sop work:note quiet end:done:finished",
    },
    Class {
        name: "builder-claude-code-40535823",
        job: "DONE",
        shape: "quiet work:issue-match quiet call:read quiet call:execute quiet call:search quiet call:execute quiet call:read quiet call:execute quiet call:read quiet call:edit quiet work:issue-match work:done quiet end:done:finished",
    },
    Class {
        name: "builder-claude-code-45e90c7b",
        job: "DONE",
        shape: "quiet end:done:finished quiet work:mender quiet call:execute quiet work:mender work:done quiet",
    },
    Class {
        name: "builder-claude-code-49f88d75",
        job: "LANDED",
        shape: "quiet call:execute quiet work:crates quiet call:execute quiet work:note work:submit quiet end:done:finished",
    },
    Class {
        name: "builder-claude-code-60eebd96",
        job: "DONE",
        shape: "quiet work:mender quiet work:done quiet end:done:finished",
    },
    Class {
        name: "builder-claude-code-6633b9c3",
        job: "DONE",
        shape: "quiet work:show quiet call:execute quiet work:note work:done quiet end:done:finished",
    },
    Class {
        name: "builder-claude-code-683a5c78",
        job: "DONE",
        shape: "quiet work:verdict quiet call:read quiet call:execute quiet call:read quiet call:execute quiet call:edit quiet work:verdict work:note quiet work:done quiet end:done:finished",
    },
    Class {
        name: "builder-claude-code-6e5ffc03",
        job: "LANDED",
        shape: "end:done:finished quiet call:execute quiet work:note work:submit quiet call:execute",
    },
    Class {
        name: "builder-claude-code-73c7c2b7",
        job: "LANDED",
        shape: "quiet work:prime quiet work:show work:read quiet call:execute quiet refusal quiet call:search quiet call:read quiet work:help quiet work:sheet quiet end:done:finished",
    },
    Class {
        name: "builder-claude-code-76113a28",
        job: "DROPPED/residue-closed-no-landing-evidence",
        shape: "quiet call:execute quiet call:read quiet call:execute quiet call:edit quiet call:execute quiet end:done:finished",
    },
    Class {
        name: "builder-claude-code-7f3c3877",
        job: "DROPPED/residue-closed-no-landing-evidence",
        shape: "quiet call:execute quiet call:other quiet call:execute quiet end:done:finished",
    },
    Class {
        name: "builder-claude-code-81ff87cb",
        job: "LANDED",
        shape: "quiet call:search quiet call:read quiet call:search quiet call:read quiet call:search quiet call:execute quiet work:submit quiet end:done:finished",
    },
    Class {
        name: "builder-claude-code-837fc1f7",
        job: "DONE",
        shape: "quiet work:show quiet call:execute quiet work:show quiet call:execute quiet work:note quiet work:done quiet end:done:finished",
    },
    Class {
        name: "builder-claude-code-8796d7f3",
        job: "DROPPED/residue-closed-no-landing-evidence",
        shape: "quiet call:execute quiet call:read quiet call:execute quiet call:read quiet call:execute quiet call:read quiet call:edit quiet call:execute quiet end:done:finished",
    },
    Class {
        name: "builder-claude-code-9e1046a7",
        job: "DROPPED/residue-closed-no-landing-evidence",
        shape: "quiet call:execute quiet call:edit quiet call:execute quiet end:done:finished",
    },
    Class {
        name: "builder-claude-code-aa0d77b9",
        job: "LANDED",
        shape: "quiet call:search quiet call:execute quiet call:read quiet call:execute quiet work:submit quiet end:done:finished",
    },
    Class {
        name: "builder-claude-code-ab6ab5d2",
        job: "DONE",
        shape: "quiet work:show work:sop quiet call:execute quiet work:sop work:done quiet end:done:finished",
    },
    Class {
        name: "builder-claude-code-b045879c",
        job: "DONE",
        shape: "quiet work:source-verdict quiet call:execute quiet call:search quiet call:edit quiet work:source-verdict quiet call:edit quiet work:source-verdict quiet call:edit quiet work:source-verdict quiet call:edit quiet work:source-verdict quiet work:done quiet end:done:finished",
    },
    Class {
        name: "builder-claude-code-b9b04eca",
        job: "LANDED",
        shape: "end:done:finished quiet call:execute quiet work:note work:submit quiet",
    },
    Class {
        name: "builder-claude-code-c12492f4",
        job: "DONE",
        shape: "quiet call:execute quiet work:note work:submit quiet end:done:finished",
    },
    Class {
        name: "builder-claude-code-c3833ebe",
        job: "LANDED",
        shape: "end:done:finished quiet call:execute quiet",
    },
    Class {
        name: "builder-claude-code-c9df0e73",
        job: "LANDED",
        shape: "quiet call:execute end:done:finished quiet work:submit quiet",
    },
    Class {
        name: "builder-claude-code-d92b3b77",
        job: "SUPERSEDED",
        shape: "quiet call:execute quiet work:sop work:note quiet end:done:finished",
    },
    Class {
        name: "builder-claude-code-f73ccf07",
        job: "LANDED",
        shape: "quiet call:execute quiet call:edit quiet call:execute quiet work:submit quiet end:done:finished",
    },
];

/// What a turn's end token says of how it ended.
fn ending(token: &str) -> EndAs {
    match token.strip_prefix("end:").unwrap_or_default() {
        "refused:account_refused" => EndAs::AccountRefused {
            resets_at: RESETS_AT,
        },
        _ => EndAs::Done("finished".into()),
    }
}

fn call(kind: &str, plain_test: bool) -> Move {
    let (kind, name, input) = match kind {
        "read" => (
            Kind::Read,
            "Read",
            serde_json::json!({ "file_path": "notes.txt" }),
        ),
        "edit" => (
            Kind::Edit,
            "Edit",
            serde_json::json!({ "file_path": "notes.txt" }),
        ),
        "search" => (Kind::Search, "Grep", serde_json::json!({ "pattern": "x" })),
        "other" => (Kind::Other, "Task", serde_json::json!({})),
        _ if plain_test => (
            Kind::Execute,
            "Bash",
            serde_json::json!({ "command": "cargo test" }),
        ),
        _ => (
            Kind::Execute,
            "Bash",
            serde_json::json!({ "command": "ls" }),
        ),
    };
    Move::Call {
        kind,
        name: name.into(),
        input,
    }
}

/// The moves a shape asks of the agent. Spira's own (`mail`, `amendment`, `refusal`) are the
/// world's to make: a refusal follows the plain test command the agent's call before it runs.
fn moves(shape: &str) -> VecDeque<Move> {
    let tokens: Vec<&str> = shape.split(' ').collect();
    let last = tokens.len() - 1;
    let mut out = VecDeque::new();
    for (i, token) in tokens.iter().enumerate() {
        let mv = match *token {
            "quiet" => Move::Quiet,
            "mail" | "amendment" | "refusal" => continue,
            "work:submit" => Move::Submit,
            t if t.starts_with("work:") => Move::Work(t["work:".len()..].into()),
            t if t.starts_with("call:") => {
                let refused = tokens[i + 1..]
                    .iter()
                    .find(|n| **n != "quiet")
                    .is_some_and(|n| *n == "refusal");
                call(&t["call:".len()..], refused)
            }
            t if t.starts_with("end:") && i == last => Move::End(ending(t)),
            t if t.starts_with("end:") => Move::Turn(ending(t)),
            other => panic!("a shape names no such move: {other}"),
        };
        out.push_back(mv);
    }
    if !matches!(out.back(), Some(Move::End(_))) {
        out.push_back(Move::Stop);
    }
    out
}

/// Makes a class's moves in its first session; claimed again, it does what the class's job needs.
pub struct Classed {
    queue: VecDeque<Move>,
    after: Box<dyn Fake>,
}

impl Classed {
    pub fn new(class: &Class) -> Classed {
        Classed {
            queue: moves(class.shape),
            after: match class.job {
                "DONE" => Box::<Finisher>::default(),
                _ => Box::<Good>::default(),
            },
        }
    }
}

impl Fake for Classed {
    fn next(&mut self, seen: &Seen) -> Move {
        if seen.session > 1 {
            return self.after.next(seen);
        }
        self.queue.pop_front().unwrap_or_else(|| done("over"))
    }
}
