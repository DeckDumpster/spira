use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Instant;

use spira_config::change_pass::LOOK_FILE;
use steward::look::{look, Outcome};
use testenv::runtime::{ContainerRuntime, ExecOutcome, ExecRequest, RunRequest};
use testkit::{git, TempDir};

const REPO: &str = "deck";
const BRIEF: &str = "## Surfaces\n- Cube: at `/cubes` and `/cubes/1`, served by `web/cube.html`\n- Decks: at `/decks` and `/cubes`, served by `web/decks.html`\n";
const DECL: &str = "image = \"img\"\n[tier.t]\nargv = [\"true\"]\n[shots]\nargv = [\"true\"]\nwidths = [411, 1111]\n";

fn var<'a>(req: &'a RunRequest, key: &str) -> &'a str {
    &req.env.iter().find(|(k, _)| k == key).unwrap().1
}

/// A one-bit grey PNG of `width` by `height`, its pixel rows in stored deflate blocks.
fn png(width: u32, height: u32) -> Vec<u8> {
    let raw = vec![0u8; (1 + width.div_ceil(8) as usize) * height as usize];
    let (mut a, mut b) = (1u32, 0u32);
    for byte in &raw {
        a = (a + u32::from(*byte)) % 65521;
        b = (b + a) % 65521;
    }
    let mut data = vec![0x78, 0x01];
    let mut blocks = raw.chunks(0xFFFF).peekable();
    while let Some(block) = blocks.next() {
        let len = block.len() as u16;
        data.push(u8::from(blocks.peek().is_none()));
        data.extend(len.to_le_bytes());
        data.extend((!len).to_le_bytes());
        data.extend(block);
    }
    data.extend(((b << 16) | a).to_be_bytes());
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut head = [width.to_be_bytes(), height.to_be_bytes()].concat();
    head.extend([1, 0, 0, 0, 0]);
    for (kind, data) in [(b"IHDR", head), (b"IDAT", data), (b"IEND", Vec::new())] {
        out.extend((data.len() as u32).to_be_bytes());
        let body = [&kind[..], &data].concat();
        let crc = !body.iter().fold(!0u32, |mut c, byte| {
            c ^= u32::from(*byte);
            for _ in 0..8 {
                c = (c >> 1) ^ (0xEDB8_8320 & (c & 1).wrapping_neg());
            }
            c
        });
        out.extend(body);
        out.extend(crc.to_be_bytes());
    }
    out
}

/// Writes a PNG for every page and width it is asked for, and keeps what it was asked.
#[derive(Default)]
struct Camera {
    asked: Mutex<Vec<(Vec<String>, String)>>,
    /// The size of the PNGs it writes; a pixel where no test says.
    size: Mutex<Option<(u32, u32)>>,
    /// The `SHOTS_SCALE` and `SHOTS_SIZE` of each capture that names them.
    fitted: Mutex<Vec<(String, String)>>,
}

impl ContainerRuntime for Camera {
    fn run_once(&self, req: &RunRequest) -> ExecOutcome {
        let pairs: Vec<(&str, &str)> = var(req, "SHOTS_PAGES")
            .split(' ')
            .map(|p| p.split_once('=').unwrap())
            .collect();
        let widths = var(req, "SHOTS_WIDTHS");
        let (width, height) = self.size.lock().unwrap().unwrap_or((1, 1));
        if req.env.iter().any(|(k, _)| k == "SHOTS_SCALE") {
            let fitted = (var(req, "SHOTS_SCALE"), var(req, "SHOTS_SIZE"));
            self.fitted
                .lock()
                .unwrap()
                .push((fitted.0.into(), fitted.1.into()));
        }
        for (slug, _) in &pairs {
            for w in widths.split(',') {
                let file = req.mounts[0].0.join(format!("{slug}-{w}.png"));
                std::fs::write(file, png(width, height)).unwrap();
            }
        }
        let pages = pairs.iter().map(|(_, p)| p.to_string()).collect();
        self.asked.lock().unwrap().push((pages, widths.to_string()));
        ExecOutcome::default()
    }
    fn exec(&self, _: &ExecRequest) -> ExecOutcome {
        unreachable!()
    }
    fn inspect(&self, _: &str, _: &str) -> Option<String> {
        unreachable!()
    }
    fn exists(&self, _: &str) -> bool {
        unreachable!()
    }
    fn names_with_prefix(&self, _: &str) -> Vec<String> {
        unreachable!()
    }
    fn purge(&self, _: &str) {}
    fn rename(&self, _: &str, _: &str) -> bool {
        unreachable!()
    }
    fn testenv_detached(&self, _: &[String]) {
        unreachable!()
    }
    fn testenv(&self, _: &[String], _: Option<Instant>) -> ExecOutcome {
        unreachable!()
    }
    fn copy_out(&self, _: &str, _: &str, _: &Path, _: Option<Instant>) -> Result<(), String> {
        unreachable!()
    }
}

