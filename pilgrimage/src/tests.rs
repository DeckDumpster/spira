use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::time::Duration;

use spira_otel::metrics::fixture::{Capture, Sample};
use testkit::TempDir;

use crate::machine::{Event, Pilgrimage, State, STATES};
use crate::*;

fn walk(p: &mut Pilgrimage, events: Vec<Event>) {
    for (i, e) in events.into_iter().enumerate() {
        p.record(e, 100 + i as u64).unwrap();
    }
}

#[test_id(t2416cx)]
#[test]
fn the_full_path_visits_every_state_in_order() {
    let mut p = Pilgrimage::new("sp-x");
    let mut seen = vec![];
    for e in [
        Event::Opened,
        Event::WalkStarted {
            n: 1,
            landed_at: 50,
        },
        Event::DefectsFiled { count: 2 },
        Event::Waiting,
        Event::WalkStarted {
            n: 2,
            landed_at: 50,
        },
        Event::Clean,
        Event::ConciergeWalkAsked { ask: "a".into() },
        Event::Done,
    ] {
        p.record(e, 1).unwrap();
        seen.push(p.state().unwrap());
    }
    for s in STATES {
        assert!(seen.contains(&s), "{} never visited", s.name());
    }
    assert_eq!((p.walks(), p.defects()), (2, 2));
}

#[test_id(toposaw)]
#[test]
fn an_illegal_move_is_refused_naming_the_state_and_writes_nothing() {
    let mut p = Pilgrimage::new("sp-x");
    walk(&mut p, vec![Event::Opened]);
    let before = p.clone();
    for bad in [
        Event::Clean,
        Event::Done,
        Event::DefectsFiled { count: 1 },
        Event::Opened,
        Event::WalkStarted { n: 2, landed_at: 0 },
    ] {
        let e = p.record(bad, 9).unwrap_err();
        assert!(e.contains("waiting"), "{e}");
    }
    assert_eq!(p, before);
    walk(&mut p, vec![Event::WalkStarted { n: 1, landed_at: 0 }]);
    assert!(p.record(Event::DefectsFiled { count: 0 }, 9).is_err());
    assert_eq!(p.state(), Some(State::Walking));
}

#[test_id(tn8wo94)]
#[test]
fn a_bead_id_cannot_name_a_path() {
    let tmp = TempDir::new("pilgrimage-id");
    let store = FileStore::new(tmp.path().to_path_buf());
    assert!(store.record("../x", Event::Opened, 1).is_err());
}

/// The Concierge's mailbox and the item verbs, recording what each was asked.
#[derive(Default)]
struct World {
    mail_down: Cell<bool>,
    mail: RefCell<Vec<(String, String)>>,
    items: RefCell<Vec<String>>,
}

impl Concierge for World {
    fn title(&self, id: &str) -> Result<String, String> {
        Ok(format!("Pilgrimage: the feature of {id}"))
    }

    fn ask(&self, _: &str, subject: &str, body: &str, _: &str) -> Result<String, String> {
        if self.mail_down.get() {
            return Err("mail is down".into());
        }
        self.mail.borrow_mut().push((subject.into(), body.into()));
        Ok("mail:concierge".into())
    }
}

impl Items for World {
    fn close(&self, id: &str, _: &str) -> Result<(), String> {
        self.items.borrow_mut().push(format!("close {id}"));
        Ok(())
    }
    fn release(&self, id: &str) -> Result<(), String> {
        self.items.borrow_mut().push(format!("release {id}"));
        Ok(())
    }
    fn file(&self, repo: &str, title: &str, _: &str) -> Result<String, String> {
        self.items.borrow_mut().push(format!("file {repo} {title}"));
        Ok("sp-new".into())
    }
    fn block(&self, id: &str, on: &str) -> Result<(), String> {
        self.items.borrow_mut().push(format!("block {id} {on}"));
        Ok(())
    }
}

fn walks(tmp: &TempDir, cap: &Capture, now: u64) -> Walks {
    let sink = MetricsSink::new(Some(&cap.addr), "fixture", Duration::from_secs(30));
    Walks::new(tmp.path(), sink, now)
}

fn state(w: &Walks) -> &'static str {
    w.load("sp-p").and_then(|p| p.state()).unwrap().name()
}

fn values(samples: &[Sample], name: &str) -> Vec<f64> {
    samples
        .iter()
        .filter(|s| s.name == name)
        .map(|s| s.value)
        .collect()
}

fn series_read(dashboard: &str) -> BTreeSet<&str> {
    dashboard
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .filter(|w| w.starts_with("spira_pilgrimage_"))
        .collect()
}

