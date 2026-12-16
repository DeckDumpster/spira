use super::*;
use lifecycle::bead::{apply, BeadEvent, HoldKind};
use std::collections::BTreeMap;

const ITEM: &str = "sp-item";
const PASS: &str = "sp-pass";
const TIP: &str = "aaaa111122223333444455556666777788889999";
const NEXT: &str = "bbbb111122223333444455556666777788889999";
const ONE: &str = "https://github.com/user-attachments/assets/1";
const TWO: &str = "https://github.com/user-attachments/assets/2";
const NO_ROUTE: &str = "image 1 | the render fails | grant: a browser that starts";

struct Fake {
    bodies: BTreeMap<String, String>,
    rows: BTreeMap<String, LifecycleRow>,
    meta: BTreeMap<(String, String), String>,
    notes: Vec<(String, String)>,
    filed: Vec<String>,
    asks: Vec<(String, String, String)>,
    run: testkit::TempDir,
    unreadable: bool,
    rows_unreadable: bool,
    gone: Option<&'static str>,
    forge: fn(&[&str]) -> Result<String, String>,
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
            gone: None,
            forge,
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
    fn ask_concierge(&mut self, item: &str, subject: &str, body: &str) -> Result<(), String> {
        self.asks.push((item.into(), subject.into(), body.into()));
        Ok(())
    }
    fn fetch(&mut self, url: &str, to: &Path) -> Result<(), String> {
        if self.gone == Some(url) {
            return Err("curl: (22) error: 404\nNot Found".into());
        }
        std::fs::write(to, png(780, Some(5669))).map_err(|e| e.to_string())
    }
    fn run_dir(&self) -> Result<PathBuf, String> {
        Ok(self.run.path().to_path_buf())
    }
    fn body(&self, id: &str) -> Result<String, String> {
        Ok(self.bodies[id].clone())
    }
    fn git(&mut self, _: &str, args: &[&str]) -> Result<String, String> {
        (self.forge)(args)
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
        "image 1 | the empty state is reached by a drag | grant: a drag render step",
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
    f.say(&["cannot-check"], NO_ROUTE).unwrap();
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
            "steward render demo spira/{ITEM}@{TIP} <url-path> --width <css-px> --image {} [<step>]...\n",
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
    for said in [
        "A state reached by clicking, hovering, scrolling or typing on the page is rendered with steps.",
        "`--click '<locator>'`, `--hover '<locator>'`, `--scroll '<locator>'` and `--type '<locator>' '<text>'`",
        "A step that fails is tried again with another locator for the same element before anything else is recorded.",
        "a state reached only by a gesture the render steps cannot perform (a drag, a file chosen, a timed change)",
    ] {
        at(said);
    }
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
    f.say(&["cannot-check"], NO_ROUTE).unwrap();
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

const RASTER: &str = "grant: the image in a raster format whose size can be read";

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
    let said = describe(&file, "steward render").0;
    assert!(
        said.contains("image-1.webp") && said.contains("Pixel width: 780"),
        "{said}"
    );
    std::fs::write(&file, b"<?xml version=\"1.0\"?><svg width=\"9\"/>").unwrap();
    let said = describe(&file, "steward render").0;
    assert!(
        said.contains("cannot-check") && said.contains(RASTER),
        "{said}"
    );
}

#[test_id(t3lhrcj)]
#[test]
fn an_image_of_no_readable_size_is_cannot_check_and_gets_no_render_command() {
    let dir = testkit::TempDir::new("issue-match-unsized");
    let file = dir.join("image-1");
    std::fs::write(&file, b"\xFF\xD8torn").unwrap();
    let said = describe(&file, "steward render").0;
    assert!(said.contains("record `cannot-check`"), "{said}");
    assert!(said.contains(RASTER), "{said}");
    assert!(!said.contains("Render:"), "{said}");
}

#[test_id(t8t52wm)]
#[test]
fn a_pass_whose_row_cannot_be_read_may_not_finish() {
    let mut f = Fake::submitted(&[ONE]);
    f.rows_unreadable = true;
    assert_eq!(done_refusal(&f, PASS).unwrap().0, CANNOT_TELL);
}

const BUILT: &str = "a-390x325.780x650";
const SHA: &str = "c0ffee0000000000000000000000000000000000";
const GAPS: &str = "# Gaps\n\n| 9 | the badge | the mock invents a count, the product has none |\n";
const SAID: &str = "The mock shows a stand-in image for the crop";
const PAGE: &str = "https://github.com/o/r/blob/design/system/docs/design/system/components.html";

/// The checkout of `o/r`, whose forge holds the branch `design/system`.
fn forge(args: &[&str]) -> Result<String, String> {
    let dir = "docs/design/system";
    match args {
        ["remote", "-v"] => Ok("origin\thttps://github.com/o/r.git (fetch)".into()),
        ["fetch", "--quiet", "origin"] => Ok(String::new()),
        ["rev-parse", "--verify", "--quiet", "refs/remotes/origin/design/system^{commit}"] => {
            Ok(SHA.into())
        }
        ["cat-file", "-e", object]
            if *object == format!("{SHA}:{dir}/components.html") =>
        {
            Ok(String::new())
        }
        ["cat-file", "blob", object] if *object == format!("{SHA}:{dir}/gaps.md") => {
            Ok(GAPS.into())
        }
        ["ls-tree", "-z", SHA, "--", _] => Ok(format!(
            "100644 blob 1\t{dir}/components.html\0100644 blob 2\t{dir}/components.js\0040000 tree 3\t{dir}/data\0100644 blob 4\t{dir}/gaps.md\0100644 blob 5\t{dir}/lost.md\0"
        )),
        _ => Err(format!("git {args:?} failed")),
    }
}

impl Fake {
    /// An item of one image, whose issue also says `more`.
    fn linking(more: &str) -> Fake {
        let mut f = Fake::submitted(&[ONE]);
        f.bodies.insert(
            ITEM.into(),
            format!("The page.\n![shot]({ONE})\n\n{more}\n"),
        );
        f
    }