struct Product {
    repo: TempDir,
    run: TempDir,
    sha: String,
    camera: Camera,
}

impl Product {
    fn new() -> Product {
        let repo = TempDir::new("look-repo");
        std::fs::create_dir_all(repo.path().join(".spira")).unwrap();
        std::fs::write(repo.path().join(".spira/product.md"), BRIEF).unwrap();
        std::fs::write(repo.path().join(".spira/testenv.toml"), DECL).unwrap();
        git(repo.path(), &["init", "-q", "-b", "main"]);
        git(repo.path(), &["add", "-A"]);
        git(repo.path(), &["commit", "-q", "-m", "brief"]);
        let sha = git(repo.path(), &["rev-parse", "HEAD"]);
        git(
            repo.path(),
            &["update-ref", "refs/remotes/origin/main", &sha],
        );
        git(repo.path(), &["branch", "topic"]);
        git(repo.path(), &["branch", "spira/sp-x"]);
        Product {
            repo,
            run: TempDir::new("look-run"),
            sha,
            camera: Camera::default(),
        }
    }

    fn look(&self, reference: &str, args: &[&str]) -> Outcome {
        let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        look(
            REPO,
            self.repo.path(),
            self.run.path(),
            reference,
            &args,
            &self.camera,
            self.run.path(),
        )
    }

    fn asked(&self) -> Vec<(Vec<String>, String)> {
        std::mem::take(&mut *self.camera.asked.lock().unwrap())
    }

    fn shots(&self, key: &str) -> PathBuf {
        self.run.path().join("shots").join(key).join(&self.sha)
    }

    fn kept(&self) -> Vec<String> {
        std::fs::read_dir(self.run.path().join("shots"))
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect()
    }
}

#[test_id(tyug57y)]
#[test]
fn every_route_of_the_named_screens_is_captured_once_in_the_order_listed() {
    let p = Product::new();
    let out = p.look("spira/sp-x", &["Cube", "Decks"]);
    assert_eq!(out.code, 0, "{}", out.text);
    let asked = p.asked();
    assert_eq!(asked[0].0, ["/cubes", "/cubes/1", "/decks"]); // not a path: page URLs
    for f in ["cubes_1-411.png", "cubes_1-1111.png"] {
        assert!(p.shots("sp-x").join(f).is_file(), "{f}");
    }
    let looked = std::fs::read_to_string(p.shots("sp-x").join(LOOK_FILE)).unwrap();
    assert_eq!(looked, "Cube\nDecks");
}

#[test_id(tovfb4i)]
#[test]
fn a_ref_or_commit_that_is_no_items_branch_is_captured_and_stands_under_no_item() {
    let p = Product::new();
    for reference in ["origin/main", "topic", p.sha.as_str()] {
        let out = p.look(reference, &["Cube"]);
        assert_eq!(out.code, 0, "{reference}: {}", out.text);
        let dir = p.shots("commit.deck");
        assert!(
            out.text.contains(&dir.display().to_string()),
            "{}",
            out.text
        );
        assert!(dir.join("cubes_1-411.png").is_file(), "{reference}");
        assert!(!dir.join(LOOK_FILE).exists(), "{reference}");
        assert_eq!(p.kept(), ["commit.deck"], "{reference}");
    }
    let out = p.look("origin/gone", &["Cube"]);
    assert_eq!(out.code, 2, "{}", out.text);
    assert_eq!(out.text, "steward look: cannot read the tip of origin/gone");
}

#[test_id(tpw5sjb)]
#[test]
fn the_widths_named_replace_the_declared_ones() {
    let p = Product::new();
    let out = p.look("spira/sp-x", &["Cube", "--widths", "1440,390"]);
    assert_eq!(out.code, 0, "{}", out.text);
    assert_eq!(p.asked()[0].1, "1440,390");
    for f in ["cubes_1-1440.png", "cubes_1-390.png"] {
        assert!(p.shots("sp-x").join(f).is_file(), "{f}");
    }
    assert!(!p.shots("sp-x").join("cubes_1-411.png").exists());

    let out = p.look("spira/sp-x", &["Cube"]);
    assert_eq!(out.code, 0, "{}", out.text);
    assert_eq!(p.asked()[0].1, "411,1111");
}

#[test_id(tv3iiu3)]
#[test]
fn a_malformed_width_list_is_refused_naming_the_form_and_captures_nothing() {
    let p = Product::new();
    for args in [
        &["Cube", "--widths"][..],
        &["Cube", "--widths", "wide"],
        &["Cube", "--widths", "0,390"],
        &["Cube", "--widths", "1440x900"],
    ] {
        let out = p.look("spira/sp-x", args);
        assert_eq!(out.code, 3, "{args:?}: {}", out.text);
        assert!(out.text.contains("--widths 390,1440"), "{}", out.text);
    }
    assert!(p.asked().is_empty());
}

