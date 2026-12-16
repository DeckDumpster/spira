use super::*;
use lifecycle::bead::{apply, BeadEvent, HoldKind};
use std::collections::BTreeMap;

const ITEM: &str = "sp-item";
const PASS: &str = "sp-pass";
const TIP: &str = "aaaa111122223333444455556666777788889999";
const NEXT: &str = "bbbb111122223333444455556666777788889999";
const ONE: &str = "https://github.com/user-attachments/assets/1";
const TWO: &str = "https://github.com/user-attachments/assets/2";

struct Fake {
    bodies: BTreeMap<String, String>,
    rows: BTreeMap<String, LifecycleRow>,
    meta: BTreeMap<(String, String), String>,
    notes: Vec<(String, String)>,
    filed: Vec<String>,
    asks: Vec<(String, String)>,
    run: testkit::TempDir,
    unreadable: bool,
    rows_unreadable: bool,
}

impl Fake {
    /// An item naming `images` of the issue it was filed from, submitted at [`TIP`].
    fn submitted(images: &[&str]) -> Fake {
        let body: String = images.iter().map(|u| format!("![shot]({u})\n")).collect();
        let mut f = Fake {
            bodies: BTreeMap::new(),
            rows: BTreeMap::new(),
            meta: BTreeMap::new(),
            notes: Vec::new(),
            filed: Vec::new(),
            asks: Vec::new(),
            run: testkit::TempDir::new("issue-match"),
            unreadable: false,
            rows_unreadable: false,
        };
        f.bodies.insert(ITEM.into(), format!("The page.\n{body}"));
        let mut row = LifecycleRow::filed(ITEM);
        row.state = BeadState::Working;
        f.rows.insert(ITEM.into(), row);
        bind(&mut f, ITEM).unwrap();
        f.submit(TIP);
        f.bodies.insert(
            PASS.into(),
            format!("Item: {ITEM}\nRepo: demo\nTip: {TIP}\n"),
        );
        f
    }

    fn submit(&mut self, tip: &str) {
        let row = self.rows.get_mut(ITEM).unwrap();
        row.state = BeadState::Working;
        let row = row.clone();
        self.event(&row, BeadEventKind::Submit { tip: tip.into() })
            .unwrap();
    }

    fn held(&self) -> bool {
        self.rows[ITEM].holds.contains(&HoldKind::IssueMatch)
    }

    fn render(&self, tip: &str, name: &str) -> String {
        let dir = self.run.join(format!("shots/match.{ITEM}.{name}/{tip}"));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join(format!("{name}.png"));
        std::fs::write(&file, b"png").unwrap();
        file.display().to_string()
    }

    fn say(&mut self, args: &[&str], rows: &str) -> Result<String, (i32, String)> {
        let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        verb(self, PASS, &args, Some(rows))
    }
}

impl World for Fake {
    fn filed(&self, id: &str) -> Result<Filed, String> {
        if self.unreadable {
            return Err("the content store did not answer".into());
        }
        Ok(Filed {
            description: self.bodies[id].clone(),
            external_ref: "github:o/r#1".into(),
            drafted_by: None,
        })
    }
    fn row(&self, id: &str) -> Result<LifecycleRow, String> {
        if self.rows_unreadable {
            return Err("the control store did not answer".into());
        }
        Ok(self.rows[id].clone())
    }
    fn repo(&self, _: &str) -> Result<String, String> {
        Ok("demo".into())
    }
    fn event(&mut self, row: &LifecycleRow, kind: BeadEventKind) -> Result<(), String> {
        let out = apply(
            &self.rows[&row.bead_id],
            &BeadEvent {
                expect: row.state,
                version: row.version,
                kind,
                actor: PERSONA.into(),
                at: Some(1),
            },
        );
        if !out.applied {
            return Err(format!("{:?}", out.refusal));
        }
        self.rows.insert(row.bead_id.clone(), out.row);
        Ok(())
    }
    fn metadata(&self, id: &str, key: &str) -> Result<Option<String>, String> {
        Ok(self.meta.get(&(id.into(), key.into())).cloned())
    }
    fn set_metadata(&mut self, id: &str, key: &str, value: &str) -> Result<(), String> {
        self.meta.insert((id.into(), key.into()), value.into());
        Ok(())
    }
    fn note(&mut self, id: &str, text: &str) -> Result<(), String> {
        self.notes.push((id.into(), text.into()));
        Ok(())
    }
    fn file_pass(
        &mut self,
        _: &str,
        _: &str,
        _: &str,
        body: &str,
        _: bool,
    ) -> Result<String, String> {
        self.filed.push(body.into());
        Ok(format!("sp-pass{}", self.filed.len()))
    }
    fn ask_concierge(&mut self, item: &str, subject: &str, _: &str) -> Result<(), String> {
        self.asks.push((item.into(), subject.into()));
        Ok(())
    }
    fn fetch(&mut self, _: &str, to: &Path) -> Result<(), String> {
        std::fs::write(to, png(780, Some(5669))).map_err(|e| e.to_string())
    }
    fn run_dir(&self) -> Result<PathBuf, String> {
        Ok(self.run.path().to_path_buf())
    }
    fn body(&self, id: &str) -> Result<String, String> {
        Ok(self.bodies[id].clone())
    }
}

