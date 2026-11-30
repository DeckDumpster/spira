//! `frame`/`render`/`paint` — assemble one frame for a pane of a given size, cut it to what
//! the pane can actually show, and paint it without flicker.
//!
//! The elastic sections are rendered IN FULL first, then cut to their `share`d allocation —
//! building them first is what makes the allocator honest: it is told what each section
//! could actually use, rather than a guess made before the data was read.
//!
//! INDICES ARE POSITIONAL: NOW=0, NEXT=1, UNLANDED=2, RECENT=3, INFLOW=4, CI=5. Adding a
//! section in the middle shifts every index after it in `frame`'s `spec` array.

use super::model::Snapshot;
use super::sections::*;
use super::share::{share, Spec};

pub struct FrameInputs<'a> {
    pub snapshot_content: &'a str,
    pub snapshot_exists: bool,
    pub cols: i64,
    pub hhmm: String,
    /// Seconds since the cockpit's writer task last fired, from the scheduler; `None` with no
    /// answer from it, which reads as stale.
    pub writer_age: Option<i64>,
    pub snap_stale_s: i64,
    /// The WORKING rows `(bead, phase)`; None when the lifecycle store cannot answer.
    pub working: Option<Vec<(String, String)>>,
    pub trace_lines: i64,
    pub halt: HaltState,
    pub drain: DrainState,
    pub run_dir: String,
    pub mismatch_alt: Option<String>,
    pub renderer_rev: String,
    pub collector_rev: String,
    pub tok_win_spark: String,
    pub now: i64,
    pub deadman_secs: i64,
}

pub fn frame(rows: i64, cols_in: i64, inputs: &FrameInputs) -> Vec<String> {
    let cols = if cols_in > 0 { cols_in } else { 80 };
    let snap = Snapshot::parse_at(inputs.snapshot_content, inputs.now);
    let stalled = Snapshot::stalled_probes(inputs.snapshot_content);

    let head = header_line(
        &snap,
        cols,
        &inputs.hhmm,
        inputs.writer_age,
        inputs.snap_stale_s,
        &stalled,
        inputs.snapshot_exists,
        &inputs.run_dir,
        inputs.mismatch_alt.as_deref(),
        &inputs.halt,
        &inputs.drain,
        inputs.now,
        inputs.deadman_secs,
    );
    let goodput_rows = super::goodput::sections_section(&snap, cols, inputs.deadman_secs, inputs.now);
    let slots: Vec<String> = std::iter::once(slots_line(&snap)).chain(bound_line(&snap)).collect();
    let tokens = tokens_section(
        &snap,
        cols,
        &TokensExtra {
            renderer_rev: &inputs.renderer_rev,
            collector_rev: &inputs.collector_rev,
            tok_win_spark: &inputs.tok_win_spark,
        },
    );
    let now_v = now_section(&snap, cols, inputs.working.as_deref(), inputs.trace_lines);
    let next_v = next_section(&snap, cols);
    let unlanded = queue_section(&snap, cols);
    let recent = recent_section(&snap, cols, inputs.snapshot_exists);
    let inflow = inflow_section(&snap, cols);
    let ci = ci_section(&snap, cols);
    let standing = standing_lines(&snap, cols);
    let round = super::round::round_section(&snap, cols, inputs.now, rows);
    let flow = flow_lines(&snap);
    let inflight = super::inflight::inflight_section(&snap, cols, inputs.now);

    let want = [
        now_v.len() as i64,
        next_v.len() as i64,
        (unlanded.len() as i64).min(MAX_SECTION_ROWS),
        recent.len() as i64,
        inflow.len() as i64,
        (ci.len() as i64).min(MAX_SECTION_ROWS),
    ];

    let nb = (NEXT_BASE_ROWS + 1).min(want[1]);
    let rb = RECENT_BASE_ROWS.min(want[3]);
    let ib = (INFLOW_BASE_ROWS + 1).min(want[4]);

    let specs = [
        Spec::new(want[0], want[0], true),
        Spec::new(nb, want[1], false),
        Spec::new(want[2], want[2], true),
        Spec::new(rb, want[3], false),
        Spec::new(ib, want[4], false),
        Spec::new(want[5], want[5], true),
    ];

    let fixed = head.len() as i64 + slots.len() as i64 + tokens.len() as i64 + round.len() as i64 + inflight.len() as i64 + flow.len() as i64 + standing.len() as i64 + goodput_rows.len() as i64;
    let give = share(rows, fixed, &specs);

    let mut out = Vec::new();
    out.extend(head);
    out.extend(slots);
    out.extend(goodput_rows);
    out.extend(tokens);
    out.extend(round);
    out.extend(inflight);
    out.extend(flow);
    out.extend(now_v.into_iter().take(give[0].max(0) as usize));
    out.extend(next_v.into_iter().take(give[1].max(0) as usize));
    out.extend(unlanded.into_iter().take(give[2].max(0) as usize));
    out.extend(recent.into_iter().take(give[3].max(0) as usize));
    out.extend(inflow.into_iter().take(give[4].max(0) as usize));
    out.extend(ci.into_iter().take(give[5].max(0) as usize));
    out.extend(standing);
    out
}

