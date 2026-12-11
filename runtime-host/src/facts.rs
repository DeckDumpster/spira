//! The facts a decider declared, fetched from the lifecycle store's door for the scheduler.

use std::path::PathBuf;
use std::time::Duration;

use decider::{Arg, Ask, Facts, LiveItem};
use runtime::facts::FactSource;
use serde_json::Value;

/// How long the scheduler waits on the store for one fetch before the decider is told it is unavailable.
pub const FETCH_BOUND: Duration = Duration::from_secs(5);

pub use decider::STORE_CALL;

/// Runs the [`STORE_CALL`] request `input` on the store at `socket`, held to `bound`, with its body
/// as the call's stdin; the answer is what the call printed.
pub fn store_call(
    socket: &std::path::Path,
    bound: Duration,
    input: &str,
) -> Result<String, String> {
    let argv = decider::store_argv(input)
        .ok_or_else(|| format!("{STORE_CALL} was asked with {input:?}, which is no argv"))?;
    let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
    let body = decider::store_body(input);
    let client = spira_store::lc_call::LcClient::socket(socket);
    task_kernel::world::lc_bounded(&client, bound, Duration::ZERO, &argv, body.as_deref())
}

pub struct StoreFacts {
    pub lc_socket: PathBuf,
    pub bound: Duration,
}

impl StoreFacts {
    /// A read the in-process view holds is answered from it (a stale view refuses, it never
    /// reaches the store); anything else goes to the store's socket.
    fn read(&self, argv: &[&str]) -> Result<String, String> {
        match store_view::held_read(argv) {
            Some(held) => held.map_err(|e| e.to_string()),
            None => {
                let client = spira_store::lc_call::LcClient::socket(&self.lc_socket);
                task_kernel::world::lc_bounded(&client, self.bound, Duration::ZERO, argv, None)
            }
        }
    }

    fn live(&self) -> Result<Vec<LiveItem>, String> {
        let listed = self.read(&["list", "--live"])?; // BDQ_READ_CONSIDERED="the spira-lc lifecycle door, not a bd read"
        live_items(&listed)
    }
}

impl FactSource for StoreFacts {
    fn fetch(&self, _task: &str, asks: &[Ask]) -> Result<Facts, String> {
        let mut facts = Facts::default();
        for ask in asks {
            match ask {
                Ask::LiveLifecycle => facts.live = self.live()?,
                Ask::Read { fact, argv } => {
                    let mut owned: Vec<String> = vec![];
                    let mut named_none = false;
                    for a in argv {
                        match a {
                            Arg::Text(t) => owned.push(t.clone()),
                            Arg::Carried { pointer, .. } => {
                                return Err(format!(
                                    "{fact}: {pointer} reached the store unresolved"
                                ))
                            }
                            Arg::Ids(picks) => {
                                let ids = decider::ids_of(picks, &facts.reads);
                                named_none |= ids.is_empty();
                                owned.push(ids.join(","));
                            }
                        }
                    }
                    if named_none {
                        facts.reads.insert(fact.clone(), "[]".into());
                        continue;
                    }
                    let argv: Vec<&str> = owned.iter().map(String::as_str).collect();
                    let printed = self.read(&argv)?; // BDQ_READ_CONSIDERED="the decider's declared control-store read, made under its name"
                    facts.reads.insert(fact.clone(), printed);
                }
                Ask::WikiDirty | Ask::Published { .. } | Ask::Carry { .. } => {}
            }
        }
        Ok(facts)
    }
}

/// The live list as the store prints it, as the rows a decider is given.
pub fn live_items(listed: &str) -> Result<Vec<LiveItem>, String> {
    let rows: Vec<Value> =
        serde_json::from_str(listed).map_err(|e| format!("live list unparsed: {e}"))?;
    rows.iter().map(live_item).collect()
}

fn live_item(r: &Value) -> Result<LiveItem, String> {
    let id = r["bead_id"]
        .as_str()
        .ok_or_else(|| format!("live row without a bead_id: {r}"))?;
    let builder_claims: u32 = match &r["builder_claims"] {
        Value::String(s) => s
            .trim()
            .parse()
            .map_err(|e| format!("{id}: builder_claims {s:?} unparsed: {e}"))?,
        Value::Number(n) => n
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .ok_or_else(|| format!("{id}: builder_claims {n} unparsed"))?,
        other => return Err(format!("{id}: builder_claims is {other}, not a number")),
    };
    let session_ends = r["session_ends"]
        .as_array()
        .ok_or_else(|| format!("{id}: session_ends is {}, not a list", r["session_ends"]))?
        .clone();
    Ok(LiveItem {
        id: id.to_string(),
        builder_claims,
        session_ends,
    })
}

#[cfg(test)]
mod tests {
    #[test_id(t07m3rc)]
    #[test]
    fn a_store_call_with_no_argv_is_refused_by_name_before_the_store_is_reached() {
        let refused = super::store_call(
            std::path::Path::new("absent.sock"),
            std::time::Duration::from_millis(10),
            "[]",
        );
        let why = refused.expect_err("no argv is no call");
        assert!(
            why.contains("store.call") && why.contains("no argv"),
            "{why}"
        );
    }

