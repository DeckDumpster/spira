//! `ratelim_keys` — each builder account's two rate-limit windows, read from that account's own
//! reading file under `<run>/account-reading.d` and from nothing else. No account's reading is
//! compared with another's. The unindexed `SP_RATELIM_*` keys are the account whose reading was
//! seen last. The ETA is extrapolated from the readings the probe has itself seen for the
//! account over the last day, held in memory.

use super::windowed::Windowed;
use super::{push, Kv};
use crate::io;
use spira_config::claude_usage::{self, Held};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const WINDOWS: [&str; 2] = ["5H", "7D"];
const KEYS: &[&str] = &[
    "SP_RATELIM_5H", "SP_RATELIM_7D", "SP_RATELIM_5H_PCT", "SP_RATELIM_7D_PCT",
    "SP_RATELIM_5H_MIN", "SP_RATELIM_7D_MIN", "SP_RATELIM_5H_ETA", "SP_RATELIM_7D_ETA",
    "SP_RATELIM_AGE", "SP_RATELIM_ETA_AT",
];

fn all_question_marks() -> Kv {
    KEYS.iter().map(|k| (k.to_string(), "?".to_string())).collect()
}

const HOUR: i64 = 3600;
const DAY: i64 = 86_400;
/// Readings are whole percents; half a point keeps float error from hiding a step.
const HALF_POINT: f64 = 0.005;

/// `(observed_at, five-hour util, seven-day util)`.
type Reading = (i64, Option<f64>, Option<f64>);
/// One window's `(ts, value)` readings, oldest first: the `length` seconds ending at the newest
/// row, none once that row is older than `length`. The history gains a row only on change, so a
/// window ending at `now` would shed rows, and move the estimate, on an idle box.
fn window(rows: &VecDeque<Reading>, length: i64, now: i64, value: impl Fn(&Reading) -> Option<f64>) -> Vec<(i64, f64)> {
    let Some(newest) = rows.iter().map(|r| r.0).max().filter(|n| *n >= now - length) else { return Vec::new() };
    let mut out: Vec<(i64, f64)> = rows.iter().filter(|r| r.0 >= newest - length).filter_map(|r| Some((r.0, value(r)?))).collect();
    out.sort_by_key(|r| r.0);
    out
}

/// Seconds until `util` reaches 1.0 at the slope from the first reading to the last: `?` for
/// under ten minutes or a move under `min_move`, `-` if the window resets first.
fn extrapolate(readings: &[(i64, f64)], min_move: f64, util: f64, reset: Option<i64>, now: i64) -> String {
    let (Some(first), Some(last)) = (readings.first(), readings.last()) else { return "?".to_string() };
    let span = last.0 - first.0;
    let mv = last.1 - first.1;
    if span < 600 || mv < min_move {
        return "?".to_string();
    }
    let eta_secs = ((1.0 - util) / (mv / span as f64)) as i64;
    if reset.is_some_and(|r| (r - now).max(0) < eta_secs) {
        return "-".to_string();
    }
    eta_secs.to_string()
}

/// The 5-hour estimate: the last hour, and a move of two points.
fn eta_5h(rows: &VecDeque<Reading>, util: Option<f64>, reset: Option<i64>, now: i64) -> String {
    match util {
        None => "?".to_string(),
        Some(u) if u >= 1.0 => "0".to_string(),
        Some(u) => extrapolate(&window(rows, HOUR, now, |r| r.1), 0.02 - HALF_POINT, u, reset, now),
    }
}

/// The 7-day estimate: the last 24 h, or from the latest reading lower than the one before it
/// (the window reset), so a reset is never read as negative burn. Any one-point step counts.
fn eta_7d(rows: &VecDeque<Reading>, util: Option<f64>, reset: Option<i64>, now: i64) -> String {
    match util {
        None => "?".to_string(),
        Some(u) if u >= 1.0 => "0".to_string(),
        Some(u) => {
            let day = window(rows, DAY, now, |r| r.2);
            let start = day.windows(2).rposition(|w| w[1].1 < w[0].1).map_or(0, |i| i + 1);
            extrapolate(&day[start..], HALF_POINT, u, reset, now)
        }
    }
}

