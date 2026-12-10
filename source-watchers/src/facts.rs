//! The facts: each active manifest row's log and cursor, each `extern` row's unit and health
//! assertion, and the mail check's inputs.

use std::collections::BTreeMap;
use std::time::Duration;

use runtime::units::{UnitHandle, UnitState, Units};
use watchd::context::Context;
use watchd::manifest::Kind;
use watcher_pure::facts::{
    Health, HealthFacts, MailFacts, MailInputs, RowFacts, Rows, DEADLINE_MS,
};

/// A probe that outlasts this is degraded, so the message that carries every probe answers
/// inside its deadline.
const PROBE_CAP: Duration = Duration::from_millis(DEADLINE_MS - 1_000);

fn manifest(ctx: &Context) -> Result<Vec<watchd::manifest::Row>, String> {
    watchd::commands::load_rows_or_report(ctx)
        .map_err(|code| format!("the manifest could not be read (exit {code})"))
}

/// Every row that is not `off`, with its lines, cursor and the unread lines past it.
pub fn rows(ctx: &Context) -> Result<String, String> {
    let filter = watchd::filter::Filter::compile(&ctx.actionable).ok();
    let mut out = Rows::default();
    for r in manifest(ctx)? {
        let kind = match r.kind {
            Kind::Log => "log",
            Kind::Extern => "extern",
            Kind::Off => continue,
        };
        let mut row = RowFacts {
            name: r.name.clone(),
            kind: kind.into(),
            ..RowFacts::default()
        };
        if let Some(lf) = watchd::paths::logfile(&ctx.run, &r.name, r.kind, &r.target) {
            row.lines = watchd::fs_ops::total_lines(&lf);
            row.cursor =
                watchd::fs_ops::read_pos(&watchd::paths::cursorfile(&ctx.run, &r.name), row.lines);
            if row.lines > row.cursor {
                row.unread = watchd::fs_ops::read_range(&lf, row.cursor, row.lines);
            }
        }
        row.actionable = (0..row.unread.len())
            .filter(|i| filter.as_ref().is_some_and(|f| f.matches(&row.unread[*i])))
            .collect();
        out.rows.push(row);
    }
    serde_json::to_string(&out).map_err(|e| e.to_string())
}

/// The unit an extern row's health is read from.
fn extern_unit(instance: &str, target: &str) -> String {
    if instance.is_empty() {
        format!("spira-{target}.service")
    } else {
        format!("spira-{target}-{instance}.service")
    }
}

/// The halt marker, the unit facts of every extern row from the unit manager, and the health
/// assertion of each whose unit is active.
pub fn health(ctx: &Context, units: &dyn Units) -> Result<String, String> {
    let mut out = HealthFacts {
        halted: std::path::Path::new(&ctx.run).join("world.halted").exists(),
        ..HealthFacts::default()
    };
    let mut probes = vec![];
    for r in manifest(ctx)?
        .into_iter()
        .filter(|r| r.kind == Kind::Extern)
    {
        let unit = extern_unit(&ctx.instance, &r.target);
        let facts = units.facts(&UnitHandle::named(&unit)).map_err(|e| e.0)?;
        if facts.state == UnitState::Absent {
            continue;
        }
        let state = format!("{:?}", facts.state).to_lowercase();
        out.units.insert(unit, (state.clone(), 0));
        if state == "active" {
            probes.push((r.name, r.health));
        } else {
            out.health.insert(
                r.name,
                Health::Degraded(format!("unit is {state} — no writer")),
            );
        }
    }
    let timeout = ctx.health_timeout().min(PROBE_CAP);
    let probed: BTreeMap<String, Health> = std::thread::scope(|scope| {
        let running: Vec<_> = probes
            .iter()
            .map(|(name, command)| {
                (
                    name,
                    scope.spawn(move || match watchd::health::probe(command, timeout) {
                        watchd::health::Health::Degraded(why) => Health::Degraded(why),
                        _ => Health::Ok,
                    }),
                )
            })
            .collect();
        running
            .into_iter()
            .map(|(name, h)| {
                let seen = h
                    .join()
                    .unwrap_or_else(|_| Health::Degraded("the probe panicked".into()));
                (name.clone(), seen)
            })
            .collect()
    });
    out.health.extend(probed);
    serde_json::to_string(&out).map_err(|e| e.to_string())
}