/// A PNG header of `width`, with a pHYs chunk of `ppm` pixels per metre.
fn png(width: u32, ppm: Option<u32>) -> Vec<u8> {
    let mut b = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut chunk = |kind: &[u8], data: Vec<u8>| {
        b.extend((data.len() as u32).to_be_bytes());
        b.extend(kind);
        b.extend(data);
        b.extend([0; 4]);
    };
    let mut head = width.to_be_bytes().to_vec();
    head.extend(650u32.to_be_bytes());
    head.extend([0; 5]);
    chunk(b"IHDR", head);
    if let Some(ppm) = ppm {
        let mut phys = ppm.to_be_bytes().to_vec();
        phys.extend(ppm.to_be_bytes());
        phys.push(1);
        chunk(b"pHYs", phys);
    }
    chunk(b"IDAT", vec![0]);
    b
}

#[test_id(ta54bg5)]
#[test]
fn a_tip_of_an_item_naming_images_gets_exactly_one_pass() {
    let mut f = Fake::submitted(&[ONE]);
    assert!(f.held());
    assert!(file_owed(&mut f, ITEM).unwrap().is_some());
    assert_eq!(file_owed(&mut f, ITEM).unwrap(), None);
    assert_eq!(f.filed, [format!("Item: {ITEM}\nRepo: demo\nTip: {TIP}\n")]);
    f.submit(NEXT);
    assert!(
        file_owed(&mut f, ITEM).unwrap().is_some(),
        "a new tip owes a new pass"
    );
}

#[test_id(tehhefm)]
#[test]
fn an_item_naming_no_image_is_not_held_and_starts_no_pass() {
    let mut f = Fake::submitted(&[]);
    assert!(!f.held());
    assert_eq!(file_owed(&mut f, ITEM).unwrap(), None);
    assert!(f.filed.is_empty());
}

#[test_id(tdz8tl7)]
#[test]
fn an_unreadable_item_is_held_rather_than_passed_over() {
    let mut f = Fake::submitted(&[]);
    f.unreadable = true;
    assert!(bind(&mut f, ITEM).is_err());
    bind_or_hold(&mut f, ITEM).unwrap();
    assert!(f.held());
}

#[test_id(tqwxau5)]
#[test]
fn none_takes_a_render_of_every_image_at_the_tip_and_then_the_tip_may_land() {
    let mut f = Fake::submitted(&[ONE, TWO]);
    let (a, b) = (f.render(TIP, "a-390"), f.render(TIP, "b-390"));
    let (code, why) = f.say(&["none"], &format!("image 1 | {a}")).unwrap_err();
    assert!(code == REFUSED && why.contains(TWO), "{why}");
    let stale = f.render("oldtip", "b-390");
    let (_, why) = f
        .say(&["none"], &format!("image 1 | {a}\nimage 2 | {stale}"))
        .unwrap_err();
    assert!(why.contains("is not a render"), "{why}");
    assert!(f.held());
    f.say(&["none"], &format!("image 1 | {a}\n{TWO} | {b}"))
        .unwrap();
    assert!(!f.held());
    let note = &f.notes.last().unwrap().1;
    assert!(
        note.contains(ONE) && note.contains(TWO) && note.contains("a-390.png"),
        "{note}"
    );
}