/// What an ETA is extrapolated from: each window's `(utilization, reset)` and the rows held.
#[derive(PartialEq)]
struct EtaInput {
    windows: [Option<(f64, i64)>; 2],
    rows: (usize, Option<i64>),
}

/// One account's readings as seen so far.
#[derive(Default)]
struct Account {
    rows: VecDeque<Reading>,
    eta: Windowed<EtaInput>,
}

#[derive(Default)]
struct Accounts {
    run: PathBuf,
    by_dir: HashMap<PathBuf, Account>,
}

/// One account's keys under their unindexed names, and the stamp its age is.
struct Published {
    kv: Kv,
    age: Option<i64>,
}

impl Account {
    fn publish(&mut self, run: &Path, dir: &Path, now: i64) -> Published {
        let unread = || Published { kv: all_question_marks(), age: None };
        let Some(reading) = claude_usage::read(run, dir) else { return unread() };
        let live = |h: Option<Held>| h.filter(|h| h.reset > now);
        let (five, seven) = (live(reading.five_hour), live(reading.seven_day));
        let (Some(seen), Some(age)) = (reading.seen(), reading.age_stamp()) else { return unread() };

        if self.rows.back().map(|r| r.0) != Some(seen) {
            self.rows.push_back((seen, five.map(|h| h.util), seven.map(|h| h.util)));
        }
        let newest = self.rows.back().map_or(seen, |r| r.0);
        while self.rows.front().is_some_and(|r| r.0 < newest.min(now) - DAY) {
            self.rows.pop_front();
        }

        let input = EtaInput { windows: [five, seven].map(|h| h.map(|h| (h.util, h.reset))), rows: (self.rows.len(), self.rows.back().map(|r| r.0)) };
        let rows = &self.rows;
        let mut kv = self.eta.answer(input, |was, is| was != is, "SP_RATELIM_ETA_AT", now, || {
            let mut kv = Kv::new();
            push(&mut kv, "SP_RATELIM_5H_ETA", eta_5h(rows, five.map(|h| h.util), five.map(|h| h.reset), now));
            push(&mut kv, "SP_RATELIM_7D_ETA", eta_7d(rows, seven.map(|h| h.util), seven.map(|h| h.reset), now));
            kv
        });
        for (w, h) in WINDOWS.iter().zip([five, seven]) {
            push(&mut kv, &format!("SP_RATELIM_{w}"), h.map_or("-".to_string(), |h| format!("{:.3}", h.util)));
            push(&mut kv, &format!("SP_RATELIM_{w}_PCT"), h.map_or("-".to_string(), |h| (h.util * 100.0).round().to_string()));
            push(&mut kv, &format!("SP_RATELIM_{w}_MIN"), h.map_or("-".to_string(), |h| h.reset.to_string()));
        }
        push(&mut kv, "SP_RATELIM_AGE", age.to_string());
        Published { kv, age: Some(age) }
    }
}

static ACCOUNTS: Mutex<Option<Accounts>> = Mutex::new(None);

/// The builder's accounts in list order; a config that cannot be read names none, so every
/// key is `?` rather than a guess at a default account.
fn builder_dirs(spec: Result<String, String>) -> Vec<PathBuf> {
    let Ok(spec) = spec else { return Vec::new() };
    spira_config::load(Path::new(&spec)).ok().and_then(|doc| doc.persona.get("builder").map(|p| p.claude_config_dirs())).unwrap_or_default()
}

pub fn ratelim_keys() -> Kv {
    let dirs = builder_dirs(spira_config::process::spec());
    if dirs.is_empty() {
        return all_question_marks();
    }
    ratelim_in(&ACCOUNTS, &io::run_dir(), &dirs, io::now())
}

