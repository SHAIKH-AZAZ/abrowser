use std::process::Command;

#[test]
fn dump_console_prints_drained_lines_in_order() {
    let url = concat!(
        "file://",
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/scripts.html"
    );
    let output = Command::new(env!("CARGO_BIN_EXE_rustbrowser"))
        .args(["--dump-console", url])
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", output);
    assert_eq!(output.stdout, b"inline\nmicrotask\ntimer 5\n");
}

#[test]
fn click_dumps_final_layout_and_writes_console_to_stderr() {
    let url = concat!(
        "file://",
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/pages/todo.html"
    );
    let output = Command::new(env!("CARGO_BIN_EXE_rustbrowser"))
        .args([
            "--click", url, "5", "5", "5", "5", "85", "65", "155", "85", "5", "45",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let layout = String::from_utf8(output.stdout).unwrap();
    assert!(
        layout.contains("Item 4") && layout.contains("2 left"),
        "{layout}"
    );
    assert!(!layout.contains("Item 2"), "{layout}");
    assert_eq!(output.stderr, b"link prevented\n");
}
