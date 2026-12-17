//! `events`: one event stream's records, read from VictoriaLogs. A local read: no store call.

use std::time::Duration;

use spira_otel::vlogs::{quote, EventRecord, Logs, LogsError, Select};

use crate::{CANNOT_TELL, REFUSED};

pub(crate) const VERB: &str = "events";
const MAX_LIMIT: usize = 1_000;
const BODY_WIDTH: usize = 200;
const DEADLINE: Duration = Duration::from_secs(5);

const HELP: &str = "\
spira-lc events --stream <stream> --since <ISO> --limit <n> [--until <ISO>]

Prints one event stream's records from VictoriaLogs (SPIRA_VICTORIALOGS_URL), oldest first,
one per line, tab separated: time (UTC), message, bead id, correlation, body. An absent field
is `-`. It only queries: nothing in the store changes.

  --stream <stream>  the event stream, matched exactly (required)
  --since <ISO>      records at or after this time, YYYY-MM-DDTHH:MM:SS[.f](Z|+HH:MM) (required)
  --until <ISO>      records before this time, in the same form (optional)
  --limit <n>        print at most n records, the earliest ones; 1 to {MAX} (required)
  -h, --help         print this and exit

The body is cut to {WIDTH} characters. The store has {DEADLINE} seconds to answer.

Exit codes: 0 the store answered (no records prints nothing); 2 cannot tell: it did not answer
in time, refused the query or answered unreadably; 3 refused: a bad argument or no store URL.
";

/// The store as this verb asks it: one read.
pub(crate) trait Store {
    fn records(&self, select: &Select, deadline: Duration) -> Result<Vec<EventRecord>, LogsError>;
}

impl Store for Logs {
    fn records(&self, select: &Select, deadline: Duration) -> Result<Vec<EventRecord>, LogsError> {
        self.event_records(select, deadline)
    }
}

impl<S: Store> Store for &S {
    fn records(&self, select: &Select, deadline: Duration) -> Result<Vec<EventRecord>, LogsError> {
        (**self).records(select, deadline)
    }
}

#[derive(Debug)]
struct Ask {
    stream: String,
    since: String,
    until: Option<String>,
    limit: usize,
}

const FLAGS: [&str; 4] = ["--stream", "--since", "--limit", "--until"];

fn parse(args: &[String]) -> Result<Ask, String> {
    let mut given: [Option<&str>; 4] = [None; 4];
    let mut bare = None;
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        let Some(at) = FLAGS.iter().position(|f| f == arg) else {
            if arg.starts_with('-') {
                return Err(format!("unknown flag {arg:?}; see -h"));
            }
            bare.get_or_insert(arg);
            continue;
        };
        let value = rest
            .next()
            .filter(|v| !v.starts_with("--"))
            .ok_or_else(|| format!("{arg} needs a value"))?;
        if given[at].replace(value).is_some() {
            return Err(format!("{arg} is given twice"));
        }
    }
    if let Some(word) = bare {
        let meant = FLAGS
            .iter()
            .zip(given)
            .find(|(_, v)| v.is_none())
            .map_or("a flag", |(f, _)| f);
        return Err(format!(
            "{word:?} is a bare word; arguments are named: did you mean {meant} {word:?}?"
        ));
    }
    let [stream, since, limit, until] = given;
    let required = |v: Option<&str>, flag: &str| {
        v.filter(|v| !v.is_empty())
            .map(str::to_string)
            .ok_or_else(|| format!("{flag} is required"))
    };
    let stream = required(stream, "--stream")?;
    let since = required(since, "--since")?;
    let limit = required(limit, "--limit")?;
    let limit = limit
        .parse::<usize>()
        .ok()
        .filter(|n| (1..=MAX_LIMIT).contains(n))
        .ok_or_else(|| {
            format!("--limit must be a whole number from 1 to {MAX_LIMIT}, not {limit:?}")
        })?;
    for (flag, time) in [("--since", Some(since.as_str())), ("--until", until)] {
        if let Some(time) = time.filter(|t| !is_time(t)) {
            return Err(format!(
                "{flag} must be YYYY-MM-DDTHH:MM:SS[.f](Z|+HH:MM), not {time:?}"
            ));
        }
    }
    Ok(Ask {
        stream,
        since,
        until: until.map(str::to_string),
        limit,
    })
}

/// Whether `text` has the digits and punctuation of `shape`, where `0` stands for any digit.
fn shaped(text: &str, shape: &str) -> bool {
    text.len() == shape.len()
        && text.bytes().zip(shape.bytes()).all(|(b, s)| match s {
            b'0' => b.is_ascii_digit(),
            _ => b == s,
        })
}