fn ratelim_in(held: &Mutex<Option<Accounts>>, run: &Path, dirs: &[PathBuf], now: i64) -> Kv {
    let mut held = held.lock().unwrap_or_else(|p| p.into_inner());
    if held.as_ref().is_some_and(|a| a.run != run) {
        *held = None;
    }
    let accounts = held.get_or_insert_with(|| Accounts { run: run.to_path_buf(), ..Accounts::default() });
    let mut out = Kv::new();
    push(&mut out, "SP_RATELIM_N", dirs.len().to_string());
    let mut latest: Option<(i64, Kv)> = None;
    for (i, dir) in dirs.iter().enumerate() {
        let Published { kv, age } = accounts.by_dir.entry(dir.clone()).or_default().publish(run, dir, now);
        let name = dir.file_name().map_or_else(|| dir.to_string_lossy().into_owned(), |n| n.to_string_lossy().into_owned());
        push(&mut out, &format!("SP_RATELIM{i}_ACCT"), name);
        for (key, value) in &kv {
            if let Some(suffix) = key.strip_prefix("SP_RATELIM_").filter(|s| ["5H_PCT", "7D_PCT", "5H_MIN", "7D_MIN", "5H_ETA", "7D_ETA", "AGE"].contains(s)) {
                push(&mut out, &format!("SP_RATELIM{i}_{suffix}"), value.clone());
            }
        }
        if let Some(age) = age.filter(|a| latest.as_ref().is_none_or(|(best, _)| a > best)) {
            latest = Some((age, kv));
        }
    }
    out.extend(latest.map_or_else(all_question_marks, |(_, kv)| kv));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use spira_config::claude_usage::{event_windows, record, win_vals};

    fn get<'a>(k: &'a Kv, key: &str) -> &'a str {
        k.iter().find(|(n, _)| n == key).map_or("<absent>", |(_, v)| v.as_str())
    }

    const NOW: i64 = 1_800_000_000;
    const DAY: i64 = 86_400;

    /// Rows at 5 s spacing over `from..to`.
    fn series(from: i64, to: i64, five: Option<f64>, seven: Option<f64>) -> Vec<Reading> {
        (from..to).step_by(5).map(|ts| (ts, five, seven)).collect()
    }

    fn rows(parts: &[Vec<Reading>]) -> VecDeque<Reading> {
        parts.concat().into()
    }

    fn eta_7d_at(rows: &VecDeque<Reading>, util: f64, reset: i64) -> String {
        eta_7d(rows, Some(util), Some(reset), NOW)
    }

    fn assert_eta(got: &str, util: f64, moved: f64, span: i64) {
        let want = (1.0 - util) / (moved / span as f64);
        let secs: i64 = got.parse().unwrap_or_else(|_| panic!("ETA {got:?}, want about {want:.0}"));
        assert!(secs > 0 && (secs as f64 - want).abs() <= 1.0, "ETA {secs}, want about {want:.0}");
    }

    /// Writes `dir`'s reading as a session's usage tail does: a trace line through
    /// `event_windows`, then `record`.
    fn put(run: &Path, dir: &Path, five: Option<(f64, i64)>, seven: Option<(f64, i64)>, at: i64) {
        let w = |x: Option<(f64, i64)>| x.map(|(u, r)| serde_json::json!({"utilization": u, "resetsAt": r}));
        let line = serde_json::json!({"type": "rate_limit_event", "rate_limit_info": {"unifiedWindows": {"five_hour": w(five), "seven_day": w(seven)}}});
        let windows = event_windows(line.to_string().as_bytes()).unwrap();
        record(run, dir, &windows, at).unwrap();
    }

    fn pass(held: &Mutex<Option<Accounts>>, run: &Path, dirs: &[&Path], now: i64) -> Kv {
        let dirs: Vec<PathBuf> = dirs.iter().map(|d| d.to_path_buf()).collect();
        ratelim_in(held, run, &dirs, now)
    }

    // covers: UC-cockpit-observability-16
    #[test_id(t8nuobt)]
    #[test]
    fn an_earlier_reset_on_account_b_replaces_nothing_of_account_a_and_is_b_s_current_reading() {
        let run = testkit::TempDir::new("ratelim-two");
        let (a, b) = (Path::new("acc/builder"), Path::new("acc/builder2"));
        let (r, x) = (NOW + 2 * DAY, 3 * DAY);
        let (t0, t1) = (NOW - 600, NOW - 60);
        put(run.path(), a, None, Some((0.17, r + x)), t0);
        put(run.path(), b, None, Some((0.11, r)), t1);
        let k = pass(&Mutex::new(None), run.path(), &[a, b], NOW);
        assert_eq!(get(&k, "SP_RATELIM_N"), "2");
        assert_eq!((get(&k, "SP_RATELIM0_ACCT"), get(&k, "SP_RATELIM1_ACCT")), ("builder", "builder2"));
        assert_eq!(get(&k, "SP_RATELIM0_7D_PCT"), "17");
        assert_eq!(get(&k, "SP_RATELIM1_7D_PCT"), "11");
        assert_eq!(get(&k, "SP_RATELIM1_5H_PCT"), "-");
        assert_eq!(get(&k, "SP_RATELIM_7D_PCT"), "11");
        assert_eq!(get(&k, "SP_RATELIM_AGE"), t1.to_string());
        assert_eq!(get(&k, "SP_RATELIM0_AGE"), t0.to_string());
    }

    // covers: UC-cockpit-observability-16
    #[test_id(tuzagwm)]
    #[test]
    fn an_account_with_no_reading_file_is_unknown_and_the_other_account_is_unaffected() {
        let run = testkit::TempDir::new("ratelim-missing");
        let (a, b) = (Path::new("acc/builder"), Path::new("acc/builder2"));
        put(run.path(), b, Some((0.40, NOW + 3600)), Some((0.11, NOW + DAY)), NOW - 30);
        let k = pass(&Mutex::new(None), run.path(), &[a, b], NOW);
        for key in ["SP_RATELIM0_5H_PCT", "SP_RATELIM0_7D_PCT", "SP_RATELIM0_AGE"] {
            assert_eq!(get(&k, key), "?", "{key}");
        }
        assert_eq!((get(&k, "SP_RATELIM1_5H_PCT"), get(&k, "SP_RATELIM1_7D_PCT")), ("40", "11"));
        assert_eq!(get(&k, "SP_RATELIM_7D_PCT"), "11", "the unindexed keys are the account that has a reading");
    }

    #[test_id(thzdxb3)]
    #[test]
    fn a_window_past_its_reset_is_a_dash_not_a_question_mark() {
        let run = testkit::TempDir::new("ratelim-reset");
        let a = Path::new("acc/builder");
        put(run.path(), a, Some((0.40, NOW + 60)), Some((0.11, NOW + DAY)), NOW - 30);
        let k = pass(&Mutex::new(None), run.path(), &[a], NOW + 60);
        assert_eq!((get(&k, "SP_RATELIM0_5H_PCT"), get(&k, "SP_RATELIM0_7D_PCT")), ("-", "11"));
    }

    // covers: UC-cockpit-observability-16
    #[test_id(tzd3aez)]
    #[test]
    fn the_eta_of_account_b_uses_only_b_s_rows() {
        let run = testkit::TempDir::new("ratelim-eta-own");
        let (a, b) = (Path::new("acc/builder"), Path::new("acc/builder2"));
        let held = Mutex::new(None);
        let reset = NOW + 30 * DAY;
        let mut k = Kv::new();
        for (t, ua, ub) in [(NOW - 7200, 0.10, 0.10), (NOW - 3600, 0.30, 0.12), (NOW - 1800, 0.50, 0.12)] {
            put(run.path(), a, None, Some((ua, reset)), t);
            if t < NOW - 3000 {
                put(run.path(), b, None, Some((ub, reset)), t);
            }
            k = pass(&held, run.path(), &[a, b], t);
        }
        assert_eta(get(&k, "SP_RATELIM1_7D_ETA"), 0.12, 0.02, 3600);
        assert_ne!(get(&k, "SP_RATELIM0_7D_ETA"), get(&k, "SP_RATELIM1_7D_ETA"));
    }

    #[test_id(tu9m0u8)]
    #[test]
    fn a_held_eta_stands_until_a_reading_moves_and_is_unknown_after_a_restart() {
        let run = testkit::TempDir::new("ratelim-eta-held");
        let a = Path::new("acc/builder");
        let reset = NOW + 30 * DAY;
        let held = Mutex::new(None);
        put(run.path(), a, None, Some((0.10, reset)), NOW - 7200);
        pass(&held, run.path(), &[a], NOW - 7200);
        put(run.path(), a, None, Some((0.12, reset)), NOW - 3600);
        let first = pass(&held, run.path(), &[a], NOW - 3600);
        assert_eta(get(&first, "SP_RATELIM0_7D_ETA"), 0.12, 0.02, 3600);
        let later = pass(&held, run.path(), &[a], NOW);
        assert_eq!(get(&later, "SP_RATELIM_ETA_AT"), get(&first, "SP_RATELIM_ETA_AT"));
        let restarted = pass(&Mutex::new(None), run.path(), &[a], NOW);
        assert_eq!(get(&restarted, "SP_RATELIM0_7D_ETA"), "?");
    }

    #[test_id(tim46mu)]
    #[test]
    fn no_listed_account_publishes_nothing_but_question_marks() {
        let k = pass(&Mutex::new(None), testkit::TempDir::new("ratelim-none").path(), &[], NOW);
        assert_eq!(get(&k, "SP_RATELIM_N"), "0");
        assert_eq!(get(&k, "SP_RATELIM_7D_PCT"), "?");
    }

    #[test_id(tr8e2xk)]
    #[test]
    fn the_probe_entry_reads_the_config_it_is_given_and_a_config_naming_no_builder_account_publishes_only_question_marks() {
        let dir = testkit::TempDir::new("ratelim-entry");
        let toml = spira_config::process::fixture_toml(dir.path(), &[]);
        let run = dir.path().join("run");
        let home = spira_config::resolve::locate_home_for_process().unwrap();
        let _env = testkit::env(&[("SPIRA_HOME", home.to_str()), ("SPIRA_TOML", toml.to_str()), ("SPIRA_RUN", run.to_str())]);
        let k = ratelim_keys();
        assert_eq!(get(&k, "SP_RATELIM_7D_PCT"), "?");
        assert!(k.iter().all(|(key, _)| key != "SP_RATELIM_N"), "no account list, no account count");
    }

    #[test_id(t57noeq)]
    #[test]
    fn the_age_counts_from_the_hold_when_a_live_session_held_the_reading_after_its_last_event() {
        let run = testkit::TempDir::new("ratelim-held-at");
        let a = Path::new("acc/builder");
        put(run.path(), a, None, Some((0.17, NOW + DAY)), NOW - 3000);
        let age = || get(&pass(&Mutex::new(None), run.path(), &[a], NOW), "SP_RATELIM_AGE").to_string();
        assert_eq!(age(), (NOW - 3000).to_string());
        claude_usage::hold(run.path(), a, NOW - 100).unwrap();
        assert_eq!(age(), (NOW - 100).to_string());
        claude_usage::hold(run.path(), a, NOW - 4000).unwrap();
        assert_eq!(age(), (NOW - 3000).to_string(), "a hold older than the last event dates nothing");
    }

    #[test_id(tqhvlju)]
    #[test]
    fn the_accounts_are_the_builders_listed_claude_config_dirs_and_an_unreadable_config_lists_none() {
        let dir = testkit::TempDir::new("ratelim-config");
        let base = spira_config::process::fixture_toml(dir.path(), &[]);
        let over = dir.path().join("override.toml");
        let (one, two, other) = (dir.path().join("acc/one"), dir.path().join("acc/two"), dir.path().join("acc/other"));
        std::fs::write(&over, format!("[persona.builder]\nclaude_config_dir = [{one:?}, {two:?}]\n[persona.reviewer]\nclaude_config_dir = {other:?}\n")).unwrap();
        let home = spira_config::resolve::locate_home_for_process().unwrap();
        let _env = testkit::env(&[("SPIRA_HOME", home.to_str())]);
        let spec = |files: &[&Path]| files.iter().map(|f| f.to_string_lossy().into_owned()).collect::<Vec<_>>().join(":");
        assert_eq!(builder_dirs(Ok(spec(&[&base, &over]))), [one, two]);
        assert!(builder_dirs(Ok(dir.path().join("absent.toml").to_string_lossy().into_owned())).is_empty());
        assert!(builder_dirs(Err("SPIRA_TOML is not set".into())).is_empty());
    }

    /// The history gains a row only on change, so a quiet hour holds at most one: no ETA is
    /// extrapolated from it. The windows end at the newest row, so rows do not age out of an
    /// idle history, and the whole estimate goes only when the newest row itself does.
    #[test_id(tq84iv6)]
    #[test]
    fn an_eta_needs_two_changed_rows_in_the_hour_and_does_not_move_with_the_clock() {
        let eta = |rows: &VecDeque<Reading>, now: i64| eta_5h(rows, Some(0.5), Some(NOW + 30 * DAY), now);
        let one: VecDeque<Reading> = [(NOW - 3000, Some(0.4), None)].into();
        assert_eq!(eta(&one, NOW), "?", "one row is no slope");
        let two: VecDeque<Reading> = [(NOW - 3000, Some(0.4), None), (NOW - 2000, Some(0.5), None)].into();
        let want = "5000".to_string();
        assert_eq!((eta(&two, NOW - 1995), eta(&two, NOW), eta(&two, NOW + 1500)), (want.clone(), want.clone(), want));
        assert_eq!(eta(&two, NOW + 1601), "?", "the newest row is over an hour old");
    }

    // covers: UC-cockpit-observability-16
    #[test_id(t7gpwth)]
    #[test]
    fn weekly_eta_has_a_value_after_one_whole_point_step_in_six_hours() {
        let start = NOW - 6 * 3600;
        let r = rows(&[series(start, NOW - 3 * 3600, None, Some(0.150)), series(NOW - 3 * 3600, NOW, None, Some(0.160))]);
        assert_eta(&eta_7d_at(&r, 0.16, NOW + 30 * DAY), 0.16, 0.01, NOW - 5 - start);
        assert_eq!(eta_7d_at(&r, 0.16, NOW + 6 * DAY), "-", "a window that resets first is never filled");
    }

    // covers: UC-cockpit-observability-16
    #[test_id(thworg1)]
    #[test]
    fn weekly_eta_counts_two_points_taken_two_hours_apart() {
        let start = NOW - 7200;
        let r = rows(&[
            series(start, NOW - 4800, None, Some(0.130)),
            series(NOW - 4800, NOW - 2400, None, Some(0.140)),
            series(NOW - 2400, NOW, None, Some(0.150)),
        ]);
        assert_eta(&eta_7d_at(&r, 0.15, NOW + 6 * DAY), 0.15, 0.02, NOW - 5 - start);
    }

    // covers: UC-cockpit-observability-16
    #[test_id(ttmeqii)]
    #[test]
    fn weekly_eta_starts_at_the_last_reset_instead_of_reading_negative_burn() {
        let reset_at = NOW - 4 * 3600;
        let r = rows(&[
            series(NOW - 14 * 3600, reset_at, None, Some(0.400)),
            series(reset_at, NOW - 2 * 3600, None, Some(0.020)),
            series(NOW - 2 * 3600, NOW, None, Some(0.030)),
        ]);
        assert_eta(&eta_7d_at(&r, 0.03, NOW + 30 * DAY), 0.03, 0.01, NOW - 5 - reset_at);
    }

    // covers: UC-cockpit-observability-16
    #[test_id(tmig31l)]
    #[test]
    fn weekly_eta_is_unknown_without_a_step_dash_past_the_reset_and_zero_when_full() {
        let flat = rows(&[series(NOW - DAY, NOW, None, Some(0.160))]);
        assert_eq!(eta_7d_at(&flat, 0.16, NOW + 6 * DAY), "?", "flat");
        assert_eq!(eta_7d_at(&VecDeque::new(), 0.16, NOW + 6 * DAY), "?", "no rows");
        let step = rows(&[series(NOW - 1800, NOW - 900, None, Some(0.150)), series(NOW - 900, NOW, None, Some(0.160))]);
        assert_eq!(eta_7d_at(&step, 0.16, NOW + 600), "-", "resets first");
        assert_eq!(eta_7d_at(&step, 1.0, NOW + 6 * DAY), "0", "full");
    }

    // covers: UC-cockpit-observability-16
    #[test_id(tqfvk8y)]
    #[test]
    fn five_hour_eta_keeps_its_one_hour_rule_and_sees_a_two_point_move() {
        let eta = |r: VecDeque<Reading>| eta_5h(&r, Some(0.15), Some(NOW + 30 * DAY), NOW);
        let within = rows(&[series(NOW - 3600, NOW - 1800, Some(0.130), None), series(NOW - 1800, NOW, Some(0.150), None)]);
        assert_eta(&eta(within), 0.15, 0.02, 3595);
        let over = rows(&[
            series(NOW - 5400, NOW - 3900, Some(0.130), None),
            series(NOW - 3900, NOW - 1800, Some(0.140), None),
            series(NOW - 1800, NOW, Some(0.150), None),
        ]);
        assert_eq!(eta(over), "?");
    }

    // covers: UC-cockpit-observability-16
    #[test_id(tff491f)]
    #[test]
    fn weekly_eta_looks_back_exactly_one_day() {
        let old = |v: f64| series(NOW - 30 * 3600, NOW - 25 * 3600, None, Some(v));
        let r = rows(&[old(0.150), series(NOW - 25 * 3600, NOW, None, Some(0.160))]);
        assert_eq!(eta_7d_at(&r, 0.16, NOW + 365 * DAY), "?", "the only step is over a day old");
        let r = rows(&[old(0.140), series(NOW - 25 * 3600, NOW - 7200, None, Some(0.150)), series(NOW - 7200, NOW, None, Some(0.160))]);
        assert_eta(&eta_7d_at(&r, 0.16, NOW + 365 * DAY), 0.16, 0.01, DAY);
    }

    // covers: UC-cockpit-observability-16
    #[test_id(tkdcpvp)]
    #[test]
    fn weekly_eta_is_unknown_for_a_step_seen_over_under_ten_minutes() {
        let r = rows(&[series(NOW - 500, NOW - 250, None, Some(0.150)), series(NOW - 250, NOW, None, Some(0.160))]);
        assert_eq!(eta_7d_at(&r, 0.16, NOW + 90 * DAY), "?");
    }

    #[test_id(t4pqp0k)]
    #[test]
    fn win_vals_rejects_bool_and_out_of_range() {
        let w = win_vals(&serde_json::json!({"utilization": true, "resetsAt": 100}), 50);
        assert!(w.util.is_none());
        let w = win_vals(&serde_json::json!({"utilization": 1.5, "resetsAt": 100}), 50);
        assert!(w.util.is_none());
        let w = win_vals(&serde_json::json!({"utilization": 0.42, "resetsAt": 100}), 50);
        assert_eq!(w.util, Some(0.42));
        assert_eq!(w.reset, Some(100));
    }

    #[test_id(tixmj0t)]
    #[test]
    fn win_vals_rejects_a_window_that_already_reset() {
        let w = win_vals(&serde_json::json!({"utilization": 0.96, "resetsAt": 100}), 100);
        assert!(w.util.is_none() && w.reset.is_none());
        let w = win_vals(&serde_json::json!({"utilization": 0.96, "resetsAt": 100}), 500);
        assert!(w.util.is_none());
    }

}
