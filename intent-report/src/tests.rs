use super::*;

const T0: u64 = 1_790_640_000; // 2026-09-29T00:00:00Z

fn ts(off: u64) -> String {
    tsd::iso_utc(T0 + off)
}

fn all() -> Window {
    Window {
        from: 0,
        to: u64::MAX,
    }
}

fn gate_row(
    off: u64,
    status: &str,
    reason: &str,
    waited: u64,
    ran: u64,
    mode: &str,
    bt: &str,
) -> String {
    format!(
        "{{\"ts\":\"{}\",\"host\":\"h\",\"family\":\"gate-run\",\"status\":\"{status}\",\"reason\":\"{reason}\",\"waited_secs\":{waited},\"ran_secs\":{ran},\"wall_secs\":{},\"gate_mode\":\"{mode}\",\"branch_type\":\"{bt}\"}}\n",
        ts(off),
        waited + ran
    )
}

#[test_id(t3omokx)]
#[test]
fn gate_log_line_skips_waited_ms_as_reason() {
    let t = gate_log_line("2026-09-29T00:00:10Z spira b waited=0s ran=1s rc=0 pass waited_ms=340").unwrap();
    assert_eq!(t.reason, "pass");
}

#[test_id(twiihbp)]
#[test]
fn durations_and_iso_times_both_parse() {
    assert_eq!(parse_when("24h", T0), Some(T0 - 86_400));
    assert_eq!(parse_when("90m", T0), Some(T0 - 5_400));
    assert_eq!(parse_when("7d", T0), Some(T0 - 7 * 86_400));
    assert_eq!(parse_when("30s", T0), Some(T0 - 30));
    assert_eq!(parse_when("2026-09-29", T0 + 5), Some(T0));
    assert_eq!(parse_when("soon", T0), None);
}

#[test_id(t9cpiur)]
#[test]
fn quantiles_interpolate_and_say_nothing_on_no_data() {
    assert_eq!(quantile(&[], 0.5), None);
    assert_eq!(quantile(&[10.0, 20.0], 0.5), Some(15.0));
    assert_eq!(quantile(&[3.0, 1.0, 2.0], 0.5), Some(2.0));
    assert_eq!(quantile(&[1.0, 9.0], 1.0), Some(9.0));
}

#[test_id(tstt7ud)]
#[test]
fn gate_log_lines_backfill_status_type_and_mode() {
    let t = gate_log_line("2026-09-29T00:00:10Z spira concierge/sp-a waited=5s ran=100s rc=0 pass compose=unit phases=fences:30,build:40,test:30").unwrap();
    assert_eq!(t.ts, T0 + 10);
    assert_eq!((t.status.as_str(), t.reason.as_str()), ("PASS", "pass"));
    assert_eq!(
        (t.branch_type.as_str(), t.gate_mode.as_str()),
        ("rust-only", "unit")
    );
    assert_eq!(t.wall(), 105.0);
    assert!(t.from_log);
    let t = gate_log_line("2026-09-29T00:00:10Z spira b waited=0s ran=907s rc=75 timeout").unwrap();
    assert_eq!(t.status, "NO_VERDICT");
    assert_eq!(
        (t.branch_type.as_str(), t.gate_mode.as_str()),
        ("unknown", "")
    );
    let t = gate_log_line("2026-09-29T00:00:10Z spira b waited=0s ran=1s rc=76 base-red compose=suites(mode) phases=gate:1").unwrap();
    assert_eq!(
        (t.status.as_str(), t.gate_mode.as_str()),
        ("BASE_FAIL", "suites")
    );
    let t = gate_log_line("2026-09-29T00:00:10Z spira b waited=0s ran=1s rc=1 branch-red compose=suites(script) phases=gate:1").unwrap();
    assert_eq!(
        (t.status.as_str(), t.branch_type.as_str()),
        ("FAIL", "bash-touching")
    );
    assert_eq!(
        t.gate_mode, "unit",
        "only unit mode composes suites for a reason other than the mode"
    );
    let t = gate_log_line(
        "2026-09-29T00:00:10Z spira b waited=0s ran=1s rc=0 compose=fences phases=fences:1",
    )
    .unwrap();
    assert_eq!(
        (t.reason.as_str(), t.branch_type.as_str()),
        ("", "nothing-buildable")
    );
    assert!(gate_log_line("garbage").is_none());
    assert!(gate_log_line("").is_none());
}