/// `render <rows> <cols>` — `frame`, cut to what the pane can actually show, with the drop
/// count marked on the header line rather than silently scrolling the top away.
pub fn render(rows: i64, cols: i64, inputs: &FrameInputs) -> Vec<String> {
    let mut all = frame(rows, cols, inputs);
    let n = all.len() as i64;
    if rows > 0 && n > rows {
        let drop = n - rows;
        if let Some(first) = all.first_mut() {
            first.push_str(&format!("  {}\u{25be}{drop}{}", super::colors::DIM, super::colors::RST));
        }
        all.truncate(rows as usize);
    }
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_inputs() -> FrameInputs<'static> {
        FrameInputs {
            snapshot_content: "",
            snapshot_exists: false,
            cols: 80,
            hhmm: "12:00".to_string(),
            writer_age: Some(0),
            snap_stale_s: 60,
            working: Some(Vec::new()),
            trace_lines: 2,
            halt: HaltState { stamp_exists: false, since: String::new(), why: String::new(), sentinel_active: Some(true) },
            drain: DrainState { stamp_mtime: None },
            run_dir: "run".to_string(),
            mismatch_alt: None,
            renderer_rev: String::new(),
            collector_rev: String::new(),
            tok_win_spark: String::new(),
            now: 1000,
            deadman_secs: 300,
        }
    }

    fn strip(s: &str) -> String {
        let mut o = String::new();
        let mut esc = false;
        for c in s.chars() {
            if esc { if c.is_ascii_alphabetic() { esc = false } } else if c == '\x1b' { esc = true } else { o.push(c) }
        }
        o
    }

    fn slots_frame(snap: &'static str, rows: i64) -> String {
        let mut i = base_inputs();
        i.snapshot_content = snap;
        i.snapshot_exists = true;
        render(rows, 80, &i).iter().map(|l| strip(l)).collect::<Vec<_>>().join("\n")
    }

    #[test_id(tuamfgp)]
    #[test]
    fn slots_row_shows_live_ceiling_and_free_without_a_split() {
        let out = slots_frame("SP_SLOTS_LIVE='3'\nSP_SLOTS_CEILING='8'\nSP_SLOTS_FREE='5'\nSP_SLOTS_POOL='8'\n", 0);
        assert!(out.contains("SLOTS   3/8  5 free"), "{out}");
        assert!(!out.contains("lanes") && !out.contains("builders"), "{out}");
    }

    fn bound_frame(bound: &str) -> String {
        slots_frame(Box::leak(format!("SP_SLOTS_LIVE='3'\nSP_SLOTS_CEILING='8'\nSP_SLOTS_FREE='5'\nSP_BOUND='{bound}'\n").into_boxed_str()), 0)
    }

    #[test_id(t0ljx5l)]
    #[test]
    fn the_bound_row_shows_held_limit_waiting_and_no_backfill_when_over() {
        assert!(bound_frame("build-disk 9 7 3 1").contains("BOUND   build-disk 9 of 7 held, 3 waiting, no backfill"));
        assert!(bound_frame("build-disk 5 7 0 0").contains("BOUND   build-disk 5 of 7 held, 0 waiting\n"));
        assert!(bound_frame("build-disk 5 7 0 0;memory 2 4 1 0").contains("BOUND   build-disk 5 of 7 held, 0 waiting  \u{b7}  memory 2 of 4 held, 1 waiting"));
        assert!(bound_frame("?").contains("BOUND   ? \u{2014} the scheduler did not answer"));
    }

    #[test_id(tm1rgv8)]
    #[test]
    fn the_bound_row_is_absent_when_no_class_has_a_limit() {
        assert!(!bound_frame("").contains("BOUND"));
        assert!(!slots_frame("SP_SLOTS_LIVE='3'\nSP_SLOTS_CEILING='8'\nSP_SLOTS_FREE='5'\n", 0).contains("BOUND"));
    }

    #[test_id(tu0bl1r)]
    #[test]
    fn an_over_class_renders_in_warn() {
        let mut i = base_inputs();
        i.snapshot_content = "SP_BOUND='build-disk 9 7 3 1'\n";
        i.snapshot_exists = true;
        let row = render(0, 80, &i).into_iter().find(|l| l.contains("BOUND")).unwrap();
        assert!(row.contains(&format!("{}build-disk 9 of 7", crate::health::colors::WARN)), "{row:?}");
    }

    #[test_id(tn8qnip)]
    #[test]
    fn no_frame_from_a_full_snapshot_says_lane() {
        let snap = "SP_SLOTS_LIVE='3'\nSP_SLOTS_CEILING='8'\nSP_SLOTS_FREE='5'\nSP_SLOTS_POOL='8'\nSP_BOUND='build-disk 9 7 3 1;memory 2 4 1 0'\nSP_SLOTS_PENDING='ceiling 9'\nSP_SLOTS_DIRECTED='2'\nSP_MAIL_UNREAD='1'\nSP_MAIL_OLDEST_AGE='60'\nSP_MAIL_N='1'\nSP_MAIL0='60|NEW|a message'\nSP_QUEUE_DEPTH='2'\nSP_DWARF_N='1'\nSP_DWARF0_NAME='ada'\nSP_DWARF0_BEAD='sp-w1'\n";
        for rows in [0, 8, 30] {
            let out = slots_frame(snap, rows).to_lowercase();
            assert!(!out.contains("lane"), "{out}");
        }
    }

    #[test_id(tjarv6h)]
    #[test]
    fn slots_row_shows_a_pending_re_pin_and_the_directed_count() {
        let out = slots_frame("SP_SLOTS_LIVE='7'\nSP_SLOTS_CEILING='7'\nSP_SLOTS_FREE='0'\nSP_SLOTS_PENDING='ceiling 9'\nSP_SLOTS_WAITS='the batcher to finish the round it is driving'\nSP_SLOTS_DIRECTED='2'\n", 0);
        assert!(out.contains("7/7  0 free  config ceiling 9 pending, waiting for the batcher to finish the round it is driving  (2 directed)"), "{out}");
        let silent = slots_frame("SP_SLOTS_LIVE='1'\nSP_SLOTS_CEILING='4'\nSP_SLOTS_FREE='3'\nSP_SLOTS_UNCONFIRMED='1'\n", 0);
        assert!(silent.contains("scheduler not answering"), "{silent}");
        let quiet = slots_frame("SP_SLOTS_LIVE='1'\nSP_SLOTS_CEILING='4'\nSP_SLOTS_FREE='3'\nSP_SLOTS_PENDING=''\nSP_SLOTS_DIRECTED='0'\n", 0);
        assert!(!quiet.contains("pending") && !quiet.contains("directed"), "{quiet}");
    }

    #[test_id(thmy1vs)]
    #[test]
    fn slots_row_shows_question_on_failed_probe() {
        let out = slots_frame("SP_SLOTS_LIVE='1'\nSP_SLOTS_CEILING='4'\nSP_SLOTS_FREE='3'\nSP_SLOTS_POOL='4'\n", 0);
        assert!(out.contains("1/4  3 free"), "{out}");
        let bad = slots_frame("SP_SLOTS_LIVE='?'\nSP_SLOTS_CEILING='?'\nSP_SLOTS_FREE='?'\n", 0);
        assert!(bad.contains("? free"), "{bad}");
    }

    // covers: UC-cockpit-observability-26
    #[test_id(txhkzn0)]
    #[test]
    fn the_pane_renders_mail_queue_land_and_lease_keys_and_none_of_the_retired_labels() {
        let snap = "SP_AT='1000'\nSP_MAIL_UNREAD='1'\nSP_MAIL_OLDEST_AGE='60'\nSP_MAIL_N='3'\n\
            SP_MAIL0='60|NEW|a new message'\nSP_MAIL1='120|READ|a read message'\nSP_MAIL2='180|DONE|a done message'\n\
            SP_QUEUE_DEPTH='2'\nSP_QUEUE_BATCH_PR='42'\nSP_QUEUE_BATCH_N='1'\nSP_QUEUE_BATCH0='P1 sp-b1 a member'\n\
            SP_LAND_AT='990'\nSP_LAND_RC='0'\nSP_LAND_BRANCHES='4'\nSP_LAND_MOVED='1'\n\
            SP_DWARF_N='1'\nSP_DWARF0_NAME='ada'\nSP_DWARF0_BEAD='sp-w1'\nSP_DWARF0_PRI='1'\nSP_DWARF0_LEASE='7'\n";
        let out = slots_frame(snap, 0);
        for want in ["MAIL", "NEW", "READ", "DONE", "batch #42", "LAND", "rc 0", "branches 4", "7m"] {
            assert!(out.contains(want), "{want} missing from {out}");
        }
        for retired in ["UNLND", " CTX ", " SELF ", " GOV "] {
            assert!(!out.contains(retired), "{retired} is retired but rendered: {out}");
        }
    }

    #[test_id(tnrhiy3)]
    #[test]
    fn a_published_mail_row_shows_a_short_age_and_a_subject_with_no_quote() {
        let dir = testkit::TempDir::new("mail-pane");
        let new = dir.path().join("concierge/new");
        std::fs::create_dir_all(&new).unwrap();
        std::fs::write(new.join("n1"), "Subject: the gate is red\n\nbody\n").unwrap();
        let sent = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_800_000_000);
        std::fs::File::options().write(true).open(new.join("n1")).unwrap().set_modified(sent).unwrap();
        let cfg = cockpit_collect::probes::Cfg { mail: dir.path().display().to_string(), ..Default::default() };
        let published: String = cockpit_collect::probes::mail_keys(&cfg).iter().map(|(k, v)| format!("{k}={}\n", cockpit_collect::quoting::self_quote(v))).collect();
        let mut i = base_inputs();
        i.snapshot_content = &published;
        i.snapshot_exists = true;
        i.now = 1_800_000_000 + 5 * 3600;
        let out: Vec<String> = frame(0, 80, &i).iter().map(|l| strip(l)).collect();
        let row = out.iter().find(|l| l.contains("the gate is red")).unwrap_or_else(|| panic!("no mail row in {out:?}"));
        assert_eq!(row.split_whitespace().collect::<Vec<_>>().join(" "), "5h NEW the gate is red", "{row:?}");
    }

    #[test_id(tv3gian)]
    #[test]
    fn slots_row_survives_a_mail_section_longer_than_the_pane() {
        let mut snap = String::from("SP_SLOTS_LIVE='3'\nSP_SLOTS_CEILING='8'\nSP_SLOTS_FREE='5'\nSP_MAIL_UNREAD='5'\nSP_MAIL_OLDEST_AGE='120'\nSP_MAIL_N='5'\n");
        for n in 0..5 { snap.push_str(&format!("SP_MAIL{n}='60|NEW|a mail message long enough to matter {n}'\n")); }
        let out = slots_frame(Box::leak(snap.into_boxed_str()), 8);
        assert!(out.contains("5 free"), "{out}");
    }

    #[test_id(tb8cewz)]
    #[test]
    fn the_header_faults_above_a_non_default_threshold_and_not_at_it() {
        let mut stale = base_inputs();
        stale.snapshot_exists = true;
        stale.snap_stale_s = 7;
        stale.writer_age = Some(20);
        assert!(frame(0, 80, &stale)[0].contains("FAULT (20s)"));
        let mut edge = base_inputs();
        edge.snapshot_exists = true;
        edge.snap_stale_s = 7;
        edge.writer_age = Some(7);
        assert!(!frame(0, 80, &edge)[0].contains("FAULT"));
        let mut fresh = base_inputs();
        fresh.snapshot_exists = true;
        fresh.snap_stale_s = 7;
        fresh.writer_age = Some(0);
        assert!(!frame(0, 80, &fresh)[0].contains("FAULT"));
    }

    /// Every key that carries a time, once as the age text it used to hold and once as the time.
    #[test_id(t2fcgtk)]
    #[test]
    fn a_snapshot_holding_times_renders_the_frame_the_same_ages_rendered() {
        const NOW: i64 = 1_800_000_000;
        let ago = |s: i64| NOW - s;
        let rows = |age: &dyn Fn(i64, &str) -> String, until: &dyn Fn(i64, &str) -> String| {
            format!(
                "SP_SENTINEL_TIMER='1'\nSP_SENTINEL_AGE='{}'\nSP_OPS_AGE='{}'\nSP_HEIMDALL_AGE='{}'\nSP_LC_STALE_S='{}'\n\
                 SP_DWARF_N='1'\nSP_DWARF0_NAME='ada'\nSP_DWARF0_BEAD='sp-w1'\nSP_DWARF0_MIN='{}'\nSP_DWARF0_LEASE='{}'\nSP_DWARF0_QUIET='{}'\n\
                 SP_MAIL_UNREAD='1'\nSP_MAIL_OLDEST_AGE='{}'\nSP_MAIL_N='1'\nSP_MAIL0='{}|NEW|a message'\n\
                 SP_EVENT0='{} builder  landed sp-b a recent landing'\nSP_INFLOW_N='1'\nSP_INFLOW0='{} task     P1 sp-c an inflow bead'\n\
                 SP_AWAITING_N='1'\nSP_AWAITING_STUCK='0'\nSP_AWAITING_OLDEST='sp-g'\nSP_AWAITING_AGE='{}'\nSP_AWAITING0='sp-g       {} parked'\n\
                 SP_FUNNEL_CERTIFY_N='2'\nSP_FUNNEL_CERTIFY_AGE='{}'\nSP_FUNNEL_RED_N='1'\nSP_FUNNEL_RED_AGE='{}'\nSP_STRANDED_N='1'\nSP_FUNNEL_DONE_AGE='{}'\n\
                 SP_UNSENT='1'\nSP_UNSENT_OLDEST_H='{}'\nSP_SENT_FAILED='1'\nSP_SENT_FAILED_AGE_M='{}'\n\
                 SP_GATE_LIVE='1'\nSP_GATE_N='1'\nSP_GATE0_SLUG='g'\nSP_GATE0_AGE='{}'\nSP_ADM_GATE_WAITING='1'\nSP_ADM_GATE_OLDEST='{}'\n\
                 SP_SWEEP_AGE='{}'\nSP_RATELIM_AGE='{}'\nSP_RATELIM_5H_PCT='23'\nSP_RATELIM_5H_MIN='{}'\n",
                age(5, "5"), age(61, "61"), age(200, "200"), age(14, "14"),
                age(1_100, "18"), until(430, "7"), age(8, "8"),
                age(7_300, "7300"), age(60, "60"),
                age(25, "25s "), age(2_220, "37m "),
                age(7_200, "2h"), age(7_200, "2h  "),
                age(180, "3m"), age(30, "now"), age(400, "6m"),
                age(7_300, "2"), age(600, "10"),
                age(45, "45"), age(12, "12"),
                age(1_900, "1900"), age(30, "30"), until(3_600, "60"),
            )
        };
        let frame_of = |snapshot: String| {
            let mut i = base_inputs();
            i.snapshot_content = Box::leak(snapshot.into_boxed_str());
            i.snapshot_exists = true;
            i.now = NOW;
            frame(0, 120, &i)
        };
        let old = frame_of(rows(&|_, text| text.to_string(), &|_, text| text.to_string()));
        let new = frame_of(rows(&|secs, _| ago(secs).to_string(), &|secs, _| (NOW + secs).to_string()));
        assert_eq!(new, old);
        let shown = old.iter().map(|l| strip(l)).collect::<Vec<_>>().join("\n");
        for want in ["sentinel \u{25cf} 5s", "STALE 14s", "18m", "oldest 2h", "25s", "37m", "10m ago", "reset 1h"] {
            assert!(shown.contains(want), "the age form must reach the frame for the comparison to mean anything: {want} missing from {shown}");
        }
    }

    #[test_id(tvvid19)]
    #[test]
    fn the_header_is_stale_by_the_writers_last_fire_and_not_by_the_snapshots_own_time() {
        const NOW: i64 = 1_800_000_000;
        let head = |reply: Option<String>| {
            let mut i = base_inputs();
            i.snapshot_content = "SP_AT='1000000000'\n";
            i.snapshot_exists = true;
            i.now = NOW;
            i.snap_stale_s = 60;
            i.writer_age = spira_config::scheduler_link::cockpit_writer_age(reply.as_deref(), NOW);
            strip(&frame(0, 120, &i)[0])
        };
        let fired = |secs_ago: i64| Some(format!(r#"{{"tasks":[{{"name":"cockpit-tier-5s","last_fired_at":{}}}]}}"#, (NOW - secs_ago) * 1000));
        assert!(head(fired(61)).contains("FAULT (61s)"), "{}", head(fired(61)));
        assert!(!head(fired(4)).contains("FAULT") && !head(fired(4)).contains("STALE"), "{}", head(fired(4)));
        assert!(head(None).contains("FAULT (scheduler unanswered)"), "{}", head(None));
    }

    #[test_id(ttewqyw)]
    #[test]
    fn frame_with_no_snapshot_still_produces_a_header_and_standing_lines() {
        let out = frame(0, 80, &base_inputs());
        assert!(!out.is_empty());
    }

    #[test_id(th921pp)]
    #[test]
    fn render_marks_drop_count_on_the_header_when_pane_is_too_short() {
        let out = render(3, 80, &base_inputs());
        assert_eq!(out.len(), 3);
        assert!(out[0].contains('\u{25be}'));
    }

    #[test_id(tnaewx6)]
    #[test]
    fn render_with_zero_rows_means_unlimited() {
        let unlimited = render(0, 80, &base_inputs());
        let bounded = frame(0, 80, &base_inputs());
        assert_eq!(unlimited.len(), bounded.len());
    }

    /// The regression this pins: `term_size` falling to a small hardcoded default (the
    /// `stty size`-via-a-null-stdin bug, sp-llbmi) made `render` believe the pane was 5
    /// rows tall no matter what it actually was, so on the operator's real 81-row pane
    /// only the header and a fold marker ever showed. This asserts the OTHER half of the
    /// fix holds: given the pane's TRUE height (81, the exact live-pane reproduction), every
    /// major body section is present, not just the header — i.e. a correctly-read 81 must
    /// actually render 81 rows' worth of content, never fold down to a handful regardless
    /// of `term_size`'s own correctness.
    #[test_id(t2gt4pv)]
    #[test]
    fn a_correctly_read_81_row_pane_renders_every_body_section() {
        let mut inputs = base_inputs();
        inputs.cols = 168;
        // A non-trivial snapshot, so NOW/NEXT/QUEUE/RECENT/INFLOW/CI have real content to
        // show rather than their single-line "unread"/"empty" shapes — the fold bug is
        // about budget, and a budget bug can hide behind sections that were only ever
        // going to be one line regardless.
        inputs.snapshot_content = "SP_AT='1000000000'\n\
             SP_SENTINEL_TIMER='1'\nSP_OPS_TIMER='1'\nSP_HEIMDALL_TIMER='1'\n\
             SP_DWARF_N='1'\nSP_DWARF0_NAME='andvari'\nSP_DWARF0_RUNE='builder'\n\
             SP_DWARF0_BEAD='sp-llbmi'\nSP_DWARF0_MIN='1'\nSP_DWARF0_TURNS='1'\n\
             SP_DWARF0_CTX='100'\nSP_DWARF0_MODEL='claude-sonnet-4-6'\n\
             SP_DWARF0_RUNE_MODEL='claude-sonnet-4-6'\nSP_DWARF0_FILES='1'\n\
             SP_DWARF0_PRI='1'\nSP_DWARF0_PARTITION='builder'\nSP_DWARF0_TITLE='t'\n\
             SP_DWARF0_LEASE='8'\nSP_DWARF0_QUIET='1'\n\
             SP_NEXT_N='1'\nSP_NEXT0='P1 builder sp-a some next bead'\n\
             SP_EVENT0='5s builder landed sp-b a recent landing'\n\
             SP_INFLOW_N='1'\nSP_INFLOW0='5s task P1 sp-c an inflow bead'\n\
             SP_AWAITING_N='1'\nSP_AWAITING0='sp-d waiting on ci'\n";
        inputs.snapshot_exists = true;
        let out = render(81, 168, &inputs);
        let joined = out.join("\n");
        for label in ["NOW", "NEXT", "QUEUE", "RECENT", "INFLOW", "CI", "ATTN", "SEND", "BEADS", "LAND"] {
            assert!(
                joined.contains(label),
                "expected the {label} section in an 81-row render, got:\n{joined}"
            );
        }
        // And it must not have folded: 81 rows asked for, 81 rows (or fewer, if the frame
        // itself is genuinely shorter) delivered — never truncated with a drop marker.
        assert!(out.len() <= 81);
        assert!(!out[0].contains('\u{25be}'), "header carries a fold-drop marker: {}", out[0]);
    }

    const GOODPUT_FIXTURE: &str = "SP_AT='1000000000'\nSP_GP_RATE='3.2'\nSP_GP_TARGET='5'\nSP_GP_PASS_AT='986'\n\
        SP_GP_BINDING='dwarf-fleet/pokebot'\nSP_GP_DISTANCE='1 repeat identity open'\nSP_GP_STEP='hold-member b-17@3f2a'\nSP_GP_STEP_ACK='14:02'\nSP_GP_STEP_HORIZON='10m'\n\
        SP_GP_SEC_N='3'\nSP_GP_SEC0_REF='dwarf-fleet/pokebot'\nSP_GP_SEC0_DIST='1'\nSP_GP_SEC0_AGE='12'\nSP_GP_SEC0_FRESH='fresh'\n\
        SP_GP_SEC1_REF='lifecycle/all'\nSP_GP_SEC1_DIST='0'\nSP_GP_SEC1_AGE='40'\nSP_GP_SEC1_FRESH='fresh'\n\
        SP_GP_SEC2_REF='alarms/all'\nSP_GP_SEC2_DIST='2'\nSP_GP_SEC2_AGE='7'\nSP_GP_SEC2_FRESH='fresh'\n";

    fn goodput_frame(content: &'static str, cols: i64) -> Vec<String> {
        let mut inputs = base_inputs();
        inputs.snapshot_content = content;
        inputs.snapshot_exists = true;
        inputs.cols = cols;
        render(40, cols, &inputs)
    }

    #[test_id(tnnuv6o)]
    #[test]
    fn the_pane_shows_the_goodput_top_line_and_a_row_per_section() {
        let out = goodput_frame(GOODPUT_FIXTURE, 120).join("\n");
        assert!(out.contains("dwarf-fleet/pokebot: 1 repeat identity open; step `hold-member b-17@3f2a` acked 14:02, horizon 10m"), "{out}");
        for s in ["dwarf-fleet/pokebot distance 1", "lifecycle/all distance 0", "alarms/all distance 2"] {
            assert_eq!(out.matches(s).count(), 1, "{s}: {out}");
        }
    }

    #[test_id(tf3pziq)]
    #[test]
    fn the_panes_goodput_lines_fit_a_phone_page() {
        let out = goodput_frame(GOODPUT_FIXTURE, 40);
        assert!(out.iter().any(|l| l.contains("GOODPUT")), "{out:?}");
        for l in out.iter().filter(|l| ["GOODPUT", "distance", "pokebot", "step"].iter().any(|k| l.contains(k))) {
            let mut plain = String::new();
            let mut in_esc = false;
            for c in l.chars() {
                match (in_esc, c) {
                    (_, '\u{1b}') => in_esc = true,
                    (true, 'm') => in_esc = false,
                    (false, c) => plain.push(c),
                    _ => {}
                }
            }
            assert!(plain.chars().count() <= 40, "{l:?}");
        }
    }

    #[test_id(to205i5)]
    #[test]
    fn the_pane_greys_a_stale_pass_and_says_how_old_it_is() {
        let out = goodput_frame(&*Box::leak(GOODPUT_FIXTURE.replace("PASS_AT='986'", "PASS_AT='1'").into_boxed_str()), 120);
        let line = out.iter().find(|l| l.contains("stale pass, 999s old")).expect("a stale-pass line");
        assert!(line.starts_with(super::super::super::colors::DIM), "{line:?}");
    }

    #[test_id(ttv5eog)]
    #[test]
    fn the_pane_shows_question_marks_when_no_pass_record_was_written() {
        let out = goodput_frame("SP_AT='1000000000'\n", 120).join("\n");
        assert!(out.contains("GOODPUT ?/day of ?") && out.contains("pass ?"), "{out}");
    }

    #[test_id(tip9pq5)]
    #[test]
    fn landed_in_24h_is_the_lifecycle_sections_count_and_unread_is_a_question_mark() {
        let lands_line = |content: &'static str| {
            let mut inputs = base_inputs();
            inputs.snapshot_content = content;
            inputs.snapshot_exists = true;
            render(120, 120, &inputs).into_iter().find(|l| l.contains("in 24h")).expect("the landed line")
        };
        let read = lands_line("SP_LC_LANDED_24H='80'\nSP_BEADS_LANDED_24H='7'\n");
        assert!(read.contains("landed") && read.contains("80 in 24h") && !read.contains('7'), "{read}");
        assert!(lands_line("SP_AT='1'\n").contains("? in 24h"));
    }
}