    use super::*;

    fn row(extra: &str) -> String {
        format!(r#"[{{"bead_id":"sp-a",{extra}}}]"#)
    }

    #[test_id(tx6d4kq)]
    #[test]
    fn a_claim_count_is_read_from_a_string_or_a_number_and_the_session_ends_come_with_it() {
        for claims in [r#""4""#, "4"] {
            let items = live_items(&row(&format!(
                r#""builder_claims":{claims},"session_ends":[{{"claim":1}}]"#
            )))
            .expect("a well-formed row");
            assert_eq!(
                (
                    items[0].id.as_str(),
                    items[0].builder_claims,
                    items[0].session_ends.len()
                ),
                ("sp-a", 4, 1),
                "{claims}"
            );
        }
    }

    #[test_id(tn3v8yc)]
    #[test]
    fn a_row_the_store_printed_malformed_refuses_the_whole_list_naming_the_row() {
        for (listed, said) in [
            ("not json".to_string(), "live list unparsed"),
            (
                r#"[{"builder_claims":1,"session_ends":[]}]"#.into(),
                "without a bead_id",
            ),
            (
                row(r#""builder_claims":"x","session_ends":[]"#),
                "sp-a: builder_claims",
            ),
            (
                row(r#""builder_claims":-1,"session_ends":[]"#),
                "sp-a: builder_claims",
            ),
            (
                row(r#""builder_claims":null,"session_ends":[]"#),
                "not a number",
            ),
            (
                row(r#""builder_claims":1,"session_ends":"none""#),
                "not a list",
            ),
        ] {
            let why = live_items(&listed).expect_err(&listed);
            assert!(why.contains(said), "{listed}: {why}");
        }
    }

    fn recording_store(
        socket: &std::path::Path,
    ) -> std::thread::JoinHandle<(Vec<String>, Option<String>)> {
        use std::io::{BufRead, Read, Write};
        let listener = std::os::unix::net::UnixListener::bind(socket).expect("binds");
        std::thread::spawn(move || {
            let (stream, _) = listener.accept().expect("a call arrives");
            let mut reader = std::io::BufReader::new(&stream);
            let mut head = String::new();
            reader.read_line(&mut head).expect("a head line");
            let head: Value = serde_json::from_str(&head).expect("the head is json");
            let (argv, len) = match &head {
                Value::Array(_) => (head.clone(), None),
                _ => (head["argv"].clone(), head["len"].as_u64()),
            };
            let argv = serde_json::from_value(argv).expect("an argv");
            let body = len.map(|n| {
                let mut bytes = vec![0; n as usize];
                reader.read_exact(&mut bytes).expect("the body");
                String::from_utf8(bytes).expect("utf8 body")
            });
            (&stream)
                .write_all(b"{\"exit_code\":0,\"len\":2}\nok")
                .expect("answers");
            (argv, body)
        })
    }

    #[test_id(t1ardt8)]
    #[test]
    fn a_store_call_with_a_body_hands_the_store_the_argv_and_the_body_as_stdin_and_one_without_hands_none(
    ) {
        let dir = testkit::TempDir::new("facts-body");
        let argv = ["create", "--title", "t", "--body-file", "-"];
        let body = "first line\nsecond line\n";
        for (input, stdin) in [
            (
                decider::Request::store_call_with_body("k", &argv, body, 1_000).input,
                Some(body),
            ),
            (decider::Request::store_call("k", &argv, 1_000).input, None),
        ] {
            let socket = dir.join(if stdin.is_some() {
                "body.sock"
            } else {
                "bare.sock"
            });
            let store = recording_store(&socket);
            let answer = store_call(&socket, Duration::from_secs(5), &input);
            let (reached, read) = store.join().expect("the store recorded the call");
            assert_eq!(answer.as_deref(), Ok("ok"), "{input}");
            assert_eq!(reached, argv, "{input}");
            assert_eq!(read.as_deref(), stdin, "{input}");
        }
    }

    #[test_id(tk9p2wb)]
    #[test]
    fn a_store_that_never_answers_is_unavailable_to_the_decider_within_the_bound() {
        let dir = testkit::TempDir::new("facts-silent");
        let socket = dir.join("lc.sock");
        let listener = std::os::unix::net::UnixListener::bind(&socket).expect("binds");
        let held = std::thread::spawn(move || {
            let (stream, _) = listener.accept().expect("a call arrives");
            let mut sink = std::io::sink();
            let _ = std::io::copy(&mut &stream, &mut sink);
        });
        let facts = StoreFacts {
            lc_socket: socket,
            bound: Duration::from_millis(200),
        };
        let why = facts
            .fetch("t", &[Ask::LiveLifecycle])
            .expect_err("no answer");
        assert!(why.contains("store unavailable"), "{why}");
        drop(held);
    }
}
