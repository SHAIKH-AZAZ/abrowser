use std::path::Path;

#[test]
fn pinned_wpt() {
    let checkout = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/wpt/checkout");
    if !checkout.exists() {
        eprintln!("skipping WPT: tests/wpt/checkout is missing (run tests/wpt/fetch.sh)");
        return;
    }
    shell::wpt::stage(&checkout, &[]).unwrap();
}