#[test_id(tz52817)]
#[test]
fn a_none_for_an_earlier_tip_does_not_count() {
    let mut f = Fake::submitted(&[ONE]);
    let a = f.render(TIP, "a-390");
    f.submit(NEXT);
    let (code, why) = f.say(&["none"], &format!("image 1 | {a}")).unwrap_err();
    assert!(code == REFUSED && why.contains("moot"), "{why}");
    assert!(f.held());
}

#[test_id(t7bu1em)]
#[test]
fn differences_are_counted_by_their_rows_and_return_the_item() {
    let mut f = Fake::submitted(&[ONE]);
    let a = f.render(TIP, "a-390");
    let rows =
        format!("image 1 | {a} | the title is left of centre\nimage 1 | {a} | the button is blue");
    let (code, why) = f.say(&["differences", "1"], &rows).unwrap_err();
    assert!(code == REFUSED && why.contains("over a list of 2"), "{why}");
    assert_eq!(f.rows[ITEM].state, BeadState::Submitted);
    f.say(&["differences", "2"], &rows).unwrap();
    assert_eq!(f.rows[ITEM].state, BeadState::Rework);
    let note = &f.notes.last().unwrap().1;
    assert!(
        note.contains("left of centre") && note.contains("is blue"),
        "{note}"
    );
}

#[test_id(toykuij)]
#[test]
fn marked_apple_face_rows_are_listed_apart_and_not_counted() {
    let mut f = Fake::submitted(&[ONE]);
    let a = f.render(TIP, "a-390");
    let rows = format!(
        "image 1 | {a} | the button is blue\n\
         image 1 | {a} | apple-face SF Pro Text: the body is set wider\n\
         image 1 | {a} | apple-face -apple-system: the title wraps"
    );
    f.say(&["differences", "1"], &rows).unwrap();
    assert_eq!(f.rows[ITEM].state, BeadState::Rework);
    let note = &f.notes.last().unwrap().1;
    assert!(note.contains(": 1 difference(s)"), "{note}");
    let (counted, excused) = note.split_once(APPLE_HEADING).expect(note);
    assert!(
        counted.contains("is blue") && !counted.contains("wraps"),
        "{note}"
    );
    assert!(
        excused.contains("SF Pro Text: the body is set wider")
            && excused.contains("-apple-system: the title wraps"),
        "{note}"
    );
}

#[test_id(txprljn)]
#[test]
fn a_verdict_of_marked_rows_alone_lets_the_tip_land_and_lists_them() {
    for verdict in [&["none"][..], &["differences", "0"][..]] {
        let mut f = Fake::submitted(&[ONE, TWO]);
        let (a, b) = (f.render(TIP, "a-390"), f.render(TIP, "b-390"));
        let rows = format!(
            "image 1 | {a} | apple-face BlinkMacSystemFont: wider\n\
             image 2 | {b} | apple-face \"San Francisco\": wraps"
        );
        f.say(verdict, &rows).unwrap();
        assert!(!f.held(), "{verdict:?}");
        assert_eq!(done_refusal(&f, PASS), None);
        let note = &f.notes.last().unwrap().1;
        assert!(
            note.contains(APPLE_HEADING)
                && note.contains("BlinkMacSystemFont: wider")
                && note.contains("San Francisco: wraps"),
            "{note}"
        );
    }
}

#[test_id(tnmjwr0)]
#[test]
fn a_marked_row_does_not_stand_in_for_another_images_render() {
    let mut f = Fake::submitted(&[ONE, TWO]);
    let a = f.render(TIP, "a-390");
    let (code, why) = f
        .say(
            &["none"],
            &format!("image 1 | {a} | apple-face SF Pro: wider"),
        )
        .unwrap_err();
    assert!(code == REFUSED && why.contains(TWO), "{why}");
    assert!(f.held());
}

#[test_id(t0vcqvz)]
#[test]
fn an_apple_face_is_known_however_a_font_stack_spells_it() {
    for face in [
        "SFMono-Regular",
        "SFProText-Regular",
        "SFProDisplay-Regular",
        "SF-Pro",
        ".SFNSText",
        "SF Pro Rounded",
        "system-ui",
    ] {
        assert!(is_apple_face(face), "{face}");
    }
    for face in ["SF Fedora", "SF Prototype", "Inter", "ui-sans-serif"] {
        assert!(!is_apple_face(face), "{face}");
    }
}

