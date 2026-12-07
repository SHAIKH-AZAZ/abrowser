//! Snapshot tests for every pipeline stage. Each `tests/pages/<name>.html` has one snapshot
//! per stage beside it (`.dom`, `.style`, `.layout`, `.paint`, `.png`), so a break points at
//! its stage. Pages run in an 800x600 viewport with only the Ahem font (every glyph a 1em
//! square), like Chromium's web tests, so sizes and pixels are exact on every machine.
//! `UPDATE_SNAPSHOTS=1 cargo test` rewrites them; review the diff before committing.
//! A failing `.png` writes `<name>.actual.png` beside it to compare.

use std::{env, fs, path::Path};

use tiny_skia::Pixmap;

const VIEWPORT: (u32, u32) = (800, 600);

/// Run the pipeline on one page and return each stage's output.
fn stages(page: &Path) -> Vec<(&'static str, Vec<u8>)> {
    let doc = dom::parse(&fs::read_to_string(page).unwrap());
    // Linked stylesheets are read from beside the page: tests never touch the network.
    let dir = page.parent().unwrap();
    let sheets = style::author_sheets(&doc, |href| fs::read_to_string(dir.join(href)).ok());
    let device = style::Device {
        width: VIEWPORT.0 as f32,
        height: VIEWPORT.1 as f32,
    };
    let styles = style::compute(&doc, &sheets, &device);
    let ahem = fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fonts/Ahem.ttf"));
    let mut fonts = layout::fonts_from_data(vec![ahem.unwrap()]);
    let viewport = (VIEWPORT.0 as f32, VIEWPORT.1 as f32);
    let root = layout::layout(&doc, &styles, &mut fonts, viewport);

    let mut out = vec![
        ("dom", doc.dump().into_bytes()),
        ("style", style::dump(&doc, &styles).into_bytes()),
    ];
    if let Some(root) = root {
        let list = paint::build(&doc, &styles, &root);
        let mut pixmap = Pixmap::new(VIEWPORT.0, VIEWPORT.1).unwrap();
        let mut cache = cosmic_text::SwashCache::new();
        paint::raster(&list, &mut pixmap, &mut fonts, &mut cache, (0.0, 0.0));
        out.push(("layout", layout::dump(&doc, &root).into_bytes()));
        out.push(("paint", paint::dump(&list).into_bytes()));
        out.push(("png", pixmap.encode_png().unwrap()));
    }
    out
}

/// Equal output: text byte for byte, images pixel for pixel (PNG encoding may vary).
fn same(stage: &str, actual: &[u8], expected: &[u8]) -> bool {
    if stage != "png" {
        return actual == expected;
    }
    match (Pixmap::decode_png(actual), Pixmap::decode_png(expected)) {
        (Ok(a), Ok(e)) => a.width() == e.width() && a.data() == e.data(),
        _ => false,
    }
}

#[test]
fn snapshots() {
    let pages = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/pages");
    let update = env::var_os("UPDATE_SNAPSHOTS").is_some();
    let (mut checked, mut failures) = (0, Vec::new());

    for entry in fs::read_dir(&pages).unwrap() {
        let page = entry.unwrap().path();
        if page.extension().is_none_or(|e| e != "html") {
            continue;
        }
        for (stage, actual) in stages(&page) {
            checked += 1;
            let snapshot = page.with_extension(stage);
            if update {
                fs::write(&snapshot, &actual).unwrap();
                continue;
            }
            let expected = fs::read(&snapshot).unwrap_or_default();
            if same(stage, &actual, &expected) {
                continue;
            }
            if stage == "png" {
                let actual_path = page.with_extension("actual.png");
                fs::write(&actual_path, &actual).unwrap();
                failures.push(format!(
                    "{}: pixels differ, see {}",
                    snapshot.display(),
                    actual_path.display()
                ));
            } else {
                let (expected, actual) = (
                    String::from_utf8_lossy(&expected),
                    String::from_utf8_lossy(&actual),
                );
                failures.push(format!(
                    "{}\n--- expected\n{expected}--- actual\n{actual}",
                    snapshot.display()
                ));
            }
        }
    }

    assert!(checked > 0, "no pages in {}", pages.display());
    assert!(
        failures.is_empty(),
        "{} snapshot(s) differ (UPDATE_SNAPSHOTS=1 to accept):\n{}",
        failures.len(),
        failures.join("\n")
    );
}

/// Static reftests compare each page against independently authored expected rendering.
#[test]
fn html_css_reftests() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/reftests");
    let mut checked = 0;
    let mut failures = Vec::new();
    let render = |page: &Path| {
        stages(page)
            .into_iter()
            .find(|(stage, _)| *stage == "png")
            .unwrap_or_else(|| panic!("{} produced no PNG", page.display()))
            .1
    };

    for entry in fs::read_dir(dir).unwrap() {
        let page = entry.unwrap().path();
        let Some(name) = page.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if !name.ends_with(".html") || name.ends_with(".ref.html") {
            continue;
        }
        let reference = page.with_extension("ref.html");
        let actual = render(&page);
        let expected = render(&reference);
        checked += 1;
        if !same("png", &actual, &expected) {
            failures.push(format!(
                "{} differs from {}",
                page.display(),
                reference.display()
            ));
        }
    }

    assert!(checked > 0, "no HTML/CSS reftests");
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