#[test_id(tns7so7)]
#[test]
fn a_render_is_one_path_at_one_width_of_the_tip_filed_apart_from_screen_captures() {
    let p = Product::new();
    let page = "/cubes/1"; // not a path: a URL path
    let args: Vec<String> = [page, "--width", "390"].map(String::from).to_vec();
    let reference = format!("spira/sp-x@{}", p.sha);
    let render = |args: &[String]| {
        steward::look::render(
            p.repo.path(),
            p.run.path(),
            &reference,
            args,
            &p.camera,
            p.run.path(),
        )
    };
    let out = render(&args);
    assert_eq!(out.code, 0, "{}", out.text);
    let file = p.shots("match.sp-x.cubes_1-390").join("cubes_1-390.png");
    assert_eq!(out.text, file.display().to_string());
    assert!(file.is_file());
    assert_eq!(p.asked(), [(vec![page.to_string()], "390".to_string())]);
    for bad in [&["cubes"][..], &[page, "--width", "0"], &[page]] {
        let bad: Vec<String> = bad.iter().map(|a| a.to_string()).collect();
        assert_eq!(render(&bad).code, 3, "{bad:?}");
    }
    assert!(p.asked().is_empty());
}

/// `steward render` of `/cubes/1` at `--width 1440` against an image of `image`'s size, with the
/// camera writing a PNG of `taken`'s.
fn render_to_image(p: &Product, image: (u32, u32), taken: (u32, u32)) -> Outcome {
    let file = p.run.path().join("image-1.png");
    std::fs::write(&file, png(image.0, image.1)).unwrap();
    *p.camera.size.lock().unwrap() = Some(taken);
    let page = "/cubes/1"; // not a path: a URL path
    let file = file.display().to_string();
    let args = [page, "--width", "1440", "--image", &file].map(String::from);
    steward::look::render(
        p.repo.path(),
        p.run.path(),
        &format!("spira/sp-x@{}", p.sha),
        &args,
        &p.camera,
        p.run.path(),
    )
}

#[test_id(toww2wa)]
#[test]
fn a_render_against_an_image_is_taken_at_its_shape_and_kept_at_its_size() {
    let p = Product::new();
    let out = render_to_image(&p, (1152, 650), (1152, 650));
    assert_eq!(out.code, 0, "{}", out.text);
    let file = PathBuf::from(&out.text);
    let under = file.strip_prefix(p.run.path().join("shots")).unwrap();
    assert!(
        under.to_string_lossy().starts_with("match.sp-x."),
        "{}",
        out.text
    );
    assert_eq!(std::fs::read(&file).unwrap(), png(1152, 650));
    assert_eq!(p.asked()[0].1, "1440x813");
    let fitted = [("0.8".to_string(), "1152x650".to_string())];
    assert_eq!(*p.camera.fitted.lock().unwrap(), fitted);

    let tall = render_to_image(&p, (1152, 2400), (1152, 2400));
    assert_eq!(tall.code, 0, "{}", tall.text);
    assert_ne!(tall.text, out.text, "another height is another place");
    assert!(file.is_file());
}

#[test_id(tgej7gx)]
#[test]
fn a_tall_image_is_rendered_at_a_viewport_as_tall_as_it() {
    let p = Product::new();
    let out = render_to_image(&p, (1152, 2400), (1152, 2400));
    assert_eq!(out.code, 0, "{}", out.text);
    assert_eq!(p.asked()[0].1, "1440x3000");
}

#[test_id(tdj4fhy)]
#[test]
fn a_render_that_is_not_the_images_size_is_refused_naming_both_and_keeps_no_file() {
    let p = Product::new();
    let out = render_to_image(&p, (1152, 650), (1152, 720));
    assert_eq!(out.code, steward::look::CAPTURE_FAILED, "{}", out.text);
    assert!(
        out.text
            .contains("render is 1152x720, the image is 1152x650"),
        "{}",
        out.text
    );
    let kept: Vec<String> = p.kept();
    assert_eq!(kept, ["match.sp-x.cubes_1-1440x813.1152x650"]);
    let left: Vec<PathBuf> = std::fs::read_dir(p.shots(&kept[0]))
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|f| f.extension().is_some_and(|x| x == "png"))
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

#[test_id(tdlc2db)]
#[test]
fn an_image_whose_size_cannot_be_read_is_refused_naming_it_and_captures_nothing() {
    let p = Product::new();
    let torn = p.run.path().join("torn.png");
    std::fs::write(&torn, "png").unwrap();
    for file in [torn, p.run.path().join("gone.png")] {
        let file = file.display().to_string();
        let page = "/cubes/1"; // not a path: a URL path
        let args = [page, "--width", "1440", "--image", &file].map(String::from);
        let out = steward::look::render(
            p.repo.path(),
            p.run.path(),
            &format!("spira/sp-x@{}", p.sha),
            &args,
            &p.camera,
            p.run.path(),
        );
        assert_eq!(out.code, 3, "{}", out.text);
        assert!(out.text.contains(&file), "{}", out.text);
    }
    assert!(p.asked().is_empty());
}
