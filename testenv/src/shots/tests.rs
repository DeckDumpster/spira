use super::*;

const TIP: &str = "0123456789abcdef0123456789abcdef01234567";
const PNG: &[u8] = b"\x89PNG not compared";

fn dir(n: &str) -> testkit::TempDir {
    testkit::TempDir::new(&format!("shots-{n}"))
}

fn pages() -> Vec<String> {
    vec!["/".into(), "/cards/1".into()] // not a path: a page URL
}

fn writes_all(out: &Path) -> (i32, String) {
    for p in pages() {
        for w in [390, 1280] {
            std::fs::write(out.join(format!("{}-{w}.png", slug(&p))), PNG).unwrap();
        }
    }
    (0, String::new())
}

#[test_id(tj9dfih)]
#[test]
fn a_capture_leaves_one_png_per_page_and_width() {
    let tmp = dir("ok");
    let (rc, msg) = capture(tmp.path(), "sp-b", TIP, &pages(), &[390, 1280], &writes_all);
    assert_eq!(rc, 0, "{msg}");
    let d = shot_dir(tmp.path(), "sp-b", TIP);
    for f in [
        "index-390.png",
        "index-1280.png",
        "cards_1-390.png",
        "cards_1-1280.png",
    ] {
        assert!(d.join(f).is_file(), "{f}");
    }
}

#[test_id(tzxz47j)]
#[test]
fn a_page_that_fails_to_capture_is_named_and_leaves_nothing() {
    let tmp = dir("fail");
    let half = |out: &Path| {
        std::fs::write(out.join("index-390.png"), PNG).unwrap();
        std::fs::write(out.join("index-1280.png"), PNG).unwrap();
        (1, "Protocol error (Page.captureScreenshot)".to_string())
    };
    let (rc, msg) = capture(tmp.path(), "sp-b", TIP, &pages(), &[390, 1280], &half);
    assert_eq!(rc, 1);
    assert!(
        msg.contains("/cards/1 at 390px") && msg.contains("Protocol error"),
        "{msg}"
    ); // not a path: a page URL
    assert!(!shot_dir(tmp.path(), "sp-b", TIP).exists());
}

#[test_id(tdzc0xq)]
#[test]
fn an_empty_file_is_no_capture() {
    let tmp = dir("empty");
    let empty = |out: &Path| {
        for p in pages() {
            for w in [390, 1280] {
                std::fs::write(out.join(format!("{}-{w}.png", slug(&p))), b"").unwrap();
            }
        }
        (0, String::new())
    };
    assert_eq!(
        capture(tmp.path(), "sp-b", TIP, &pages(), &[390, 1280], &empty).0,
        1
    );
}

#[test_id(tsxg17j)]
#[test]
fn a_prior_image_is_cleared_and_never_stands_in_for_a_capture() {
    let tmp = dir("stale");
    let d = shot_dir(tmp.path(), "sp-b", TIP);
    std::fs::create_dir_all(&d).unwrap();
    for f in ["index-390.png", "index-1280.png"] {
        std::fs::write(d.join(f), PNG).unwrap();
    }
    let nothing = |out: &Path| {
        assert_eq!(
            std::fs::read_dir(out).unwrap().count(),
            0,
            "the directory is cleared before the capture"
        );
        (0, String::new())
    };
    assert_eq!(
        capture(
            tmp.path(),
            "sp-b",
            TIP,
            &["/".to_string()],
            &[390, 1280],
            &nothing
        )
        .0,
        1
    );
}

#[test_id(t8xfk3q)]
#[test]
fn a_changed_page_is_named_by_its_url_and_assets_fall_back_to_the_index() {
    assert_eq!(pages_for("README.md\nfrontend/cards/index.html\nfrontend/about.html\nfrontend/index.html\nfrontend/a.css\n"), ["/", "/about.html", "/cards/"]); // not a path: a page URL
    assert_eq!(pages_for("frontend/a.css\nsrc/x.rs\n"), ["/"]);
}

#[test_id(tk0qo4x)]
#[test]
fn only_a_top_level_frontend_change_is_a_site_change() {
    assert!(touches_frontend("README.md\nfrontend/a.ts\n"));
    assert!(!touches_frontend("docs/frontend/x.md\nsrc/a.rs\n"));
}

#[test_id(tjk57f4)]
#[test]
fn nothing_in_the_tool_opens_an_image() {
    let src = include_str!("../shots.rs");
    let code = &src[..src.find("#[cfg(test)]").unwrap()];
    let reads: Vec<&str> = code
        .lines()
        .filter(|l| {
            l.contains("fs::read")
                && !l.contains("read_dir")
                && !l.contains("read_to_string(log)")
                && !l.contains(".join(foreign::DECL)")
        })
        .collect();
    assert!(reads.is_empty(), "{reads:?}");
    for banned in ["File::open", "image::", "baseline", "golden"] {
        assert!(!code.contains(banned), "{banned}");
    }
}

#[test_id(t9rglur)]
#[test]
fn slugs_are_plain_filenames() {
    assert_eq!(slug("/"), "index");
    assert_eq!(slug("/a/b?x=1"), "a_b_x_1"); // not a path: a page URL
    assert_eq!(slug("/../../etc"), "etc"); // not a path: a page URL
}