#[test_id(tvu865a)]
#[test]
fn a_none_refuses_an_unmarked_difference_and_keeps_the_hold() {
    let mut f = Fake::submitted(&[ONE]);
    let a = f.render(TIP, "a-390");
    let (code, why) = f
        .say(&["none"], &format!("image 1 | {a} | the button is blue"))
        .unwrap_err();
    assert!(
        code == REFUSED && why.contains("each row of a `none`"),
        "{why}"
    );
    assert!(f.held() && f.notes.is_empty());
}

#[test_id(ti00o79)]
#[test]
fn only_a_listed_apple_face_can_be_marked() {
    let mut f = Fake::submitted(&[ONE]);
    let a = f.render(TIP, "a-390");
    for face in ["Inter", "Segoe UI", "SF Fedora", ""] {
        let (code, why) = f
            .say(
                &["none"],
                &format!("image 1 | {a} | apple-face {face}: wider"),
            )
            .unwrap_err();
        assert!(code == REFUSED && why.contains("apple-face"), "{why}");
    }
    assert!(f.held());
}

#[test_id(tdobc75)]
#[test]
fn cannot_check_keeps_the_tip_and_asks_the_concierge_once_naming_the_item() {
    let mut f = Fake::submitted(&[ONE]);
    f.say(
        &["cannot-check"],
        "image 1: no path reaches the empty state",
    )
    .unwrap();
    assert!(f.held() && f.rows[ITEM].state == BeadState::Submitted);
    assert_eq!(f.asks.len(), 1);
    assert!(
        f.asks[0].0 == ITEM && f.asks[0].1.contains(ITEM),
        "{:?}",
        f.asks
    );
    assert!(f.notes.last().unwrap().1.contains("empty state"));
}

#[test_id(tb6epgs)]
#[test]
fn a_pass_finishes_only_once_its_tip_has_a_verdict_or_is_moot() {
    let mut f = Fake::submitted(&[ONE]);
    assert!(done_refusal(&f, PASS).unwrap().1.contains("no verdict"));
    f.say(&["cannot-check"], "no route").unwrap();
    assert_eq!(done_refusal(&f, PASS), None);
    let mut moved = Fake::submitted(&[ONE]);
    moved.submit(NEXT);
    assert_eq!(done_refusal(&moved, PASS), None);
}

#[test_id(tuqb5i3)]
#[test]
fn show_fetches_each_image_and_names_its_default_width() {
    let mut f = Fake::submitted(&[ONE]);
    let out = f.say(&["show"], "").unwrap();
    assert!(out.contains(issue::MATCH_RULE), "{out}");
    assert!(out.contains("image-1.png"), "{out}");
    assert!(
        out.contains("Pixel width: 780, declared density: 2, default render width: 390"),
        "{out}"
    );
    assert!(
        out.contains(&format!("steward render demo spira/{ITEM}@{TIP}")),
        "{out}"
    );
}

#[test_id(t2shu7k)]
#[test]
fn show_gives_each_image_its_render_command_and_the_order_for_the_width() {
    let mut f = Fake::submitted(&[ONE, TWO]);
    let out = f.say(&["show"], "").unwrap();
    let dir = f.run.join(format!("issue-match/{ITEM}"));
    for n in [1, 2] {
        let command = format!(
            "steward render demo spira/{ITEM}@{TIP} <url-path> --width <css-px> --image {}",
            dir.join(format!("image-{n}.png")).display()
        );
        assert!(out.contains(&command), "{out}");
    }
    assert_eq!(out.matches("Pixel height: 650").count(), 2, "{out}");
    let at = |said: &str| out.find(said).unwrap_or_else(|| panic!("{said}: {out}"));
    let stated = at("1. the width the issue's text states");
    let lined_up = at("columns, margins and panel widths line up with the image's");
    let default = at("3. failing that, the image's default render width");
    assert!(stated < lined_up && lined_up < default, "{out}");
    assert_eq!(out.matches("1. the width").count(), 1, "{out}");
}

#[test_id(t2x8vv2)]
#[test]
fn a_png_with_no_declared_density_is_read_at_one() {
    assert_eq!(shape(&png(390, None)).unwrap().density, 1);
}