    /// A source render of `url` against image `k`, as `steward render --source` keeps it.
    fn source_render(&self, url: &str, k: usize) -> String {
        self.source_render_at(url, k, "390x325.780x650")
    }

    fn source_render_at(&self, url: &str, k: usize, shape: &str) -> String {
        let dir = self
            .run
            .join(format!("shots/source.{ITEM}.p-{shape}.image-{k}/{TIP}"));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join(format!("p-{k}.png"));
        std::fs::write(&file, b"png").unwrap();
        let record = Record {
            url: url.into(),
            commit: SHA.into(),
            image: self
                .run
                .join(format!("issue-match/{ITEM}/image-{k}.png"))
                .display()
                .to_string(),
            steps: Vec::new(),
        };
        std::fs::write(format!("{}.source", file.display()), record.text()).unwrap();
        file.display().to_string()
    }

    /// A linking item after its pass has read `show`.
    fn shown() -> Fake {
        let mut f = Fake::linking(&format!("[source]({PAGE})"));
        f.say(&["show"], "").unwrap();
        f
    }
}

#[test_id(t7q9csx)]
#[test]
fn show_lists_each_linked_source_page_with_the_command_that_renders_it() {
    let folder = "https://github.com/o/r/tree/design/system/docs/design/system";
    for link in [PAGE, folder] {
        let mut f = Fake::linking(&format!("[source]({link})"));
        let out = f.say(&["show"], "").unwrap();
        let image = f.run.join(format!("issue-match/{ITEM}/image-1.png"));
        let command = format!(
            "steward render demo spira/{ITEM}@{TIP} --source {PAGE} --width <css-px> --image {} [<step>]...\n",
            image.display()
        );
        assert!(out.contains("## Linked source pages"), "{out}");
        assert!(out.contains(&format!("### {PAGE}\n")), "{out}");
        assert!(out.contains(&command), "{out}");
        assert!(!out.contains("components.js"), "{out}");
        assert!(
            out.contains("adding the query to its `--source` URL"),
            "{out}"
        );
    }
}

#[test_id(tjcejt1)]
#[test]
fn an_attached_page_is_downloaded_and_rendered_from_the_download() {
    let attached = "https://github.com/user-attachments/files/9/mock.html";
    let mut f = Fake::linking(attached);
    let out = f.say(&["show"], "").unwrap();
    let held = f.run.join(format!("issue-match/{ITEM}/source-1.html"));
    assert!(held.is_file(), "{out}");
    assert!(
        out.contains(&format!(
            "--source {attached} --file {} --width",
            held.display()
        )),
        "{out}"
    );
}

#[test_id(tx3iszq)]
#[test]
fn an_issue_that_links_no_html_page_is_shown_as_an_image_alone_is() {
    let said = |more: &str| {
        let mut f = Fake::linking(more);
        let run = f.run.path().display().to_string();
        let out = f.say(&["show"], "").unwrap();
        out.replace(&run, "RUN").replace(more, "MORE")
    };
    let plain = said("Words.");
    assert!(!plain.contains("Linked source") && !plain.contains("--source"));
    for more in [
        "[jsx](https://github.com/o/r/blob/main/cube.jsx)",
        "[data](https://github.com/o/r/blob/main/cube.json)",
    ] {
        assert_eq!(said(more), plain, "{more}");
    }
}

#[test_id(t31ilr1)]
#[test]
fn a_source_page_that_cannot_be_fetched_is_named_with_its_error_as_cannot_check() {
    let gone = "https://github.com/o/r/blob/gone/page.html";
    let mut f = Fake::linking(gone);
    let out = f.say(&["show"], "").unwrap();
    assert!(
        out.contains(gone) && out.contains("holds no branch") && out.contains("`cannot-check`"),
        "{out}"
    );
    let grant = out
        .lines()
        .find(|l| l.contains("grant: access to "))
        .expect(&out);
    assert!(
        grant.contains(&format!("grant: access to {gone}")) && grant.contains("holds no branch"),
        "{grant}"
    );
    let a = f.render(TIP, BUILT);
    f.say(
        &["none"],
        &format!("image 1 | {a} | no-source: another screen"),
    )
    .unwrap();
    let note = &f.notes.last().unwrap().1;
    assert!(
        note.contains("could not be fetched") && note.contains(gone),
        "{note}"
    );
}

#[test_id(tgece7k)]
#[test]
fn the_shipped_rune_admits_the_source_render_command_show_prints() {
    let mut f = Fake::linking(PAGE);
    let out = f.say(&["show"], "").unwrap();
    let command = out
        .lines()
        .find_map(|l| l.strip_prefix("Against image 1: "))
        .and_then(|l| l.strip_suffix(" [<step>]..."))
        .expect(&out)
        .replace("<css-px>", "390")
        + " --click 'text=See Create >> nth=1' --type 'input[name=\"q\"]' 'bolt'";
    let rune =
        std::fs::read_to_string(testkit::manifest_dir().join("../spira/runes/issue-match.rune"))
            .unwrap();
    let tools: Vec<String> = rune
        .lines()
        .find_map(|l| l.strip_prefix("RUNE_TOOLS=\""))
        .unwrap()
        .trim_end_matches('"')
        .split(',')
        .map(str::to_string)
        .collect();
    assert!(testkit::bash_allows(&tools, &command), "{command}");
}

#[test_id(t1idznd)]
#[test]
fn what_both_renders_share_against_the_image_is_listed_as_the_hosts_and_the_tip_lands() {
    let mut f = Fake::shown();
    let (a, s) = (f.render(TIP, BUILT), f.source_render(PAGE, 1));
    f.say(
        &["none"],
        &format!(
            "image 1 | {a} | host-drawn {s}: the view-switch icons are another symbol face\n\
             image 1 | {a} | host-drawn {s}: the select's arrow is another browser's"
        ),
    )
    .unwrap();
    assert!(!f.held());
    let note = &f.notes.last().unwrap().1;
    let (_, host) = note.split_once(HOST_HEADING).expect(note);
    assert!(
        host.contains("view-switch icons") && host.contains("select's arrow"),
        "{note}"
    );
}

#[test_id(t3xodog)]
#[test]
fn a_counted_row_returns_the_item_and_is_listed_apart_from_the_hosts() {
    let mut f = Fake::shown();
    let (a, s) = (f.render(TIP, BUILT), f.source_render(PAGE, 1));
    f.say(
        &["differences", "1"],
        &format!(
            "image 1 | {a} | the button is blue\n\
             image 1 | {a} | host-drawn {s}: another arrow"
        ),
    )
    .unwrap();
    assert_eq!(f.rows[ITEM].state, BeadState::Rework);
    let note = &f.notes.last().unwrap().1;
    let (counted, host) = note.split_once(HOST_HEADING).expect(note);
    assert!(
        counted.contains(": 1 difference(s)") && counted.contains("is blue"),
        "{note}"
    );
    assert!(
        host.contains("another arrow") && !host.contains("is blue"),
        "{note}"
    );
}

#[test_id(tf19np4)]
#[test]
fn nothing_is_set_aside_without_a_source_render_of_that_image() {
    let mut f = Fake::shown();
    let a = f.render(TIP, BUILT);
    let other_image = f.source_render(PAGE, 2);
    let unlinked = f.source_render("https://github.com/o/r/blob/main/x.html", 1);
    for given in ["", a.as_str(), other_image.as_str(), unlinked.as_str()] {
        let (code, why) = f
            .say(
                &["none"],
                &format!("image 1 | {a} | host-drawn {given}: an arrow"),
            )
            .unwrap_err();
        assert!(code == REFUSED && why.contains("source render"), "{why}");
    }
    assert!(f.held() && f.notes.is_empty());
}

#[test_id(try8srf)]
#[test]
fn a_source_render_is_never_a_render_of_the_tip() {
    let mut f = Fake::shown();
    let s = f.source_render(PAGE, 1);
    let (code, why) = f
        .say(&["none"], &format!("image 1 | {s} | source-render {s}"))
        .unwrap_err();
    assert!(code == REFUSED && why.contains("is not a render"), "{why}");
    assert!(f.held());
}

#[test_id(t9tc3oe)]
#[test]
fn a_linked_source_takes_each_images_source_render_or_why_no_page_shows_it() {
    let mut f = Fake::shown();
    let a = f.render(TIP, BUILT);
    for (verdict, row) in [
        (&["none"][..], format!("image 1 | {a}")),
        (&["differences", "1"][..], format!("image 1 | {a} | blue")),
    ] {
        let (code, why) = f.say(verdict, &row).unwrap_err();
        assert!(code == REFUSED && why.contains("no-source"), "{why}");
    }
    assert!(f.held() && f.rows[ITEM].state == BeadState::Submitted);
    f.say(
        &["none"],
        &format!("image 1 | {a} | no-source: it is a print sheet"),
    )
    .unwrap();
    assert!(!f.held());
    assert!(f.notes.last().unwrap().1.contains("print sheet"));
}

#[test_id(tzfbcm8)]
#[test]
fn a_verdict_on_linked_source_waits_for_show() {
    let mut f = Fake::linking(PAGE);
    let a = f.render(TIP, BUILT);
    let (code, why) = f
        .say(&["none"], &format!("image 1 | {a} | no-source: none"))
        .unwrap_err();
    assert!(code == REFUSED && why.contains("show"), "{why}");
}

#[test_id(tau5rhn)]
#[test]
fn a_source_render_of_another_viewport_than_the_tips_sets_nothing_aside() {
    let mut f = Fake::shown();
    let a = f.render(TIP, BUILT);
    for shape in ["780x650.780x650", "390x325.1170x975"] {
        let s = f.source_render_at(PAGE, 1, shape);
        let (code, why) = f
            .say(
                &["none"],
                &format!("image 1 | {a} | host-drawn {s}: an arrow"),
            )
            .unwrap_err();
        assert!(code == REFUSED && why.contains("viewport"), "{why}");
    }
    assert!(f.held());
}

#[test_id(tz0bwvd)]
#[test]
fn the_source_renders_record_is_kept_beside_the_tips_render_and_its_commit_noted() {
    let mut f = Fake::shown();
    let (a, s) = (f.render(TIP, BUILT), f.source_render(PAGE, 1));
    f.say(&["none"], &format!("image 1 | {a} | source-render {s}"))
        .unwrap();
    let kept = f
        .run
        .join(format!("issue-match/{ITEM}/{TIP}/source-1-p-1.png.source"));
    let record = std::fs::read_to_string(kept).unwrap();
    assert!(record.contains(PAGE) && record.contains(SHA), "{record}");
    assert!(f.notes.last().unwrap().1.contains(SHA));
}

#[test_id(t5gcr24)]
#[test]
fn renders_taken_with_steps_record_none_and_the_tip_lands() {
    let mut f = Fake::shown();
    let a = f.render(TIP, "cubes_1-s1f-390x325.780x650");
    let url = format!("{PAGE}?embed");
    let s = f.source_render(&url, 1);
    let record = std::fs::read_to_string(format!("{s}.source")).unwrap();
    std::fs::write(
        format!("{s}.source"),
        format!("{record}step: click text=See Create\n"),
    )
    .unwrap();
    f.say(&["none"], &format!("image 1 | {a} | source-render {s}"))
        .unwrap();
    assert!(!f.held());
    let kept = f
        .run
        .join(format!("issue-match/{ITEM}/{TIP}/source-1-p-1.png.source"));
    let kept = std::fs::read_to_string(kept).unwrap();
    assert!(
        kept.contains(&url) && kept.contains("step: click text=See Create"),
        "{kept}"
    );
}

/// What the issue says away from every image.
const AWAY: &str = "The mock shows a stand-in image for the crop until the URL exists.";

impl Fake {
    /// A linking item whose issue says [`AWAY`], after its pass has read `show`.
    fn shown_saying() -> Fake {
        let mut f = Fake::linking(&format!("{AWAY}\n\n[source]({PAGE})"));
        f.say(&["show"], "").unwrap();
        f
    }
}

#[test_id(tl0cwfs)]
#[test]
fn show_prints_the_whole_text_of_the_issue_and_the_files_beside_its_linked_source() {
    let mut f = Fake::linking(&format!("{AWAY}\n\n[source]({PAGE})"));
    let out = f.say(&["show"], "").unwrap();
    assert!(out.contains("## The issue's text\n"), "{out}");
    assert!(out.contains(AWAY), "{out}");
    let base = "https://github.com/o/r/blob/design/system/docs/design/system";
    assert!(
        out.contains(&format!("### {base}/gaps.md\n{GAPS}")),
        "{out}"
    );
    let lost = format!("### {base}/lost.md\nCould not be read: ");
    assert!(out.contains(&lost), "{out}");
}

#[test_id(tqtwqoq)]
#[test]
fn what_the_issue_or_a_stand_in_file_says_is_only_in_the_mock_is_listed_apart_and_not_counted() {
    for quote in [SAID, "the mock invents a count, the product has none"] {
        for verdict in [&["none"][..], &["differences", "0"][..]] {
            let mut f = Fake::shown_saying();
            let (a, s) = (f.render(TIP, BUILT), f.source_render(PAGE, 1));
            let rows = format!(
                "image 1 | {a} | source-render {s}\n\
                 image 1 | {a} | mock-only \"{quote}\": at 390x325: the badge is absent"
            );
            f.say(verdict, &rows).unwrap();
            assert!(!f.held(), "{verdict:?}");
            let note = &f.notes.last().unwrap().1;
            let (_, listed) = note.split_once(MOCK_HEADING).expect(note);
            assert!(
                listed.contains(&format!("\"{quote}\": at 390x325: the badge is absent")),
                "{note}"
            );
        }
    }
}

#[test_id(tvt9km2)]
#[test]
fn a_counted_row_returns_the_item_beside_a_mock_only_row_it_does_not_count() {
    let mut f = Fake::submitted(&[ONE]);
    f.bodies
        .insert(ITEM.into(), format!("![shot]({ONE})\n\n{AWAY}\n"));
    let a = f.render(TIP, BUILT);
    f.say(
        &["differences", "1"],
        &format!(
            "image 1 | {a} | the button is blue\n\
             image 1 | {a} | mock-only \"{SAID}\": at 390x325: the badge is absent"
        ),
    )
    .unwrap();
    assert_eq!(f.rows[ITEM].state, BeadState::Rework);
    let note = &f.notes.last().unwrap().1;
    let (counted, listed) = note.split_once(MOCK_HEADING).expect(note);
    assert!(
        counted.contains(": 1 difference(s)") && counted.contains("is blue"),
        "{note}"
    );
    assert!(
        listed.contains("badge is absent") && !listed.contains("is blue"),
        "{note}"
    );
}

#[test_id(tcsvb32)]
#[test]
fn a_mock_only_row_is_refused_unless_it_quotes_printed_words_and_says_what_differs() {
    let mut f = Fake::shown_saying();
    let (a, s) = (f.render(TIP, BUILT), f.source_render(PAGE, 1));
    for (mark, said) in [
        (
            "mock-only \"the crop is never built\": at 390x325: x",
            "word for word",
        ),
        (
            "mock-only \"ock shows a stand-in\": at 390x325: x",
            "word for word",
        ),
        (
            "mock-only \"The mock shows a stand-i\": at 390x325: x",
            "word for word",
        ),
        ("mock-only \"\": at 390x325: x", "quotes no words"),
        ("mock-only \"  \": at 390x325: x", "quotes no words"),
        (
            &*format!("mock-only \"{SAID}\": at 390x325: "),
            "a `mock-only` row is",
        ),
        (
            &*format!("mock-only {SAID}: at 390x325: x"),
            "a `mock-only` row is",
        ),
    ] {
        let rows = format!("image 1 | {a} | source-render {s}\nimage 1 | {a} | {mark}");
        let (code, why) = f.say(&["none"], &rows).unwrap_err();
        assert!(code == REFUSED && why.contains(said), "{mark}: {why}");
    }
    assert!(f.held() && f.notes.is_empty());
}

#[test_id(tts03fi)]
#[test]
fn a_mock_only_row_stands_in_for_neither_a_render_row_nor_a_source_row() {
    let mark = format!("mock-only \"{SAID}\": at 390x325: x");
    let mut f = Fake::shown_saying();
    let a = f.render(TIP, BUILT);
    let (code, why) = f
        .say(&["none"], &format!("image 1 | {a} | {mark}"))
        .unwrap_err();
    assert!(
        code == REFUSED && why.contains("no render is given"),
        "{why}"
    );
    let (_, why) = f
        .say(&["none"], &format!("image 1 | {a}\nimage 1 | {a} | {mark}"))
        .unwrap_err();
    assert!(why.contains("no-source"), "{why}");
    assert!(f.held());
}

/// The forge after the stand-in files have left the folder.
fn forge_without_stand_ins(args: &[&str]) -> Result<String, String> {
    match args {
        ["ls-tree", ..] => Ok(String::new()),
        _ => forge(args),
    }
}

/// A forge that holds the linked page and will not list its folder.
fn forge_that_will_not_list(args: &[&str]) -> Result<String, String> {
    match args {
        ["ls-tree", ..] => Err("the tree is unreadable".into()),
        _ => forge(args),
    }
}

#[test_id(tb94343)]
#[test]
fn a_quote_matches_however_the_issues_lines_wrap() {
    let mut f = Fake::linking("The count here\nis invented by the mock.");
    let a = f.render(TIP, BUILT);
    f.say(
        &["none"],
        &format!(
            "image 1 | {a}\nimage 1 | {a} | mock-only \"count here is invented\": at 390x325: x"
        ),
    )
    .unwrap();
    assert!(!f.held());
}

#[test_id(tmypdv4)]
#[test]
fn only_what_the_last_show_printed_can_be_quoted() {
    let mut f = Fake::shown();
    f.forge = forge_without_stand_ins;
    f.say(&["show"], "").unwrap();
    let (a, s) = (f.render(TIP, BUILT), f.source_render(PAGE, 1));
    let rows = format!(
        "image 1 | {a} | source-render {s}\n\
         image 1 | {a} | mock-only \"the mock invents a count\": at 390x325: x"
    );
    let (code, why) = f.say(&["none"], &rows).unwrap_err();
    assert!(code == REFUSED && why.contains("word for word"), "{why}");
}

#[test_id(tnb5gej)]
#[test]
fn a_folder_that_cannot_be_listed_is_named_and_its_linked_page_still_listed() {
    let mut f = Fake::linking(PAGE);
    f.forge = forge_that_will_not_list;
    let out = f.say(&["show"], "").unwrap();
    assert!(
        out.contains(&format!("### {PAGE}\nAgainst image 1: ")),
        "{out}"
    );
    assert!(
        out.contains("could not be listed: the tree is unreadable"),
        "{out}"
    );
}

/// Image 1's state has no way in.
const NO_PATH: &str = "image 1 | the empty basket | no-path: a URL or control that empties it";

#[test_id(to3lcgp)]
#[test]
fn a_state_the_built_page_cannot_reach_returns_the_item_naming_it_and_asks_nobody() {
    let mut f = Fake::submitted(&[ONE]);
    f.say(&["unreachable"], NO_PATH).unwrap();
    let row = &f.rows[ITEM];
    assert_eq!(row.state, BeadState::Rework);
    assert_eq!(row.reason.as_deref(), Some("issue-match-unreachable"));
    assert_eq!(row.ejected_red_tip.as_deref(), Some(TIP));
    let note = &f.notes.last().unwrap().1;
    assert!(
        note.starts_with(&format!(
            "Issue match at {TIP}: 1 image(s) the built page gives no way to check."
        )),
        "{note}"
    );
    assert!(
        note.contains(&format!(
            "{ONE} | the empty basket | no-path: a URL or control that empties it"
        )),
        "{note}"
    );
    assert!(f.asks.is_empty(), "{:?}", f.asks);
    assert_eq!(
        f.metadata(ITEM, VERDICT_KEY).unwrap(),
        Some(format!("unreachable {TIP}"))
    );
    assert_eq!(done_refusal(&f, PASS), None);
}

#[test_id(ts1tgle)]
#[test]
fn a_state_without_its_content_returns_the_item_from_each_state_and_moves_no_landed_one() {
    let rows = format!("{TWO} | the filled basket | no-content: the basket's lines");
    for (state, after) in [
        (BeadState::Certified, BeadState::Rework),
        (BeadState::InDelivery, BeadState::Rework),
        (BeadState::Landed, BeadState::Landed),
    ] {
        let mut f = Fake::submitted(&[ONE, TWO]);
        f.rows.get_mut(ITEM).unwrap().state = state;
        f.say(&["unreachable"], &rows).unwrap();
        assert_eq!(f.rows[ITEM].state, after, "{state:?}");
        let note = &f.notes.last().unwrap().1;
        assert!(note.contains(&rows), "{note}");
        assert!(f.asks.is_empty(), "{:?}", f.asks);
        assert_eq!(done_refusal(&f, PASS), None, "{state:?}");
    }
}

#[test_id(tw9h4fq)]
#[test]
fn an_unreachable_row_that_does_not_say_which_image_state_and_gap_records_nothing() {
    let mut f = Fake::submitted(&[ONE]);
    for (row, said) in [
        (
            "image 2 | a state | no-path: x",
            "not one of the item's images",
        ),
        ("image 1 | | no-path: x", "lacks the state"),
        ("image 1 | no-content: x", "lacks the state"),
        (
            "image 1 | a state",
            "lacks a `no-path:` or `no-content:` cell",
        ),
        (
            "image 1 | a state | it is gone",
            "lacks a `no-path:` or `no-content:` cell",
        ),
        (
            "image 1 | a state | no-path: ",
            "lacks a `no-path:` or `no-content:` cell",
        ),
        ("", "no rows"),
    ] {
        // A good row beside a bad one is not recorded either.
        let rows = match row {
            "" => String::new(),
            row => format!("{NO_PATH}\n{row}"),
        };
        let (code, why) = f.say(&["unreachable"], &rows).unwrap_err();
        assert!(code == REFUSED && why.contains(said), "{row}: {why}");
    }
    assert_eq!(f.rows[ITEM].state, BeadState::Submitted);
    assert!(f.notes.is_empty() && f.asks.is_empty());
    assert_eq!(f.metadata(ITEM, VERDICT_KEY).unwrap(), None);
}

#[test_id(t15oeth)]
#[test]
fn every_cannot_check_row_and_its_grant_reach_the_item_and_the_concierge() {
    let rows = [
        format!("{ONE} | could not be fetched: 404 | grant: access to {ONE}"),
        "image 2 | an SVG | grant: the image as a PNG".into(),
        format!("{PAGE} | the page could not be fetched | grant: access to {PAGE}"),
        "image 1 | the render failed: a | b | grant: a browser that starts".into(),
        "image 2 | reached only by a drag | grant: a drag render step".into(),
    ];
    let mut f = Fake::submitted(&[ONE, TWO]);
    f.say(&["cannot-check"], &rows.join("\n")).unwrap();
    let note = &f.notes.last().unwrap().1;
    let [(_, _, ask)] = f.asks.as_slice() else {
        panic!("{:?}", f.asks)
    };
    for row in &rows {
        assert!(note.contains(&format!("\n- {row}")), "{note}");
        assert!(ask.contains(&format!("\n- {row}")), "{ask}");
    }
    assert!(ask.contains("file --again --actor concierge"), "{ask}");
    assert!(f.held() && f.rows[ITEM].state == BeadState::Submitted);
}

#[test_id(t5ou64s)]
#[test]
fn a_cannot_check_row_that_names_nothing_to_grant_records_nothing() {
    let mut f = Fake::submitted(&[ONE]);
    for bad in [
        "image 1: no path reaches the empty state",
        "image 1 | the render failed",
        "image 1 | the render failed | a browser",
        "image 1 | the render failed | grant:",
        "image 1 | the render failed | grant:   ",
    ] {
        let rows = format!("{NO_ROUTE}\n{bad}");
        let (code, why) = f.say(&["cannot-check"], &rows).unwrap_err();
        assert!(
            code == REFUSED && why.contains("every row names what to grant"),
            "{bad}: {why}"
        );
    }
    for (bad, said) in [
        ("", "no rows"),
        (" | why | grant: x", "lacks the image or source page"),
        ("image 1 | | grant: x", "lacks why"),
        ("image 1 | grant: x", "lacks why"),
    ] {
        let (code, why) = f.say(&["cannot-check"], bad).unwrap_err();
        assert!(code == REFUSED && why.contains(said), "{bad}: {why}");
    }
    assert!(f.notes.is_empty() && f.asks.is_empty());
    assert_eq!(f.metadata(ITEM, VERDICT_KEY).unwrap(), None);
}

#[test_id(t2b63ii)]
#[test]
fn the_rune_and_show_say_when_a_state_is_unreachable_and_when_it_cannot_be_checked() {
    let mut f = Fake::submitted(&[ONE]);
    let shown = f.say(&["show"], "").unwrap();
    let rune =
        std::fs::read_to_string(testkit::manifest_dir().join("../spira/runes/issue-match.md"))
            .unwrap();
    for text in [&shown, &rune] {
        let text = words(text);
        for said in [
            "Where both apply, record `unreachable`",
            "`unreachable`: only when you have read the tip's repository and its rendered page",
            "no URL and no element that any render step reaches the state through",
            "renders without the content the state needs",
            "`cannot-check`: an image that cannot be read, a linked source page that cannot be fetched or rendered, a render that fails after other locators were tried",
            "a state reached only by a gesture the render steps cannot perform",
        ] {
            assert!(text.contains(said), "{said}: {text}");
        }
    }
    assert!(rune.contains("work issue-match unreachable"), "{rune}");
}

#[test_id(t71lxl7)]
#[test]
fn an_image_that_cannot_be_fetched_is_shown_as_a_row_granting_access_to_it() {
    let mut f = Fake::submitted(&[ONE]);
    f.gone = Some(ONE);
    let out = f.say(&["show"], "").unwrap();
    let row = format!(
        "`image 1 | could not be fetched | grant: access to {ONE}; the fetch said: curl: (22) error: 404 Not Found`"
    );
    assert!(out.contains(&row), "{out}");
}
