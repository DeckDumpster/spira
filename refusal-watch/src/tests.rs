use super::*;

const NOW: i64 = 1_791_576_000;

fn cfg() -> Config {
    Config {
        window_secs: 86400,
        baseline: 5,
        repeat_secs: 86400,
    }
}

fn row(actor: &str, event: &str, n: u64) -> String {
    format!(
        r#"{{"actor":"{actor}","event":"{event}","from_state":"WORKING","refusal":"wrong_state","n":"{n}","first_at":"{}","last_at":"{}","examples":"sp-a@{},sp-b@{}"}}"#,
        NOW - 600,
        NOW - 60,
        NOW - 60,
        NOW - 600
    )
}

fn answer(rows: &[String]) -> String {
    format!(r#"{{"now":{NOW},"classes":[{}]}}"#, rows.join(","))
}

/// What is due from `rows` given the classes already filed: each one's title and body.
fn run(
    rows: &[String],
    state: &BTreeMap<String, i64>,
    c: &Config,
) -> Vec<(String, String, String)> {
    let (now, classes) = parse(&answer(rows)).unwrap();
    due(&classes, c, state, now)
        .into_iter()
        .map(|k| (k.key(), k.title(), body(k, c)))
        .collect()
}

#[test_id(twchwnb)]
#[test]
fn a_planted_class_over_baseline_is_filed_naming_caller_examples_and_times() {
    let filed = run(
        &[row("dwarf:sp-x", "Submit", 9), row("quiet", "Claim", 2)],
        &BTreeMap::new(),
        &cfg(),
    );
    assert_eq!(filed.len(), 1, "{filed:?}");
    let (_, title, body) = &filed[0];
    assert!(
        title.contains("Submit") && title.contains("dwarf:sp-x"),
        "{title}"
    );
    assert!(
        body.contains("Caller: dwarf:sp-x") && body.contains("- sp-a at 2026-10-09T"),
        "{body}"
    );
}

#[test_id(t0s1gyk)]
#[test]
fn a_class_at_or_under_baseline_is_not_filed() {
    let filed = run(
        &[row("a", "Submit", 5), row("b", "Claim", 1)],
        &BTreeMap::new(),
        &cfg(),
    );
    assert!(filed.is_empty(), "{filed:?}");
}

#[test_id(tknyxth)]
#[test]
fn a_class_repeats_once_per_window_and_not_per_event() {
    let rows = [row("a", "Submit", 50)];
    let first = run(&rows, &BTreeMap::new(), &cfg());
    assert_eq!(first.len(), 1);
    let filed_now: BTreeMap<String, i64> = [(first[0].0.clone(), NOW)].into();
    let second = run(&rows, &filed_now, &cfg());
    assert!(
        second.is_empty(),
        "same day, more refusals, still one filing: {second:?}"
    );
    let a_day_ago: BTreeMap<String, i64> = [(first[0].0.clone(), NOW - 86400)].into();
    assert_eq!(
        run(&rows, &a_day_ago, &cfg()).len(),
        1,
        "a day on it is filed again"
    );
}

#[test_id(t56jzao)]
#[test]
fn what_is_due_comes_worst_class_first() {
    let rows = [
        row("a", "Submit", 7),
        row("b", "Submit", 30),
        row("c", "Submit", 9),
    ];
    let filed = run(&rows, &BTreeMap::new(), &cfg());
    let titles: Vec<&str> = filed
        .iter()
        .map(|(_, t, _)| t.rsplit(' ').next().unwrap())
        .collect();
    assert_eq!(titles, ["b", "c", "a"]);
}

#[test_id(tfq3l6x)]
#[test]
fn an_answer_that_is_not_the_expected_shape_is_an_error() {
    assert!(parse("").is_err());
    assert!(parse(r#"{"classes":[]}"#).is_err());
    assert!(parse(r#"{"now":1}"#).is_err());
    assert_eq!(parse(r#"{"now":1,"classes":[]}"#).unwrap().1.len(), 0);
}

#[test_id(t8eg9ca)]
#[test]
fn iso_formats_epochs() {
    assert_eq!(iso(0), "1970-01-01T00:00:00Z");
    assert_eq!(iso(1_791_576_000), "2026-10-09T20:00:00Z");
}

struct Scripted(std::sync::Mutex<Vec<Vec<String>>>, i32);

impl spira_store::lc_call::Transport for Scripted {
    fn exchange(
        &self,
        argv: &[String],
        _: Option<&str>,
        _: std::time::Duration,
    ) -> Result<spira_store::lc_call::Reply, String> {
        self.0.lock().unwrap().push(argv.to_vec());
        Ok(spira_store::lc_call::Reply {
            code: self.1,
            out: "{\"now\":1}".into(),
            err: String::new(),
            read_ended: false,
        })
    }
}

/// sp-ipwlic: the refusals are read over the store client; a non-zero answer is an error.
#[test_id(t74maxe)]
#[test]
fn refusals_are_read_through_the_store_client() {
    let t = std::sync::Arc::new(Scripted(Default::default(), 0));
    let c = spira_store::lc_call::LcClient::over(t.clone(), true);
    assert_eq!(read_refusals(&c, 86400).unwrap(), "{\"now\":1}");
    assert_eq!(
        *t.0.lock().unwrap(),
        vec![vec!["ops-refusals".to_string(), "86400".to_string()]]
    );
    let refused = spira_store::lc_call::LcClient::over(
        std::sync::Arc::new(Scripted(Default::default(), 2)),
        true,
    );
    assert!(read_refusals(&refused, 60)
        .unwrap_err()
        .contains("exited 2"));
}

#[test_id(txdfafg)]
#[test]
fn a_refusal_class_incident_declares_it_has_no_clear() {
    assert_eq!(
        incident::intake::declaration_of(declare),
        incident::clear::no_clear()
    );
}