#[test_id(t64ss9w)]
#[test]
fn the_forge_token_goes_only_to_the_forge() {
    assert!(on_the_forge("https://github.com/user-attachments/assets/1"));
    assert!(on_the_forge(
        "https://private-user-images.githubusercontent.com/1.png"
    ));
    for url in [
        "https://github.com.evil.example/x.png",
        "http://github.com/x.png",
        "https://example.com/?u=https://github.com/",
    ] {
        assert!(!on_the_forge(url), "{url}");
    }
}

#[test_id(tl345w2)]
#[test]
fn differences_return_the_item_from_certified_and_from_delivery() {
    for state in [BeadState::Certified, BeadState::InDelivery] {
        let mut f = Fake::submitted(&[ONE]);
        f.rows.get_mut(ITEM).unwrap().state = state;
        let a = f.render(TIP, "a-390");
        f.say(&["differences", "1"], &format!("image 1 | {a} | blue"))
            .unwrap();
        assert_eq!(f.rows[ITEM].state, BeadState::Rework, "{state:?}");
    }
}

#[test_id(tbpmzs3)]
#[test]
fn a_pass_run_by_hand_on_a_landed_item_records_its_differences_and_moves_nothing() {
    let mut f = Fake::submitted(&[ONE]);
    f.rows.get_mut(ITEM).unwrap().state = BeadState::Landed;
    assert!(done_refusal(&f, PASS).is_some(), "it still owes a verdict");
    let a = f.render(TIP, "a-390");
    f.say(&["differences", "1"], &format!("image 1 | {a} | blue"))
        .unwrap();
    assert_eq!(f.rows[ITEM].state, BeadState::Landed);
    assert!(f.notes.last().unwrap().1.contains("blue"));
    assert_eq!(done_refusal(&f, PASS), None);
}

#[test_id(tkkulfl)]
#[test]
fn a_tip_that_could_not_be_checked_says_so_on_the_item_and_can_be_passed_again() {
    let mut f = Fake::submitted(&[ONE]);
    file_owed(&mut f, ITEM).unwrap();
    f.say(&["cannot-check"], "no route").unwrap();
    assert_eq!(
        f.metadata(ITEM, VERDICT_KEY).unwrap(),
        Some(format!("cannot-check {TIP}"))
    );
    let args = ["file".to_string()];
    let again = ["file".to_string(), "--again".to_string()];
    verb(&mut f, ITEM, &args, None).unwrap();
    assert_eq!(f.filed.len(), 1, "one pass for a tip");
    verb(&mut f, ITEM, &again, None).unwrap();
    assert_eq!(f.filed.len(), 2);
    assert_eq!(f.metadata(ITEM, VERDICT_KEY).unwrap(), Some(String::new()));
}

/// A WebP header of the extended form, `width` pixels wide.
fn webp_of(width: u32) -> Vec<u8> {
    let mut b = b"RIFF\0\0\0\0WEBPVP8X\x0a\0\0\0\0\0\0\0".to_vec();
    b.extend(&(width - 1).to_le_bytes()[..3]);
    b.extend([0; 3]);
    b
}

#[test_id(tg2cuyu)]
#[test]
fn a_webp_is_named_by_its_format_and_an_svg_is_said_to_be_unviewable() {
    let dir = testkit::TempDir::new("issue-match-shapes");
    let file = dir.join("image-1");
    std::fs::write(&file, webp_of(780)).unwrap();
    let said = describe(&file, "steward render");
    assert!(
        said.contains("image-1.webp") && said.contains("Pixel width: 780"),
        "{said}"
    );
    std::fs::write(&file, b"<?xml version=\"1.0\"?><svg width=\"9\"/>").unwrap();
    assert!(describe(&file, "steward render").contains("cannot-check"));
}

#[test_id(t3lhrcj)]
#[test]
fn an_image_of_no_readable_size_is_cannot_check_and_gets_no_render_command() {
    let dir = testkit::TempDir::new("issue-match-unsized");
    let file = dir.join("image-1");
    std::fs::write(&file, b"\xFF\xD8torn").unwrap();
    let said = describe(&file, "steward render");
    assert!(said.contains("record `cannot-check`"), "{said}");
    assert!(!said.contains("Render:"), "{said}");
}

#[test_id(t8t52wm)]
#[test]
fn a_pass_whose_row_cannot_be_read_may_not_finish() {
    let mut f = Fake::submitted(&[ONE]);
    f.rows_unreadable = true;
    assert_eq!(done_refusal(&f, PASS).unwrap().0, CANNOT_TELL);
}