#[test_id(tcucdtz)]
#[test]
fn gate_log_is_read_only_before_the_first_gate_run_row() {
    let log = "2026-09-29T00:00:10Z spira a waited=0s ran=10s rc=0 pass\n\
               2026-09-29T00:01:40Z spira b waited=0s ran=10s rc=75 timeout\n";
    let rows = gate_row(60, "PASS", "pass", 0, 20, "unit", "rust-only");
    let t = trials(&rows, Some(log), all());
    assert_eq!(
        t.len(),
        2,
        "the log line after the first row is not double-counted"
    );
    assert!(t[0].from_log && !t[1].from_log);
    assert_eq!(trials(&rows, None, all()).len(), 1);
    let w = Window {
        from: T0 + 30,
        to: T0 + 90,
    };
    assert_eq!(
        trials(&rows, Some(log), w).len(),
        1,
        "the window applies to both"
    );
}

#[test_id(td7vub2)]
#[test]
fn the_report_prints_every_intent_measure_against_its_target() {
    let mut rows = String::new();
    rows += &gate_row(1, "PASS", "pass", 10, 110, "unit", "rust-only"); // 120
    rows += &gate_row(2, "PASS", "pass", 0, 200, "unit", "rust-only"); // 200
    rows += &gate_row(3, "PASS", "pass", 0, 140, "unit", "rust-only"); // 140
    rows += &gate_row(4, "PASS", "cached", 0, 0, "unit", "rust-only");
    rows += &gate_row(
        5,
        "NO_VERDICT",
        "timeout",
        0,
        900,
        "suites",
        "bash-touching",
    );
    rows += &gate_row(6, "FAIL", "branch-red", 0, 400, "suites", "bash-touching");
    let ra = format!(
        "{{\"ts\":\"{a}\",\"family\":\"round-attribution\",\"outcome\":\"owner\",\"owner\":\"sp-1\",\"attribution_secs\":\"600\"}}\n\
         {{\"ts\":\"{a}\",\"family\":\"round-attribution\",\"outcome\":\"owner\",\"owner\":\"sp-2\",\"attribution_secs\":\"1000\"}}\n\
         {{\"ts\":\"{a}\",\"family\":\"round-attribution\",\"outcome\":\"unsettled\",\"owner\":\"\",\"attribution_secs\":\"\"}}\n\
         {{\"ts\":\"{a}\",\"family\":\"round-attribution\",\"outcome\":\"flaky\",\"owner\":\"\",\"attribution_secs\":\"30\"}}\n",
        a = ts(7)
    );
    let st = format!(
        "{{\"ts\":\"{a}\",\"family\":\"suite-timing\",\"suite\":\"test-a.sh\",\"wall_secs\":100,\"bd_calls\":4,\"bd_ms\":20000}}\n\
         {{\"ts\":\"{a}\",\"family\":\"suite-timing\",\"suite\":\"test-b.sh\",\"wall_secs\":100,\"bd_calls\":0,\"bd_ms\":0}}\n\
         {{\"ts\":\"{a}\",\"family\":\"suite-timing\",\"suite\":\"__batch__\",\"wall_secs\":999,\"bd_calls\":0,\"bd_ms\":0}}\n",
        a = ts(8)
    );
    let le = format!(
        "{{\"ts\":\"{}\",\"family\":\"landing-event\",\"bead\":\"sp-1\",\"state\":\"CERTIFIED\"}}\n\
         {{\"ts\":\"{}\",\"family\":\"landing-event\",\"bead\":\"sp-1\",\"state\":\"LANDED\"}}\n\
         {{\"ts\":\"{}\",\"family\":\"landing-event\",\"bead\":\"sp-1\",\"state\":\"LANDED\"}}\n",
        ts(10),
        ts(70),
        ts(72)
    );
    let out = render(
        &Inputs {
            gate_run: &rows,
            gate_log: None,
            round_attribution: &ra,
            suite_timing: &st,
            landing_event: &le,
            landing_event_error: None,
            round_vm_timing: "",
        },
        all(),
    );
    assert!(
        out.contains("gate trials: 6 (6 from gate-run rows, 0 backfilled"),
        "{out}"
    );
    assert!(
        out.contains(
            "TARGET median certification, rust-only: 140 s over 3 passes vs <= 180 s -> MET"
        ),
        "the cached pass is not a certification: {out}"
    );
    assert!(
        out.contains("cached verdicts (no work, excluded above): 1"),
        "{out}"
    );
    assert!(
        out.contains("2. No-verdict share: 1 / 6 = 16.7% vs < 5% -> NOT MET"),
        "{out}"
    );
    assert!(out.contains("      1  timeout"), "{out}");
    assert!(out.contains("2 owned reds; median 800 s"), "{out}");
    assert!(out.contains("unsettled 1"), "{out}");
    assert!(
        out.contains("TARGET <= 900 s per member defect (max): NOT MET"),
        "{out}"
    );
    assert!(
        out.contains("2 suite runs of 2 suites; metered 1 (50.0%)"),
        "{out}"
    );
    assert!(
        out.contains("bd wall 20 s of 100 s metered suite wall (20.0%)"),
        "{out}"
    );
    assert!(out.contains("test-a.sh"), "{out}");
    assert!(
        out.contains("5. Certified -> landed: 1 landings; median 60 s"),
        "{out}"
    );
}