#[test_id(trnwv39)]
#[test]
fn a_walk_with_a_defect_then_a_clean_one_reaches_the_concierge_once_and_charts() {
    let tmp = TempDir::new("pilgrimage-walk");
    let cap = Capture::start();
    let world = World::default();
    let w = walks(&tmp, &cap, 100);
    w.open("sp-p").unwrap();
    assert_eq!(state(&w), "waiting");

    w.start("sp-p", 40).unwrap();
    assert_eq!(state(&w), "walking");
    w.defect("sp-p").unwrap();
    assert_eq!(state(&w), "defects-filed");
    assert!(!w.over("sp-p"));
    assert_eq!(w.finish("sp-p", &[]), Ok(Finish::Waits));
    assert_eq!(w.finish("sp-p", &[]), Ok(Finish::Waits));
    assert_eq!(state(&w), "waiting");
    assert!(w.over("sp-p"));
    assert!(w.send_pending(&world).is_empty());

    // The defect landed, so the item is claimed again.
    let w = walks(&tmp, &cap, 500);
    w.start("sp-p", 450).unwrap();
    assert_eq!(w.finish("sp-p", &[]), Ok(Finish::Held));
    assert_eq!(state(&w), "clean");

    world.mail_down.set(true);
    assert!(w.send_pending(&world)[0].is_err());
    assert_eq!(state(&w), "clean");
    world.mail_down.set(false);
    assert_eq!(w.send_pending(&world), [Ok("sp-p".to_string())]);
    assert!(w.send_pending(&world).is_empty());
    assert_eq!(world.mail.borrow().len(), 1);
    assert!(world.mail.borrow()[0]
        .1
        .contains("pilgrimage report sp-p clean"));
    assert_eq!(state(&w), "concierge-walk");

    w.report("sp-p", Report::Clean, &world).unwrap();
    assert_eq!(state(&w), "done");
    assert_eq!(*world.items.borrow(), ["close sp-p"]);

    let (closed, samples) = cap.wait_until(
        |all| all.iter().any(|s| s.name == CLOSED),
        Duration::from_secs(30),
    );
    assert!(closed, "{samples:?}");
    let states: BTreeSet<&str> = samples.iter().filter_map(|s| s.label("state")).collect();
    assert_eq!(states, STATES.iter().map(|s| s.name()).collect());
    assert_eq!(values(&samples, STARTED), [1.0]);
    assert_eq!(values(&samples, CLOSED), [1.0]);
    assert_eq!(values(&samples, DEFECTS_FILED), [1.0]);
    assert_eq!(values(&samples, CLEAN_SECONDS), [460.0]);
    assert_eq!(values(&samples, REQUEST_REFUSED), [1.0, 0.0]);
    assert!(values(&samples, WALKS).contains(&2.0));
    assert!(values(&samples, DEFECTS).contains(&1.0));
    let sent: BTreeSet<&str> = samples.iter().map(|s| s.name.as_str()).collect();
    let read = series_read(include_str!(
        "../../spira/metrics/grafana/dashboards/pilgrimages.json"
    ));
    assert!(read.len() > 1 && read.is_subset(&sent), "{read:?} {sent:?}");
}

#[test_id(tr06n9k)]
#[test]
fn a_defect_of_the_concierges_walk_is_filed_on_the_pilgrimage_and_it_waits_again() {
    let tmp = TempDir::new("pilgrimage-defect");
    let cap = Capture::start();
    let world = World::default();
    let w = walks(&tmp, &cap, 100);
    w.start("sp-p", 40).unwrap();
    w.finish("sp-p", &[]).unwrap();
    let report = Report::Defect {
        repo: "shop".into(),
        title: "cart is empty".into(),
        body_file: "-".into(),
    };
    assert!(w.report("sp-p", report.clone(), &world).is_err());
    assert!(world.items.borrow().is_empty());
    w.send_pending(&world);
    assert_eq!(state(&w), "concierge-walk");

    w.report("sp-p", report, &world).unwrap();
    assert_eq!(state(&w), "waiting");
    assert_eq!(
        *world.items.borrow(),
        [
            "file shop cart is empty",
            "block sp-p sp-new",
            "release sp-p"
        ]
    );
}

#[test_id(tpzntdv)]
#[test]
fn a_walk_with_a_step_not_done_is_not_clean_and_the_concierge_is_sent_the_step() {
    let tmp = TempDir::new("pilgrimage-missed");
    let cap = Capture::start();
    let world = World::default();
    let w = walks(&tmp, &cap, 100);
    w.start("sp-p", 40).unwrap();
    assert_eq!(
        w.finish("sp-p", &["pay with a card".into()]),
        Ok(Finish::Held)
    );
    assert_eq!(state(&w), "waiting");
    assert!(w.over("sp-p"));
    w.send_pending(&world);
    assert!(world.mail.borrow()[0]
        .1
        .contains("- not done by the pilgrim: pay with a card"));
    assert_eq!(state(&w), "concierge-walk");
    assert!(world.items.borrow().is_empty());
    let (asked, samples) = cap.wait_until(
        |all| {
            all.iter()
                .any(|s| s.label("state") == Some("concierge-walk"))
        },
        Duration::from_secs(30),
    );
    assert!(asked, "{samples:?}");
    assert!(!samples.iter().any(|s| s.label("state") == Some("clean")));
    assert!(values(&samples, CLOSED).is_empty());

    w.report("sp-p", Report::Again, &world).unwrap();
    assert_eq!(*world.items.borrow(), ["release sp-p"]);
    w.start("sp-p", 40).unwrap();
    assert_eq!(state(&w), "walking");
    w.finish("sp-p", &["pay with a card".into()]).unwrap();
    w.send_pending(&world);
    let mail = world.mail.borrow();
    assert_ne!(mail[0].0, mail[1].0, "mail refuses a repeated subject");
}
