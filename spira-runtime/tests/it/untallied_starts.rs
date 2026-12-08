//! A program started outside any effect is still counted, under the thread that started it.

use runtime::{Fields, WideSink};

use spira_otel::logs::LogSink;
use spira_otel::metrics::{fixture::Capture, MetricsSink};
use spira_runtime::sink::{OtlpSink, CHILDREN_STARTED};

#[test_id(t1s2r61)]
#[test]
fn a_program_started_on_a_named_thread_outside_any_effect_is_counted_under_that_thread() {
    const THREAD: &str = "source-outside-effects";
    std::thread::Builder::new()
        .name(THREAD.into())
        .spawn(|| {
            spira_config::bounded::bounded("true")
                .status()
                .map(|s| s.success())
        })
        .unwrap()
        .join()
        .unwrap()
        .unwrap();
    let d = testkit::TempDir::new("untallied-starts");
    let cap = Capture::start();
    let metrics = MetricsSink::new(Some(&cap.addr), "svc", std::time::Duration::from_secs(30));
    let sink = OtlpSink::production(LogSink::new(d.path(), "svc"), 64, metrics, false);
    sink.emit(&Fields::from([
        ("unit".to_string(), "dispatch".into()),
        ("outcome".to_string(), "ok".into()),
    ]));
    sink.close();
    let mine: Vec<_> = cap
        .settled()
        .into_iter()
        .filter(|g| g.name == CHILDREN_STARTED && g.label("task") == Some(THREAD))
        .collect();
    assert_eq!(
        mine.iter()
            .map(|g| (g.value, g.label("effect").unwrap_or(""), g.label("program")))
            .collect::<Vec<_>>(),
        [(1.0, "", Some("true"))]
    );
}
