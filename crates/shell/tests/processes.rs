//! The browser with real renderer processes.

use std::path::PathBuf;
use std::process::Command;

const BROWSER: &str = env!("CARGO_BIN_EXE_rustbrowser");

fn page() -> String {
    format!("{}/../../tests/pages/todo.html", env!("CARGO_MANIFEST_DIR"))
}

fn out(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name)
}

/// Run the browser; its stdout.
fn browser(args: &[&str]) -> String {
    let output = Command::new(BROWSER).args(args).output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{args:?}: {stdout}{stderr}");
    stdout
}

fn screenshot(url: &str, name: &str) -> Vec<u8> {
    let path = out(name);
    browser(&["--screenshot", url, path.to_str().unwrap()]);
    std::fs::read(path).unwrap()
}

#[test]
fn renderer_process_draws_what_the_browser_would() {
    let path = out("tab.png");
    let stdout = browser(&["--screenshot-tab", path.to_str().unwrap(), &page()]);
    assert!(stdout.ends_with(": loaded\n"), "{stdout}");
    assert!(std::fs::read(path).unwrap() == screenshot(&page(), "in-process.png"));
}

#[test]
fn browser_survives_a_renderer_crash() {
    let path = out("after-crash.png");
    let stdout = browser(&[
        "--screenshot-tab",
        path.to_str().unwrap(),
        "about:crash",
        &page(),
    ]);
    assert!(
        stdout.starts_with("about:crash: The page's renderer crashed (signal 6)."),
        "{stdout}"
    );
    assert!(stdout.ends_with(": loaded\n"), "{stdout}");
    assert!(std::fs::read(path).unwrap() == screenshot(&page(), "before-crash.png"));
}

/// A sandboxed process can't open files, and dies trying to reach the network, run a
/// program, trace or start a process.
#[test]
fn sandbox_refuses_what_a_renderer_must_not_do() {
    use std::os::unix::process::ExitStatusExt;

    let probe = |what| {
        Command::new(BROWSER)
            .args(["--sandbox-probe", what])
            .output()
            .unwrap()
    };
    let open = probe("open");
    let stdout = String::from_utf8_lossy(&open.stdout);
    assert!(stdout.contains("open: refused"), "{stdout}");
    for what in ["socket", "execve", "ptrace", "fork"] {
        let output = probe(what);
        assert_eq!(
            output.status.signal(),
            Some(libc::SIGSYS),
            "{what}: {}",
            String::from_utf8_lossy(&output.stdout)
        );
    }
}

/// Big fetch replies reach the renderer in fragments (`recvfrom`), under the filter.
#[test]
fn renderer_receives_large_responses() {
    let dir = out("large");
    std::fs::create_dir_all(&dir).unwrap();
    let script = format!("// {}\ndocument.title = 'big';\n", "x".repeat(8 << 20));
    std::fs::write(dir.join("big.js"), script).unwrap();
    let page = dir.join("big.html");
    std::fs::write(&page, "<p>big</p><script src=\"big.js\"></script>").unwrap();
    let path = out("large.png");
    let stdout = browser(&[
        "--screenshot-tab",
        path.to_str().unwrap(),
        page.to_str().unwrap(),
    ]);
    assert!(stdout.ends_with(": loaded\n"), "{stdout}");
}
