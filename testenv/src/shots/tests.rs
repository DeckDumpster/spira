use super::*;
use crate::fixture::fake::FakeRuntime;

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

fn themed_names() -> Vec<String> {
    let mut names = Vec::new();
    for p in ["index", "cards_1"] {
        for v in ["390x844", "1440x813"] {
            for t in ["light", "dark"] {
                names.push(format!("{p}-{v}-{t}.png"));
            }
        }
    }
    names
}

fn themes() -> Vec<String> {
    vec!["light".into(), "dark".into()]
}

#[test_id(to0ylmd)]
#[test]
fn every_page_viewport_and_theme_must_leave_its_own_png() {
    let viewports = parse_viewports("390x844,1440x813").unwrap();
    let writes = |names: Vec<String>| {
        move |out: &Path| {
            for f in &names {
                std::fs::write(out.join(f), PNG).unwrap();
            }
            (0, String::new())
        }
    };
    let tmp = dir("themed");
    let (rc, msg) = capture_themed(
        tmp.path(),
        "sp-b",
        TIP,
        &pages(),
        &viewports,
        &themes(),
        &writes(themed_names()),
    );
    assert_eq!(rc, 0, "{msg}");
    assert!(msg.starts_with("shots: 8 images in "), "{msg}");
    let d = shot_dir(tmp.path(), "sp-b", TIP);
    for f in themed_names() {
        assert!(d.join(&f).is_file(), "{f}");
    }

    let mut short = themed_names();
    assert_eq!(short.pop().unwrap(), "cards_1-1440x813-dark.png");
    let (rc, msg) = capture_themed(
        tmp.path(),
        "sp-b",
        TIP,
        &pages(),
        &viewports,
        &themes(),
        &writes(short),
    );
    assert_eq!(rc, 1);
    assert!(
        msg.starts_with("shots: no image for /cards/1 at 1440x813 in dark\n"), // not a path: a page URL
        "{msg}"
    );
    assert!(!d.exists());
}

#[test_id(tbhyhmt)]
#[test]
fn a_viewport_entry_is_a_width_or_width_by_height() {
    let v = parse_viewports("390,1440x813").unwrap();
    let shape: Vec<(u32, u32)> = v.iter().map(|v| (v.width, v.height())).collect();
    assert_eq!(shape, [(390, 900), (1440, 813)]);
    let names: Vec<String> = v.iter().map(Viewport::to_string).collect();
    assert_eq!(names, ["390", "1440x813"]);
    for bad in ["1440x", "x813", "0x813", "1440x0", "1440x813x2", "390,", ""] {
        assert!(parse_viewports(bad).is_none(), "{bad:?}");
    }
}

const THEMED_DECL: &str = "image = \"img\"\n[tier.t]\nargv = [\"true\"]\n[shots]\nargv = [\"serve\"]\ntheme_key = \"theme\"\n";

fn argv(words: &str) -> Vec<String> {
    words.split_whitespace().map(String::from).collect()
}

fn shoot_on(rt: &FakeRuntime, tmp: &testkit::TempDir, decl: &str, words: &str) -> (i32, String) {
    let call = parse_call(&argv(words)).unwrap();
    let decl = Decl::parse(decl).unwrap();
    shoot(
        &call,
        &decl,
        &tmp.join("tree"),
        tmp.path(),
        "sp-b",
        TIP,
        Some(rt),
        Some(&tmp.join("harness")),
    )
}

#[test_id(t2vl1ko)]
#[test]
fn the_container_is_handed_the_height_the_theme_key_and_every_theme() {
    let tmp = dir("request");
    let rt = FakeRuntime::new();
    let out = shot_dir(tmp.path(), "sp-b", TIP);
    *rt.on_run_once.lock().unwrap() = Some(Box::new(move |_| {
        for t in ["light", "dark"] {
            std::fs::write(out.join(format!("index-1440x813-{t}.png")), PNG).unwrap();
        }
    }));
    let (rc, msg) = shoot_on(
        &rt,
        &tmp,
        THEMED_DECL,
        "repo / --widths 1440x813 --themes light,dark",
    );
    assert_eq!(rc, 0, "{msg}");
    let asked = rt.once_calls.lock().unwrap();
    assert_eq!(asked.len(), 1, "one invocation takes every image");
    let var = |k: &str| {
        asked[0]
            .env
            .iter()
            .find(|(n, _)| n == k)
            .map(|(_, v)| v.as_str())
    };
    assert_eq!(var("SHOTS_WIDTHS"), Some("1440x813"));
    assert_eq!(var("SHOTS_THEME_KEY"), Some("theme"));
    assert_eq!(var("SHOTS_THEMES"), Some("light,dark"));
}

#[test_id(thzwt7u)]
#[test]
fn a_call_naming_no_theme_hands_the_container_none() {
    let tmp = dir("plain");
    let rt = FakeRuntime::new();
    let (_, msg) = shoot_on(&rt, &tmp, THEMED_DECL, "repo /");
    assert!(
        msg.contains("no image for / at 390px, / at 1280px"),
        "{msg}"
    );
    let asked = rt.once_calls.lock().unwrap();
    let height = ("SHOTS_HEIGHT".to_string(), "900".to_string());
    assert!(asked[0].env.contains(&height), "{:?}", asked[0].env);
    assert!(
        asked[0]
            .env
            .iter()
            .all(|(n, _)| !n.starts_with("SHOTS_THEME")),
        "{:?}",
        asked[0].env
    );
}

#[test_id(tstwht3)]
#[test]
fn a_declared_theme_key_is_read_back() {
    let d = Decl::parse(THEMED_DECL).unwrap();
    assert_eq!(d.shots.unwrap().theme_key.as_deref(), Some("theme"));
    let empty = THEMED_DECL.replace("\"theme\"", "\" \"");
    assert!(Decl::parse(&empty).is_err());
}

#[test_id(t4q2kcq)]
#[test]
fn themes_without_a_declared_theme_key_are_refused_before_a_container_starts() {
    let tmp = dir("nokey");
    let rt = FakeRuntime::new();
    let decl = THEMED_DECL.replace("theme_key = \"theme\"\n", "");
    let (rc, msg) = shoot_on(&rt, &tmp, &decl, "repo / --themes dark");
    assert_eq!(rc, 2);
    assert!(msg.contains("theme_key"), "{msg}");
    assert!(rt.once_calls.lock().unwrap().is_empty());
}

#[test_id(tgpwrlv)]
#[test]
fn a_malformed_theme_or_viewport_is_refused_by_name() {
    let refused = |words: &[&str]| {
        let args: Vec<String> = words.iter().map(|s| s.to_string()).collect();
        parse_call(&args).err().unwrap()
    };
    for empty in [&["r", "/", "--themes"][..], &["r", "/", "--themes", ""]] {
        assert!(refused(empty).contains("at least one theme"), "{empty:?}");
    }
    assert!(refused(&["r", "/", "--themes", "--widths", "390"]).contains("at least one theme"));
    for bad in ["Dark", "light,", "a_b", "a b"] {
        let msg = refused(&["r", "/", "--themes", bad]);
        assert!(msg.contains("lowercase"), "{bad:?}: {msg}");
    }
    let msg = refused(&["r", "/", "--widths", "1440x"]);
    assert!(msg.contains("W or WxH"), "{msg}");
}