#[test_id(tn6ru52)]
#[test]
fn an_empty_window_says_no_data_never_zero_or_met() {
    let out = render(
        &Inputs {
            gate_run: "",
            gate_log: None,
            round_attribution: "",
            suite_timing: "",
            landing_event: "",
            landing_event_error: None,
            round_vm_timing: "",
        },
        all(),
    );
    assert!(
        out.contains("rust-only: ? s over 0 passes vs <= 180 s -> NO DATA"),
        "{out}"
    );
    assert!(
        out.contains("No-verdict share: 0 / 0 = ? vs < 5% -> NO DATA"),
        "{out}"
    );
    assert!(out.contains("(max): NO DATA"), "{out}");
    assert!(out.contains("bd wait: ? (no metered suite run"), "{out}");
    assert!(!out.contains("-> MET"), "{out}");
}

#[test_id(ttkm299)]
#[test]
fn unmetered_suite_rows_are_not_reported_as_zero_wait() {
    let st = format!(
        "{{\"ts\":\"{}\",\"family\":\"suite-timing\",\"suite\":\"test-a.sh\",\"wall_secs\":5,\"bd_calls\":0,\"bd_ms\":0}}\n",
        ts(1)
    );
    let bd = bd_wait(&st, all());
    assert_eq!(bd["test-a.sh"].metered, 0);
    let out = render(
        &Inputs {
            gate_run: "",
            gate_log: None,
            round_attribution: "",
            suite_timing: &st,
            landing_event: "",
            landing_event_error: None,
            round_vm_timing: "",
        },
        all(),
    );
    assert!(
        out.contains("metered 0 (0.0%)") && out.contains("bd wait: ?"),
        "{out}"
    );
}

#[test_id(t8x3oel)]
#[test]
fn runner_trials_split_setup_from_suites_and_skip_rows_without_phases() {
    let row = |off: u64, extra: &str| {
        format!(
            "{{\"ts\":\"{}\",\"family\":\"suite-timing\",\"suite\":\"__batch__\",\"rc\":{}}}\n",
            ts(off),
            extra
        )
    };
    let st = [
        row(1, "0,\"wall_secs\":100"), // an old row: no setup_secs — skipped
        row(2, "0,\"wall_secs\":120,\"setup_secs\":20,\"phases\":\"resolve:0\",\"warm\":\"spare\""),
        row(3, "0,\"wall_secs\":200,\"setup_secs\":60,\"phases\":\"resolve:0\",\"warm\":\"cold\""),
        row(4, "2,\"wall_secs\":150,\"setup_secs\":150,\"phases\":\"up:150\",\"warm\":\"cold\""),
        format!(
            "{{\"ts\":\"{}\",\"family\":\"suite-timing\",\"suite\":\"test-a.sh\",\"rc\":0,\"wall_secs\":9,\"setup_secs\":1}}\n",
            ts(5)
        ),
    ]
    .concat();
    let rt = runner_trials(&st, all());
    assert_eq!(rt.len(), 3);
    let out = render(
        &Inputs {
            gate_run: "",
            gate_log: None,
            round_attribution: "",
            suite_timing: &st,
            landing_event: "",
            landing_event_error: None,
            round_vm_timing: "",
        },
        all(),
    );
    assert!(
        out.contains("6. Test-runner trials with phases: 3; setup median 60 s"),
        "{out}"
    );
    // suites+teardown of the two that reached the suites: 100 and 140 -> median 120
    assert!(out.contains("suites+teardown median 120 s"), "{out}");
    assert!(
        out.contains(
            "warm spare 1, cold on a warm slot 2, no warm path 0; cut at the setup share (rc 2): 1"
        ),
        "{out}"
    );
}

