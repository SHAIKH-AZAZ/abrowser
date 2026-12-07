//! Snapshot tests for every pipeline stage. Each `tests/pages/<name>.html` has one snapshot
//! per stage beside it (`<name>.dom`, `<name>.style`), so a break points at its stage.
//! `UPDATE_SNAPSHOTS=1 cargo test` rewrites them; review the diff before committing.

use std::{env, fs, path::Path};

/// Run the pipeline on one page and return each stage's dump.
fn stages(page: &Path) -> Vec<(&'static str, String)> {
    let doc = dom::parse(&fs::read_to_string(page).unwrap());
    // Linked stylesheets are read from beside the page: tests never touch the network.
    let dir = page.parent().unwrap();
    let sheets = style::author_sheets(&doc, |href| fs::read_to_string(dir.join(href)).ok());
    let styles = style::compute(&doc, &sheets);
    vec![("dom", doc.dump()), ("style", style::dump(&doc, &styles))]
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
            let expected = fs::read_to_string(&snapshot).unwrap_or_default();
            if actual != expected {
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