/// Of the mail check, only its inputs: no process, no mail.
pub fn mail() -> Result<String, String> {
    let inputs = watchd::mail_health::Config::load().ok().map(|c| {
        let watchd::mail_health::Inputs { fingerprint, due } = watchd::mail_health::inputs(&c);
        MailInputs { fingerprint, due }
    });
    serde_json::to_string(&MailFacts { inputs }).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Arc;

    use runtime::ports::VirtualClock;
    use runtime::units::{ScriptedUnits, UnitFacts};
    use testkit::TempDir;

    use super::*;

    fn context(dir: &TempDir) -> Context {
        Context {
            run: dir.join("run").display().to_string(),
            watchers: dir.join("watchers").display().to_string(),
            watchers_overlay: dir.join("overlay").display().to_string(),
            conf_file: String::new(),
            actionable: "ERROR|STRANDED".into(),
            health_timeout: "1".into(),
            notify_age: "1800".into(),
            id_prefix: String::new(),
            placeholders: HashMap::new(),
            systemctl: "systemctl".into(),
            systemctl_override: None,
            instance: "prod".into(),
            now: 0,
        }
    }

    fn lines(path: &std::path::Path, text: &str) -> String {
        std::fs::write(path, text).unwrap();
        path.display().to_string()
    }

    fn rows_of(ctx: &Context) -> Rows {
        serde_json::from_str(&rows(ctx).unwrap()).unwrap()
    }

    #[test_id(tuti82s)]
    #[test]
    fn a_log_row_reports_its_lines_its_cursor_and_the_unread_lines_that_match_the_pattern() {
        let dir = TempDir::new("source-watchers-rows");
        let log = lines(&dir.join("a.log"), "old\nERROR one\nquiet\nSTRANDED two\n");
        std::fs::write(
            dir.join("watchers"),
            format!("a|log|{log}\n?retired|log|@SPIRA_WIKI@/x.log\n"),
        )
        .unwrap();
        let mut ctx = context(&dir);
        ctx.placeholders.insert("SPIRA_WIKI".into(), String::new());
        std::fs::create_dir_all(watchd::paths::watchd_dir(&ctx.run)).unwrap();
        std::fs::write(watchd::paths::cursorfile(&ctx.run, "a"), "1\n").unwrap();
        let seen = rows_of(&ctx);
        assert_eq!(seen.rows.len(), 1, "an off row is not active: {seen:?}");
        let a = &seen.rows[0];
        assert_eq!((a.name.as_str(), a.kind.as_str()), ("a", "log"));
        assert_eq!((a.lines, a.cursor), (4, 1));
        assert_eq!(a.unread, ["ERROR one", "quiet", "STRANDED two"]);
        assert_eq!(a.actionable, [0, 2]);
    }

    #[test_id(t8pqz5n)]
    #[test]
    fn a_row_added_to_an_overlay_is_in_the_next_answer_with_nothing_else_changed() {
        let dir = TempDir::new("source-watchers-overlay");
        let log = lines(&dir.join("a.log"), "ERROR x\n");
        std::fs::write(dir.join("watchers"), format!("a|log|{log}\n")).unwrap();
        let ctx = context(&dir);
        assert_eq!(rows_of(&ctx).rows.len(), 1);
        let added = lines(&dir.join("b.log"), "STRANDED y\n");
        std::fs::create_dir_all(dir.join("overlay")).unwrap();
        std::fs::write(
            dir.join("overlay/mine.watchers"),
            format!("b|log|{added}\n"),
        )
        .unwrap();
        let names: Vec<String> = rows_of(&ctx).rows.into_iter().map(|r| r.name).collect();
        assert_eq!(names, ["a", "b"]);
    }

    #[test_id(tbphtui)]
    #[test]
    fn a_manifest_that_cannot_be_read_is_an_error_naming_it_and_not_an_empty_answer() {
        let dir = TempDir::new("source-watchers-missing");
        let why = rows(&context(&dir)).unwrap_err();
        assert!(why.contains("manifest could not be read"), "{why}");
    }

    fn units(installed: &[(&str, UnitState)]) -> ScriptedUnits {
        let units = ScriptedUnits::new(Arc::new(VirtualClock::new(0)));
        for (name, state) in installed {
            units.install(
                name,
                UnitFacts {
                    state: *state,
                    main_pid: None,
                    exit: None,
                    since_ms: None,
                },
            );
        }
        units
    }

    fn health_of(ctx: &Context, units: &ScriptedUnits) -> HealthFacts {
        serde_json::from_str(&health(ctx, units).unwrap()).unwrap()
    }

    #[test_id(ti8dh7x)]
    #[test]
    fn an_extern_rows_unit_is_reported_and_one_that_is_not_active_is_degraded_without_a_probe() {
        let dir = TempDir::new("source-watchers-health");
        std::fs::write(
            dir.join("watchers"),
            "up|extern|up\ndown|extern|down\ngone|extern|gone\nplain|log|/dev/null\n",
        )
        .unwrap();
        let ctx = context(&dir);
        let facts = health_of(
            &ctx,
            &units(&[
                ("spira-up-prod.service", UnitState::Active),
                ("spira-down-prod.service", UnitState::Inactive),
            ]),
        );
        assert_eq!(facts.health["up"], Health::Ok, "no assertion is no failure");
        assert_eq!(
            facts.health["down"],
            Health::Degraded("unit is inactive — no writer".into())
        );
        assert!(
            !facts.health.contains_key("gone"),
            "an absent unit says nothing"
        );
        assert!(!facts.health.contains_key("plain"));
        assert_eq!(facts.units["spira-down-prod.service"].0, "inactive");
        assert!(!facts.halted);
    }

    #[test_id(tely3td)]
    #[test]
    fn the_halt_marker_is_reported() {
        let dir = TempDir::new("source-watchers-halt");
        std::fs::write(dir.join("watchers"), "").unwrap();
        let ctx = context(&dir);
        std::fs::create_dir_all(&ctx.run).unwrap();
        std::fs::write(std::path::Path::new(&ctx.run).join("world.halted"), "").unwrap();
        assert!(health_of(&ctx, &units(&[])).halted);
    }
}
