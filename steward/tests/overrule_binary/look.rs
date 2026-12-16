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

/// A capture's image, viewports, scale and size, and what its source mount held.
type Run = (String, String, String, String, Vec<String>);

/// Writes a PNG for every page and width it is asked for, and keeps what it was asked.
#[derive(Default)]
struct Camera {
    asked: Mutex<Vec<(Vec<String>, String)>>,
    /// The size of the PNGs it writes; a pixel where no test says.
    size: Mutex<Option<(u32, u32)>>,
    /// The `SHOTS_SCALE` and `SHOTS_SIZE` of each capture that names them.
    fitted: Mutex<Vec<(String, String)>>,
    runs: Mutex<Vec<Run>>,
    /// Set, a capture writes nothing and fails.
    broken: Mutex<bool>,
}

impl ContainerRuntime for Camera {
    fn run_once(&self, req: &RunRequest) -> ExecOutcome {
        let source = req.env.iter().find(|(k, _)| k == "SHOTS_SOURCE_PAGE");
        let pairs: Vec<(&str, &str)> = source
            .map_or_else(|| var(req, "SHOTS_PAGES"), |(_, p)| p)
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
        let option = |key: &str| {
            let found = req.env.iter().find(|(k, _)| k == key);
            found.map_or_else(String::new, |(_, v)| v.clone())
        };
        let held = req
            .mounts
            .iter()
            .find(|(_, guest)| guest == system_paths::guest::SOURCE_PAGE)
            .map_or_else(Vec::new, |(tree, _)| files_under(tree, tree));
        self.runs.lock().unwrap().push((
            req.image.clone(),
            widths.to_string(),
            option("SHOTS_SCALE"),
            option("SHOTS_SIZE"),
            held,
        ));
        if *self.broken.lock().unwrap() {
            return ExecOutcome {
                rc: 1,
                ..ExecOutcome::default()
            };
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

fn files_under(root: &Path, dir: &Path) -> Vec<String> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.file_name().unwrap() == ".git" {
            continue;
        }
        match path.is_dir() {
            true => found.extend(files_under(root, &path)),
            false => found.push(path.strip_prefix(root).unwrap().display().to_string()),
        }
    }
    found.sort();
    found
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

const SOURCE: &str = "https://github.com/o/r/blob/design/system/docs/system/page.html";

/// A product whose forge remote also holds the branch `design/system`, with a source page.
fn designed() -> Product {
    let p = Product::new();
    let repo = p.repo.path();
    git(
        repo,
        &["remote", "add", "origin", "https://github.com/o/r.git"],
    );
    git(repo, &["checkout", "-q", "-b", "drawn"]);
    std::fs::create_dir_all(repo.join("docs/system")).unwrap();
    for file in ["page.html", "page.css", "page.js"] {
        std::fs::write(repo.join("docs/system").join(file), file).unwrap();
    }
    git(repo, &["add", "-A"]);
    git(repo, &["commit", "-q", "-m", "design"]);
    git(
        repo,
        &["update-ref", "refs/remotes/origin/design/system", "HEAD"],
    );
    git(repo, &["checkout", "-q", "main"]);
    git(repo, &["branch", "-q", "-D", "drawn"]);
    p
}

fn render_args(p: &Product, args: &[&str]) -> Outcome {
    let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
    steward::look::render(
        p.repo.path(),
        p.run.path(),
        &format!("spira/sp-x@{}", p.sha),
        &args,
        &p.camera,
        p.run.path(),
    )
}

fn image_of(p: &Product, size: (u32, u32)) -> String {
    let file = p.run.path().join("issue-match/sp-x/image-1.png");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, png(size.0, size.1)).unwrap();
    *p.camera.size.lock().unwrap() = Some(size);
    file.display().to_string()
}

fn left_over(p: &Product) -> Vec<PathBuf> {
    std::fs::read_dir(p.run.path().join("shots-tree"))
        .map_or_else(|_| Vec::new(), |d| d.map(|e| e.unwrap().path()).collect())
}

#[test_id(tm3761v)]
#[test]
fn a_source_page_is_rendered_as_the_tip_is_with_its_sibling_files_and_recorded() {
    let p = designed();
    let image = image_of(&p, (1152, 650));
    let page = "/cubes/1"; // not a path: a URL path
    let tip = render_args(&p, &[page, "--width", "1440", "--image", &image]);
    assert_eq!(tip.code, 0, "{}", tip.text);
    let out = render_args(
        &p,
        &["--source", SOURCE, "--width", "1440", "--image", &image],
    );
    assert_eq!(out.code, 0, "{}", out.text);

    let runs = std::mem::take(&mut *p.camera.runs.lock().unwrap());
    let shape = |r: &Run| (r.0.clone(), r.1.clone(), r.2.clone(), r.3.clone());
    assert_eq!(shape(&runs[1]), shape(&runs[0]));
    assert_eq!(
        runs[1].4,
        [
            ".spira/product.md",
            ".spira/testenv.toml",
            "docs/system/page.css",
            "docs/system/page.html",
            "docs/system/page.js",
        ]
    );
    assert!(left_over(&p).is_empty(), "{:?}", left_over(&p));

    let file = PathBuf::from(&out.text);
    let under = file.strip_prefix(p.run.path().join("shots")).unwrap();
    assert!(
        under.to_string_lossy().starts_with("source.sp-x."),
        "{}",
        out.text
    );
    let record = std::fs::read_to_string(format!("{}.source", out.text)).unwrap();
    let commit = git(p.repo.path(), &["rev-parse", "origin/design/system"]);
    assert!(
        record.contains(SOURCE) && record.contains(&commit) && record.contains(&image),
        "{record}"
    );
}

#[test_id(tfykszz)]
#[test]
fn a_failed_source_capture_leaves_no_tree_behind() {
    let p = designed();
    let image = image_of(&p, (1152, 650));
    *p.camera.broken.lock().unwrap() = true;
    let out = render_args(
        &p,
        &["--source", SOURCE, "--width", "1440", "--image", &image],
    );
    assert_eq!(out.code, steward::look::CAPTURE_FAILED, "{}", out.text);
    assert!(out.text.contains(SOURCE), "{}", out.text);
    assert_eq!(p.camera.runs.lock().unwrap().len(), 1);
    assert!(left_over(&p).is_empty(), "{:?}", left_over(&p));
}

#[test_id(tuz22t5)]
#[test]
fn an_attached_page_is_rendered_alone_and_only_from_a_download() {
    let p = designed();
    let image = image_of(&p, (1152, 650));
    let url = "https://github.com/user-attachments/files/9/mock.html";
    let held = p.run.path().join("issue-match/sp-x/source-1.html");
    std::fs::write(&held, "<p>mock</p>").unwrap();
    let held = held.display().to_string();
    let args = [
        "--source", url, "--file", &held, "--width", "1440", "--image", &image,
    ];
    let out = render_args(&p, &args);
    assert_eq!(out.code, 0, "{}", out.text);
    assert_eq!(p.camera.runs.lock().unwrap()[0].4, ["page.html"]);
    assert!(left_over(&p).is_empty());

    let own = p.run.path().join("scratch.html");
    std::fs::write(&own, "<p>mine</p>").unwrap();
    let own = own.display().to_string();
    let args = [
        "--source", url, "--file", &own, "--width", "1440", "--image", &image,
    ];
    assert_eq!(render_args(&p, &args).code, 3);
    assert_eq!(p.camera.runs.lock().unwrap().len(), 1);
}

#[test_id(tjwmwwh)]
#[test]
fn a_source_page_the_checkout_does_not_hold_is_not_captured() {
    let p = designed();
    let image = image_of(&p, (1152, 650));
    for url in [
        "https://github.com/o/r/blob/design/system/docs/system/gone.html",
        "https://github.com/o/r/blob/nobranch/docs/system/page.html",
        "https://github.com/o/other/blob/design/system/docs/system/page.html",
    ] {
        let out = render_args(&p, &["--source", url, "--width", "1440", "--image", &image]);
        assert_eq!(out.code, 2, "{url}: {}", out.text);
        assert!(out.text.contains(url), "{}", out.text);
    }
    assert!(p.camera.runs.lock().unwrap().is_empty());
}

#[test_id(tubrax2)]
#[test]
fn one_page_against_two_images_of_one_size_keeps_a_render_and_record_of_each() {
    let p = designed();
    let first = image_of(&p, (1152, 650));
    let second = p.run.path().join("issue-match/sp-x/image-2.png");
    std::fs::copy(&first, &second).unwrap();
    let second = second.display().to_string();
    let kept: Vec<String> = [&first, &second]
        .iter()
        .map(|image| {
            let args = ["--source", SOURCE, "--width", "1440", "--image", image];
            render_args(&p, &args).text
        })
        .collect();
    for (file, image) in kept.iter().zip([&first, &second]) {
        let record = std::fs::read_to_string(format!("{file}.source")).unwrap();
        assert!(record.contains(image.as_str()), "{record}");
    }
}

/// A `playwright` whose page fetches what it is sent to and every `src` it names.
const BROWSER: &str = r#"
import { appendFile } from 'node:fs/promises';
const log = async (url) => {
  const got = await fetch(url);
  await appendFile(process.env.SEEN, `${new URL(url).pathname} ${got.status} ${got.ok ? await got.text() : ''}\n`);
  return { ok: () => got.ok, status: () => got.status };
};
export const chromium = {
  launch: async () => ({
    close: async () => {},
    newPage: async () => ({
      close: async () => {},
      screenshot: async () => Buffer.from('png'),
      goto: async (url) => {
        const answer = await log(url);
        if (answer.ok()) {
          const page = await (await fetch(url)).text();
          for (const [, asset] of page.matchAll(/src="([^"]*)"/g)) await log(new URL(asset, url).href);
        }
        return answer;
      },
    }),
  }),
};
"#;

/// The capture script's run over `tree` for `page`: whether it passed, what the browser fetched
/// and what it listed as unserved.
fn served(tree: &Path, page: &str) -> (bool, String, String) {
    let work = TempDir::new("source-server");
    let module = work.path().join("node_modules/playwright");
    std::fs::create_dir_all(&module).unwrap();
    let package = r#"{"type":"module","exports":"./index.js"}"#;
    std::fs::write(module.join("package.json"), package).unwrap();
    std::fs::write(module.join("index.js"), BROWSER).unwrap();
    let script = work.path().join("shots-capture.mjs");
    let shipped = testkit::manifest_dir().join("../spira/testenv/shots-capture.mjs");
    std::fs::copy(shipped, &script).unwrap();
    let seen = work.path().join("seen");
    let passed = std::process::Command::new("node")
        .arg(&script)
        .env("SHOTS_SOURCE_DIR", tree)
        .env("SHOTS_SOURCE_PAGE", format!("p={page}"))
        .env("SHOTS_OUT", work.path())
        .env("SHOTS_WIDTHS", "390x300")
        .env("SHOTS_HEIGHT", "900")
        .env("SEEN", &seen)
        .status()
        .unwrap()
        .success();
    let read = |file: &Path| std::fs::read_to_string(file).unwrap_or_default();
    (passed, read(&seen), read(&work.path().join("unserved")))
}

#[test_id(trbbtib)]
#[test]
fn the_capture_script_serves_the_pages_own_tree_and_names_what_it_did_not_hold() {
    let dir = TempDir::new("source-tree");
    let tree = dir.path().join("tree");
    let page = r#"<img src="beside.js"><img src="/static/app.css"><img src="gone.js"><img src="/..%2Fsecret">"#;
    for (file, text) in [
        ("docs/page.html", page),
        ("docs/beside.js", "beside"),
        ("app/static/app.css", "rooted"),
        ("other/gone.js", "another file"),
        ("../secret", "secret"),
    ] {
        let file = tree.join(file);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    }
    let (passed, seen, unserved) = served(&tree, "/docs/page.html"); // not a path: URL paths
    assert!(passed, "{seen}");
    let answered = [
        "/docs/beside.js 200 beside", // not a path: URL paths
        "/static/app.css 200 rooted", // not a path: URL paths
        "/docs/gone.js 404",          // not a path: URL paths
    ];
    for said in answered {
        assert!(seen.contains(said), "{said}: {seen}");
    }
    assert!(!seen.contains("200 secret"), "{seen}");
    let elsewhere = "/static/app.css (served from app/static/app.css)"; // not a path: URL paths
    for said in ["/docs/gone.js", elsewhere] {
        // not a path: URL paths
        assert!(unserved.contains(said), "{said}: {unserved}");
    }
    assert!(!served(&tree, "/docs/absent.html").0); // not a path: URL paths
}

/// A `playwright` over pages written as JSON: what each element is named by, which action on it
/// changes what the page says, and what a query makes it say. A screenshot is a PNG header of the
/// asked size followed by what the page says.
const ACTING_BROWSER: &str = r#"
import { readFile } from 'node:fs/promises';
const png = (w, h, said) => {
  const head = Buffer.alloc(33);
  head.write('\x89PNG\r\n\x1a\n', 0, 'latin1');
  head.writeUInt32BE(13, 8);
  head.write('IHDR', 12);
  head.writeUInt32BE(w, 16);
  head.writeUInt32BE(h, 20);
  head[24] = 8;
  return Buffer.concat([head, Buffer.from(`says:${said};`)]);
};
export const chromium = {
  launch: async () => ({
    close: async () => {},
    newPage: async ({ viewport }) => {
      let doc;
      let said;
      const heard = {};
      const emit = (event, request) => heard[event]?.(request);
      let loading;
      const locator = (selector) => {
        const [, base, nth] = selector.match(/^(.*?)(?: >> nth=(\d+))?$/);
        const all = (doc.elements || []).filter((e) => e.names.includes(base));
        const found = nth === undefined ? all : all.slice(Number(nth), Number(nth) + 1);
        const act = (action, text) => async () => {
          for (const e of found) {
            if (e.fails) throw new Error(`${e.fails}\nCall log:\n  - waiting`);
            if (e.on !== action || (e.typed !== undefined && e.typed !== text)) continue;
            if (e.after) {
              loading = { ticks: e.after, says: e.says };
              emit('request', loading);
            } else {
              said = e.says;
            }
          }
        };
        const self = {
          count: async () => found.length,
          first: () => self,
          waitFor: async () => { if (!found.length) throw new Error('timeout'); },
          focus: async () => {},
          evaluate: async () => found.every((e) => !e.untypable),
          click: act('click'),
          hover: act('hover'),
          scrollIntoViewIfNeeded: act('scroll'),
          pressSequentially: (text) => act('type', text)(),
        };
        return self;
      };
      return {
        close: async () => {},
        on: (event, heed) => { heard[event] = heed; },
        waitForTimeout: async () => {
          if (loading && --loading.ticks === 0) {
            said = loading.says;
            emit('requestfinished', loading);
            loading = undefined;
          }
        },
        waitForLoadState: async () => {},
        locator,
        goto: async (href) => {
          const url = new URL(href);
          let text;
          if (url.hostname === 'product.test') {
            text = await readFile(`${process.env.PRODUCT_DIR}${url.pathname}`, 'utf8');
          } else {
            text = await (await fetch(url)).text();
          }
          doc = JSON.parse(text);
          said = (doc.query || {})[url.search.slice(1)] ?? doc.says;
          return { ok: () => true, status: () => 200 };
        },
        screenshot: async () => {
          const [w, h] = process.env.SHOTS_SIZE?.split('x').map(Number) ?? [viewport.width, viewport.height];
          return png(w, h, said);
        },
      };
    },
  }),
};
"#;

/// Runs the shipped capture script, over [`ACTING_BROWSER`], as the declared container would.
struct Acting {
    product: PathBuf,
}

impl ContainerRuntime for Acting {
    fn run_once(&self, req: &RunRequest) -> ExecOutcome {
        let work = TempDir::new("acting");
        let module = work.path().join("node_modules/playwright");
        std::fs::create_dir_all(&module).unwrap();
        let package = r#"{"type":"module","exports":"./index.js"}"#;
        std::fs::write(module.join("package.json"), package).unwrap();
        std::fs::write(module.join("index.js"), ACTING_BROWSER).unwrap();
        let script = work.path().join("shots-capture.mjs");
        let shipped = testkit::manifest_dir().join("../spira/testenv/shots-capture.mjs");
        std::fs::copy(shipped, &script).unwrap();
        let host = |guest: &str| {
            let found = req.mounts.iter().find(|(_, g)| g == guest);
            found.map(|(host, _)| host.clone())
        };
        let mut node = std::process::Command::new("node");
        node.arg(&script)
            .envs(req.env.iter().map(|(k, v)| (k, v)))
            .env("SHOTS_OUT", &req.mounts[0].0)
            .env("SHOTS_BASE_URL", "http://product.test")
            .env("PRODUCT_DIR", &self.product);
        if let Some(tree) = host(system_paths::guest::SOURCE_PAGE) {
            node.env("SHOTS_SOURCE_DIR", tree);
        }
        let ran = node.output().unwrap();
        std::fs::write(&req.output, [ran.stdout, ran.stderr].concat()).unwrap();
        ExecOutcome {
            rc: ran.status.code().unwrap_or(1),
            ..ExecOutcome::default()
        }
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

/// A product serving `page` at `/p`, whose forge remote also holds it as [`SOURCE`].
fn acting(page: &str) -> (Product, Acting) {
    let p = Product::new();
    let repo = p.repo.path();
    git(
        repo,
        &["remote", "add", "origin", "https://github.com/o/r.git"],
    );
    git(repo, &["checkout", "-q", "-b", "drawn"]);
    std::fs::create_dir_all(repo.join("docs/system")).unwrap();
    std::fs::write(repo.join("docs/system/page.html"), page).unwrap();
    git(repo, &["add", "-A"]);
    git(repo, &["commit", "-q", "-m", "design"]);
    git(
        repo,
        &["update-ref", "refs/remotes/origin/design/system", "HEAD"],
    );
    git(repo, &["checkout", "-q", "main"]);
    let product = p.run.path().join("product");
    std::fs::create_dir_all(&product).unwrap();
    std::fs::write(product.join("p"), page).unwrap();
    (p, Acting { product })
}

fn act(p: &Product, rt: &Acting, args: &[&str]) -> Outcome {
    let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
    steward::look::render(
        p.repo.path(),
        p.run.path(),
        &format!("spira/sp-x@{}", p.sha),
        &args,
        rt,
        p.run.path(),
    )
}

fn shows(out: &Outcome, said: &str) {
    assert_eq!(out.code, 0, "{}", out.text);
    let file = out.text.lines().next().unwrap();
    let kept = String::from_utf8_lossy(&std::fs::read(file).unwrap()).into_owned();
    assert!(kept.contains(&format!("says:{said};")), "{said}: {kept:?}");
}

const TIP_PAGE: &str = "/p"; // not a path: a URL path

const CREATE: &str =
    r#"{"says":"list","elements":[{"names":["text=See Create"],"on":"click","says":"create"}]}"#;

#[test_id(tzfzx2n)]
#[test]
fn a_tip_render_after_a_click_step_shows_the_clicked_state_and_is_kept_apart() {
    let (p, rt) = acting(CREATE);
    let plain = act(&p, &rt, &[TIP_PAGE, "--width", "390"]);
    shows(&plain, "list");
    let clicked = act(
        &p,
        &rt,
        &[TIP_PAGE, "--width", "390", "--click", "text=See Create"],
    );
    shows(&clicked, "create");
    assert_ne!(clicked.text, plain.text);
    shows(&plain, "list");
}

#[test_id(t0w99u0)]
#[test]
fn a_source_render_after_a_click_step_shows_it_and_records_the_step() {
    let (p, rt) = acting(CREATE);
    let image = image_of(&p, (1152, 650));
    let from = ["--source", SOURCE, "--width", "1440", "--image", &image];
    let plain = act(&p, &rt, &from);
    shows(&plain, "list");
    let clicked = act(
        &p,
        &rt,
        &[&from[..], &["--click", "text=See Create"]].concat(),
    );
    shows(&clicked, "create");
    assert_ne!(clicked.text, plain.text);
    let record = std::fs::read_to_string(format!("{}.source", clicked.text)).unwrap();
    assert!(
        record.contains("step: click text=See Create") && record.contains(SOURCE),
        "{record}"
    );
}

#[test_id(tkb0wye)]
#[test]
fn a_control_with_no_text_and_one_of_two_alike_are_each_named_by_locator() {
    let (p, rt) = acting(
        r#"{"says":"wide","elements":[{"names":["button[aria-label=\"Phone frame\"]"],"on":"click","says":"phone"}]}"#,
    );
    let toggle = r#"button[aria-label="Phone frame"]"#;
    shows(
        &act(&p, &rt, &[TIP_PAGE, "--width", "390", "--click", toggle]),
        "phone",
    );

    let (p, rt) = acting(
        r#"{"says":"list","elements":[{"names":["text=See Create"]},{"names":["text=See Create"],"on":"click","says":"second"}]}"#,
    );
    let second = "text=See Create >> nth=1";
    shows(
        &act(&p, &rt, &[TIP_PAGE, "--width", "390", "--click", second]),
        "second",
    );
}

#[test_id(t9rzce7)]
#[test]
fn hover_scroll_and_typing_each_reach_their_state() {
    for (page, step, said) in [
        (
            r##"{"says":"idle","elements":[{"names":["#tip"],"on":"hover","says":"tooltip"}]}"##,
            &["--hover", "#tip"][..],
            "tooltip",
        ),
        (
            r##"{"says":"top","elements":[{"names":["#more"],"on":"scroll","says":"loaded"}]}"##,
            &["--scroll", "#more"][..],
            "loaded",
        ),
        (
            r##"{"says":"empty","elements":[{"names":["input"],"on":"type","typed":"bolt","says":"found"}]}"##,
            &["--type", "input", "bolt"][..],
            "found",
        ),
    ] {
        let (p, rt) = acting(page);
        let args = [&[TIP_PAGE, "--width", "390"][..], step].concat();
        shows(&act(&p, &rt, &args), said);
    }
}

#[test_id(te8kn62)]
#[test]
fn steps_run_in_the_order_given() {
    let (p, rt) = acting(
        r##"{"says":"0","elements":[{"names":["#a"],"on":"click","says":"a"},{"names":["#b"],"on":"click","says":"b"}]}"##,
    );
    let args = [TIP_PAGE, "--width", "390", "--click", "#b", "--click", "#a"];
    shows(&act(&p, &rt, &args), "a");
}

#[test_id(thrxdhx)]
#[test]
fn a_capture_waits_for_the_requests_a_step_started() {
    let (p, rt) = acting(
        r##"{"says":"spinner","elements":[{"names":["#go"],"on":"click","after":40,"says":"loaded"}]}"##,
    );
    let args = [TIP_PAGE, "--width", "390", "--click", "#go"];
    shows(&act(&p, &rt, &args), "loaded");
}

#[test_id(tfbfzcz)]
#[test]
fn a_step_that_cannot_be_taken_fails_naming_it_and_keeps_nothing() {
    let (p, rt) = acting(
        r##"{"says":"list","elements":[{"names":["text=Two"]},{"names":["text=Two"]},{"names":["#hidden"],"fails":"element is not visible"},{"names":["#wrapper"],"untypable":true}]}"##,
    );
    let image = image_of(&p, (1152, 650));
    for (locator, said) in [
        ("text=Nope", &["matched 0 elements"][..]),
        ("text=Two", &["matched 2 elements", ">> nth=<k>"][..]),
        ("#hidden", &["element is not visible"][..]),
    ] {
        refused(&p, &rt, &image, &["--click", locator], locator, said);
    }
    let said = &["the element takes no typed text"][..];
    refused(
        &p,
        &rt,
        &image,
        &["--type", "#wrapper", "bolt"],
        "#wrapper",
        said,
    );
}

/// `step` fails both forms of render, naming itself and `said`, and leaves no image.
fn refused(p: &Product, rt: &Acting, image: &str, step: &[&str], locator: &str, said: &[&str]) {
    for from in [
        &[TIP_PAGE, "--width", "390"][..],
        &["--source", SOURCE, "--width", "1440", "--image", image],
    ] {
        let out = act(p, rt, &[from, step].concat());
        assert_eq!(out.code, steward::look::CAPTURE_FAILED, "{}", out.text);
        let action = &step[0][2..];
        for want in [&["step 1", action, locator][..], said].concat() {
            assert!(out.text.contains(want), "{want}: {}", out.text);
        }
        let kept = files_under(p.run.path(), &p.run.path().join("shots"));
        assert!(!kept.iter().any(|f| f.ends_with(".png")), "{kept:?}");
    }
}

#[test_id(tswpt2m)]
#[test]
fn a_source_page_url_with_a_query_is_loaded_with_it() {
    let (p, rt) = acting(r#"{"says":"page","query":{"embed":"embedded"}}"#);
    let image = image_of(&p, (1152, 650));
    let url = format!("{SOURCE}?embed");
    let args = ["--source", &url, "--width", "1440", "--image", &image];
    let out = act(&p, &rt, &args);
    shows(&out, "embedded");
    let record = std::fs::read_to_string(format!("{}.source", out.text)).unwrap();
    assert!(record.contains(&url), "{record}");
}

#[test_id(tkexcji)]
#[test]
fn a_step_missing_its_locator_or_text_is_a_usage_error() {
    let p = Product::new();
    for step in [&["--click"][..], &["--type", "input"]] {
        let args = [&[TIP_PAGE, "--width", "390"][..], step].concat();
        let out = render_args(&p, &args);
        assert_eq!(out.code, 3, "{step:?}: {}", out.text);
    }
    assert!(p.asked().is_empty());
}
