//! Parse every `tests/pages/*.html` and compare its DOM dump with the `.dom` snapshot beside it.
//! `UPDATE_SNAPSHOTS=1 cargo test` rewrites the snapshots; review the diff before committing.

use std::{env, fs, path::Path};

#[test]
fn dom_snapshots() {
    let pages = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/pages");
    let update = env::var_os("UPDATE_SNAPSHOTS").is_some();
    let (mut checked, mut failures) = (0, Vec::new());

    for entry in fs::read_dir(&pages).unwrap() {
        let html = entry.unwrap().path();
        if html.extension().is_none_or(|e| e != "html") {
            continue;
        }
        checked += 1;
        let actual = dom::parse(&fs::read_to_string(&html).unwrap()).dump();
        let snapshot = html.with_extension("dom");
        if update {
            fs::write(&snapshot, &actual).unwrap();
            continue;
        }
        let expected = fs::read_to_string(&snapshot).unwrap_or_default();
        if actual != expected {
            failures.push(format!(
                "{}\n--- expected\n{expected}--- actual\n{actual}",
                html.display()
            ));
        }
    }

    assert!(checked > 0, "no fixtures in {}", pages.display());
    assert!(
        failures.is_empty(),
        "{} snapshot(s) differ (UPDATE_SNAPSHOTS=1 to accept):\n{}",
        failures.len(),
        failures.join("\n")
    );
}