/// A date and time of day with an explicit zone.
fn is_time(text: &str) -> bool {
    let Some((head, tail)) = text.split_at_checked(19) else {
        return false;
    };
    let tail = match tail.strip_prefix('.') {
        Some(fraction) => {
            let zone = fraction.trim_start_matches(|c: char| c.is_ascii_digit());
            if zone.len() == fraction.len() {
                return false;
            }
            zone
        }
        None => tail,
    };
    shaped(head, "0000-00-00T00:00:00")
        && (tail == "Z"
            || tail
                .strip_prefix(['+', '-'])
                .is_some_and(|z| shaped(z, "00:00")))
}

fn logsql(stream: &str, limit: usize) -> String {
    format!(
        "stream:={} | sort by (_time) | limit {limit}",
        quote(stream)
    )
}

fn request(ask: &Ask) -> Select {
    Select::query(&logsql(&ask.stream, ask.limit))
        .between(&ask.since, ask.until.as_deref())
        .time_limit(DEADLINE)
}

/// The order of two UTC times as the store writes them, whose fractions vary in length.
fn order(time: &str) -> Option<(String, String)> {
    let (head, tail) = time.strip_suffix('Z')?.split_at_checked(19)?;
    let fraction = tail.strip_prefix('.').unwrap_or(tail);
    Some((head.to_string(), format!("{fraction:0<9}")))
}