#[test_id(t9zu0n7)]
#[test]
fn suites_and_teardown_leave_out_the_seconds_testenv_excused_and_report_them_apart() {
    let st = format!(
        "{{\"ts\":\"{}\",\"family\":\"suite-timing\",\"suite\":\"__batch__\",\"rc\":0,\"wall_secs\":300,\"setup_secs\":20,\"excused_secs\":200}}\n",
        ts(1)
    );
    let out = render(
        &Inputs {
            gate_run: "",
            gate_log: None,
            round_attribution: "",
            suite_timing: &st,
            landing_event: "",
            landing_event_error: None,
            round_vm_timing: "",
        },
        all(),
    );
    assert!(out.contains("suites+teardown median 80 s"), "{out}");
    assert!(out.contains("build+admission median 200 s"), "{out}");
}

#[test_id(t00n3ps)]
#[test]
fn build_and_admission_are_taken_over_all_trials_counting_a_row_without_the_field_as_zero() {
    let row = |off: u64, extra: &str| {
        format!(
            "{{\"ts\":\"{}\",\"family\":\"suite-timing\",\"suite\":\"__batch__\",\"wall_secs\":500,\"setup_secs\":20,{extra}}}\n",
            ts(off)
        )
    };
    let st = [
        row(1, "\"rc\":0,\"excused_secs\":100"),
        row(2, "\"rc\":0"),
        row(3, "\"rc\":2,\"excused_secs\":400"),
    ]
    .concat();
    let out = render(
        &Inputs {
            gate_run: "",
            gate_log: None,
            round_attribution: "",
            suite_timing: &st,
            landing_event: "",
            landing_event_error: None,
            round_vm_timing: "",
        },
        all(),
    );
    assert!(out.contains("build+admission median 100 s, p90 340 s"), "{out}");
}

#[test_id(t0ytuh9)]
#[test]
fn the_report_shows_the_queue_wait_inside_ran_from_rows_and_the_log() {
    let row = format!(
        "{{\"ts\":\"{}\",\"family\":\"gate-run\",\"status\":\"PASS\",\"reason\":\"pass\",\"waited_secs\":0,\"ran_secs\":300,\"queue_secs\":120,\"branch_type\":\"rust-only\",\"gate_mode\":\"unit\"}}\n",
        ts(1)
    );
    let t = gate_log_line("2026-09-29T00:00:10Z spira b waited=0s ran=1s rc=75 queue compose=suites(mode) phases=gate:1 queue=40").unwrap();
    assert_eq!((t.reason.as_str(), t.queue), ("queue", 40.0));
    let out = render(
        &Inputs {
            gate_run: &row,
            gate_log: None,
            round_attribution: "",
            suite_timing: "",
            landing_event: "",
            landing_event_error: None,
            round_vm_timing: "",
        },
        all(),
    );
    assert!(
        out.contains("testenv queue wait inside ran: 1 of 1 trials waited; median 120 s"),
        "{out}"
    );
}