/// `text` as one cell of a line: no tab, newline or terminal control.
fn cell(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

fn render(records: Vec<EventRecord>, limit: usize) -> Result<String, LogsError> {
    let field = |v: &str| match v {
        "" => "-".to_string(),
        v => cell(v),
    };
    let mut timed = records
        .into_iter()
        .map(|r| {
            order(&r.time)
                .map(|at| (at, r))
                .ok_or_else(|| LogsError::Malformed("a record has no UTC time".into()))
        })
        .collect::<Result<Vec<_>, _>>()?;
    timed.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(timed
        .iter()
        .take(limit)
        .map(|(_, r)| {
            let cut: String = field(&r.body).chars().take(BODY_WIDTH).collect();
            format!(
                "{}\t{}\t{}\t{}\t{cut}\n",
                field(&r.time),
                field(&r.message),
                field(&r.bead_id),
                field(&r.correlation),
            )
        })
        .collect())
}

/// The verb as the command line runs it: records and help on stdout, a refusal on stderr.
pub(crate) fn run(args: &[String]) -> i32 {
    let url = || spira_config::process::cfg("SPIRA_VICTORIALOGS_URL");
    let (code, out) = answer(args, url, Logs::new);
    if code == 0 {
        print!("{out}");
    } else {
        eprintln!("{out}");
    }
    code
}

/// The exit code and the text: records or help on 0, one error line otherwise.
pub(crate) fn answer<S: Store>(
    args: &[String],
    url: impl FnOnce() -> Result<String, String>,
    open: impl FnOnce(&str) -> Result<S, LogsError>,
) -> (i32, String) {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        let help = HELP
            .replace("{MAX}", &MAX_LIMIT.to_string())
            .replace("{WIDTH}", &BODY_WIDTH.to_string())
            .replace("{DEADLINE}", &DEADLINE.as_secs().to_string());
        return (0, help);
    }
    let said = |code: i32, what: String| (code, cell(&format!("spira-lc {VERB}: {what}")));
    let ask = match parse(args) {
        Ok(ask) => ask,
        Err(e) => return said(REFUSED, e),
    };
    let url = match url() {
        Ok(url) => url,
        Err(e) => return said(REFUSED, e),
    };
    let store = match open(&url) {
        Ok(store) => store,
        Err(e) => return said(REFUSED, e.to_string()),
    };
    match store
        .records(&request(&ask), DEADLINE)
        .and_then(|records| render(records, ask.limit))
    {
        Ok(out) => (0, out),
        Err(LogsError::Unreachable(e)) => said(
            CANNOT_TELL,
            format!(
                "no answer from {url} within the {}s deadline: {e}",
                DEADLINE.as_secs()
            ),
        ),
        Err(e) => said(CANNOT_TELL, format!("{url}: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::time::Duration;

    use spira_otel::vlogs::{EventRecord, LogsError, Select};

    use super::*;

    const URL: &str = "http://store.invalid:9428";

    struct Fake {
        answer: Result<Vec<EventRecord>, LogsError>,
        asked: RefCell<Vec<(String, Duration)>>,
    }

    impl Fake {
        fn holding(records: Vec<EventRecord>) -> Fake {
            Fake {
                answer: Ok(records),
                asked: RefCell::default(),
            }
        }

        fn silent() -> Fake {
            Fake {
                answer: Err(LogsError::Unreachable(
                    "store.invalid:9428 read: timed out".into(),
                )),
                asked: RefCell::default(),
            }
        }
    }

    impl Store for Fake {
        fn records(
            &self,
            request: &Select,
            deadline: Duration,
        ) -> Result<Vec<EventRecord>, LogsError> {
            let asked = (request.target().to_string(), deadline);
            self.asked.borrow_mut().push(asked);
            self.answer.clone()
        }
    }

    fn argv(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    fn line(extra: &[&str]) -> Vec<String> {
        let mut a = argv(&["--stream", "duty/x", "--since", "2026-12-11T04:00:00Z"]);
        a.extend(argv(extra));
        a
    }

    fn ask(args: &[String], store: &Fake) -> (i32, String) {
        answer(
            args,
            || Ok(URL.to_string()),
            |url| {
                assert_eq!(url, URL);
                Ok(store)
            },
        )
    }

    fn record(time: &str, message: &str) -> EventRecord {
        EventRecord {
            time: time.into(),
            message: message.into(),
            bead_id: "sp-a".into(),
            correlation: "c-1".into(),
            body: "b".into(),
            ..EventRecord::default()
        }
    }

    // covers: UC-cockpit-observability-53
    #[test_id(t5ym6pp)]
    #[test]
    fn records_print_oldest_first_one_per_line_with_the_five_fields() {
        let store = Fake::holding(vec![
            record("2026-12-11T04:00:03Z", "third"),
            record("2026-12-11T04:00:02.5Z", "second"),
            EventRecord {
                bead_id: String::new(),
                correlation: "c-0".into(),
                body: "two\nlines\t\u{1b}[1m".into(),
                ..record("2026-12-11T04:00:02Z", "first")
            },
        ]);
        let (code, out) = ask(&line(&["--limit", "10"]), &store);
        assert_eq!(code, 0, "{out}");
        assert_eq!(
            out,
            "2026-12-11T04:00:02Z\tfirst\t-\tc-0\ttwo lines  [1m\n\
             2026-12-11T04:00:02.5Z\tsecond\tsp-a\tc-1\tb\n\
             2026-12-11T04:00:03Z\tthird\tsp-a\tc-1\tb\n"
        );
    }

    // covers: UC-cockpit-observability-53
    #[test_id(t7345f4)]
    #[test]
    fn a_long_body_is_cut_to_the_fixed_width() {
        let mut long = record("2026-12-11T04:00:00Z", "m");
        long.body = "é".repeat(BODY_WIDTH + 7);
        let (_, out) = ask(&line(&["--limit", "1"]), &Fake::holding(vec![long]));
        let body = out.trim_end().rsplit('\t').next().unwrap();
        assert_eq!(body, "é".repeat(BODY_WIDTH));
    }

    // covers: UC-cockpit-observability-53
    #[test_id(t6s97q5)]
    #[test]
    fn at_most_limit_records_print_and_a_limit_over_the_ceiling_is_refused() {
        let five = (1..=5)
            .rev()
            .map(|n| record(&format!("2026-12-11T04:00:0{n}Z"), &format!("m{n}")))
            .collect();
        let store = Fake::holding(five);
        let (code, out) = ask(&line(&["--limit", "2"]), &store);
        assert_eq!(code, 0, "{out}");
        let msgs: Vec<&str> = out.lines().map(|l| l.split('\t').nth(1).unwrap()).collect();
        assert_eq!(msgs, ["m1", "m2"]);

        for over in [MAX_LIMIT + 1, 0] {
            let store = Fake::holding(vec![]);
            let (code, out) = ask(&line(&["--limit", &over.to_string()]), &store);
            assert_eq!(code, REFUSED, "{out}");
            assert!(out.contains(&MAX_LIMIT.to_string()), "{out}");
            assert!(store.asked.borrow().is_empty());
        }
        assert_eq!(
            ask(&line(&["--limit", &MAX_LIMIT.to_string()]), &store).0,
            0
        );
    }

    // covers: UC-cockpit-observability-53
    #[test_id(tyh0ax4)]
    #[test]
    fn a_store_that_does_not_answer_is_one_error_line_naming_the_url_and_deadline() {
        let store = Fake::silent();
        let (code, out) = ask(&line(&["--limit", "2"]), &store);
        assert_eq!(code, CANNOT_TELL, "{out}");
        assert_eq!(out.lines().count(), 1, "{out}");
        assert!(out.contains(URL) && out.contains("5s deadline"), "{out}");
        assert_eq!(store.asked.borrow()[0].1, Duration::from_secs(5));
    }

    // covers: UC-cockpit-observability-53
    #[test_id(tyjbyq0)]
    #[test]
    fn the_request_is_a_select_query_bounded_by_stream_window_and_limit() {
        let store = Fake::holding(vec![]);
        let args = argv(&[
            "--stream",
            "a\" | delete",
            "--since",
            "2026-12-11T04:00:00Z",
            "--until",
            "2026-12-11T05:00:00-07:00",
            "--limit",
            "7",
        ]);
        assert_eq!(ask(&args, &store), (0, String::new()));
        let target = store.asked.borrow()[0].0.clone();
        assert!(
            target.starts_with("/select/logsql/query?query="), // not a path: VictoriaLogs URL path
            "{target}"
        );
        assert_eq!(
            logsql("a\" | delete", 7),
            "stream:=\"a\\\" | delete\" | sort by (_time) | limit 7"
        );
        assert_eq!(
            target,
            Select::query(&logsql("a\" | delete", 7))
                .between("2026-12-11T04:00:00Z", Some("2026-12-11T05:00:00-07:00"))
                .time_limit(DEADLINE)
                .target()
        );
        assert!(target.ends_with("&timeout=5s"), "{target}");
        assert!(
            target.contains("&start=2026-12-11T04%3A00%3A00Z&end="),
            "{target}"
        );
    }

    // covers: UC-cockpit-observability-53
    #[test_id(tyejgu2)]
    #[test]
    fn a_bare_word_is_refused_naming_the_flag_it_should_have_been() {
        let store = Fake::holding(vec![]);
        for (args, flag) in [
            (argv(&["sp-x"]), "--stream"),
            (argv(&["--stream", "s", "2026-12-11T04:00:00Z"]), "--since"),
            (line(&["9"]), "--limit"),
            (line(&["--limit", "1", "later"]), "--until"),
        ] {
            let (code, out) = ask(&args, &store);
            assert_eq!(code, REFUSED, "{args:?}: {out}");
            assert!(
                out.contains(flag) && out.lines().count() == 1,
                "{args:?}: {out}"
            );
        }
        assert!(store.asked.borrow().is_empty());
    }

    // covers: UC-cockpit-observability-53
    #[test_id(tdx22qi)]
    #[test]
    fn a_missing_unknown_repeated_or_unreadable_argument_is_refused_by_name() {
        let store = Fake::holding(vec![]);
        for (args, named) in [
            (
                argv(&["--since", "2026-12-11T04:00:00Z", "--limit", "1"]),
                "--stream",
            ),
            (argv(&["--stream", "s", "--limit", "1"]), "--since"),
            (line(&[]), "--limit"),
            (line(&["--limit"]), "--limit"),
            (line(&["--limit", "many"]), "--limit"),
            (line(&["--limit", "1", "--limit", "2"]), "--limit"),
            (line(&["--limit", "1", "--follow"]), "--follow"),
            (line(&["--limit", "1", "--until", "yesterday"]), "--until"),
            (
                argv(&[
                    "--stream",
                    "s",
                    "--since",
                    "2026-12-11 04:00",
                    "--limit",
                    "1",
                ]),
                "--since",
            ),
        ] {
            let (code, out) = ask(&args, &store);
            assert_eq!(code, REFUSED, "{args:?}: {out}");
            assert!(out.contains(named), "{args:?}: {out}");
        }
        assert!(store.asked.borrow().is_empty());
    }

    // covers: UC-cockpit-observability-53
    #[test_id(tbkn5jp)]
    #[test]
    fn a_missing_store_url_is_refused_and_help_needs_no_config() {
        let no_url = || Err("SPIRA_VICTORIALOGS_URL: unset".to_string());
        let no_store = |_: &str| -> Result<&Fake, LogsError> { panic!("no url, no store") };
        let (code, out) = answer(&line(&["--limit", "1"]), no_url, no_store);
        assert_eq!(code, REFUSED, "{out}");
        assert!(out.contains("SPIRA_VICTORIALOGS_URL"), "{out}");
        let (code, out) = answer(
            &line(&["--limit", "1"]),
            || Ok(String::new()),
            spira_otel::vlogs::Logs::new,
        );
        assert_eq!(code, REFUSED, "{out}");

        let (code, help) = answer(&argv(&["-h"]), no_url, no_store);
        assert_eq!(code, 0);
        for word in [
            "--stream", "--since", "--until", "--limit", "-h", "Exit", " 0 ", " 2 ", " 3 ",
        ] {
            assert!(help.contains(word), "{word}: {help}");
        }
    }

    // covers: UC-cockpit-observability-53
    #[test_id(te7t8ak)]
    #[test]
    fn a_record_without_a_utc_time_is_not_printed_as_one() {
        let store = Fake::holding(vec![record("", "m")]);
        let (code, out) = ask(&line(&["--limit", "1"]), &store);
        assert_eq!(code, CANNOT_TELL, "{out}");
    }
}