#[test_id(t5ftsra)]
#[test]
fn corpus_wall_pairs_each_run_with_load_and_counts_round_vm_rows_apart() {
    let b = |off: u64, suites: u64, wall: u64, ls: &str, le: &str, rc: u64| {
        format!(
            "{{\"ts\":\"{}\",\"family\":\"suite-timing\",\"suite\":\"__batch__\",\"rc\":{rc},\"suites\":{suites},\"wall_secs\":{wall}{ls}{le}}}\n",
            ts(off)
        )
    };
    let host = [
        b(1, 450, 700, ",\"load_start\":4.0", ",\"load_end\":6.0", 0),
        b(
            2,
            450,
            1400,
            ",\"load_start\":28.0",
            ",\"load_end\":32.0",
            0,
        ),
        b(3, 12, 30, "", "", 0),
        b(4, 450, 50, "", "", 2),
        b(5, 450, 800, "", "", 0),
    ]
    .concat();
    let vm = b(6, 460, 900, ",\"load_start\":2.0", "", 0);
    let runs = corpus_runs(&host, &vm, all());
    assert_eq!(runs.len(), 4, "partial and cut runs are not corpus runs");
    assert_eq!(runs[0].load, Some(5.0));
    assert_eq!(runs[2].load, None);
    assert!(runs[3].round_vm && !runs[0].round_vm);
    let inp = |vm: &'static str| Inputs {
        gate_run: "",
        gate_log: None,
        round_attribution: "",
        suite_timing: Box::leak(host.clone().into_boxed_str()),
        landing_event: "",
        landing_event_error: None,
        round_vm_timing: vm,
    };
    let r = render(&inp(Box::leak(vm.clone().into_boxed_str())), all());
    assert!(r.contains("4 runs (1 on the round VM)"), "{r}");
    assert!(r.contains("quiet (< 16) 2 runs median"), "{r}");
    assert!(r.contains("loaded 1 runs median 1400 s"), "{r}");
    assert!(render(&inp(""), all()).contains("under-count"));
}

#[test_id(ttpzqa0)]
#[test]
fn an_unreadable_landing_event_source_is_named_and_never_counted_as_zero_landings() {
    let out = render(
        &Inputs {
            gate_run: "",
            gate_log: None,
            round_attribution: "",
            suite_timing: "",
            landing_event: "",
            landing_event_error: Some("metrics-store-unreachable: 127.0.0.1:1 connect: refused; refusing to report"),
            round_vm_timing: "",
        },
        all(),
    );
    assert!(out.contains("5. Certified -> landed: UNAVAILABLE — metrics-store-unreachable"), "{out}");
    assert!(!out.contains("0 landings"), "{out}");
}

#[test_id(tjs9z4s)]
#[test]
fn landing_events_read_from_the_store_give_the_latencies_the_file_text_gave() {
    let at = ts;
    let file = format!(
        "{{\"ts\":\"{}\",\"host\":\"h\",\"family\":\"landing-event\",\"bead\":\"sp-1\",\"state\":\"CERTIFIED\"}}\n\
         {{\"ts\":\"{}\",\"host\":\"h\",\"family\":\"landing-event\",\"bead\":\"sp-1\",\"state\":\"LANDED\"}}\n\
         {{\"ts\":\"{}\",\"host\":\"h\",\"family\":\"landing-event\",\"bead\":\"sp-2\",\"state\":\"CERTIFIED\"}}\n\
         {{\"ts\":\"{}\",\"host\":\"h\",\"family\":\"landing-event\",\"bead\":\"sp-2\",\"state\":\"LANDED\",\"reason\":\"x\"}}\n",
        at(10),
        at(70),
        at(20),
        at(500)
    );
    let store = spira_otel::fixture::FakeStore::start();
    for line in file.lines() {
        tsd::store::push_row(Some(store.addr()), "landing-event", line).unwrap();
    }
    let from_store = landing_events(Some(store.addr()), 0).unwrap();
    let want = certified_to_landed(&file, all());
    assert_eq!(want.len(), 2);
    let mut got = certified_to_landed(&from_store, all());
    got.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let mut want = want;
    want.sort_by(|a, b| a.partial_cmp(b).unwrap());
    assert_eq!(got, want);
}

#[test_id(ta6p8y1)]
#[test]
fn an_empty_or_stopped_store_is_a_refusal_not_zero_landings() {
    let empty = spira_otel::fixture::FakeStore::start();
    assert!(landing_events(Some(empty.addr()), 0).unwrap_err().starts_with("metrics-store-no-series"));
    assert!(landing_events(None, 0).unwrap_err().starts_with("metrics-store-not-configured"));
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap().to_string();
    drop(l);
    assert!(landing_events(Some(&addr), 0).unwrap_err().starts_with("metrics-store-unreachable"));
}
