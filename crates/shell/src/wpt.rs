//! Run the window subset of a sparse web-platform-tests checkout.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Component, Path};
use std::time::Duration;

use net::Fetcher;
use script::TestReport;

use crate::page::{Page, ScriptClock};

const ORIGIN: &str = "http://web-platform.test";
const HARNESS: &str = "/resources/testharness.js";
const REPORTER: &str = "/resources/testharnessreport.js";
const RESULT: &str = "__WPT_RESULT__ ";
const EXECUTION_LIMIT: Duration = Duration::from_secs(5);
const DEFAULT_PREFIXES: &[&str] = &["dom/nodes", "dom/events", "html/webappapis/timers"];
const EXPECTED: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/wpt/expected.txt");

type Error = Box<dyn std::error::Error + Send + Sync>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Status {
    Pass,
    Fail,
    Timeout,
    Error,
    Crash,
}

impl Status {
    fn name(self) -> &'static str {
        match self {
            Self::Pass => "PASS",
            Self::Fail => "FAIL",
            Self::Timeout => "TIMEOUT",
            Self::Error => "ERROR",
            Self::Crash => "CRASH",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Counts {
    status: Status,
    passed: usize,
    total: usize,
}

impl Counts {
    fn line(self, path: &str) -> String {
        format!(
            "{} {path} ({}/{})",
            self.status.name(),
            self.passed,
            self.total
        )
    }

    fn regressed(self, old: Self) -> bool {
        self.passed < old.passed || (old.status == Status::Pass && self.status != Status::Pass)
    }

    fn improved(self, old: Option<Self>) -> bool {
        self.passed > old.map_or(0, |old| old.passed)
            || (self.status == Status::Pass && old.is_none_or(|old| old.status != Status::Pass))
    }
}

struct Outcome {
    counts: Counts,
    diagnostics: Vec<String>,
}

impl Outcome {
    fn unsuccessful(status: Status, diagnostics: Vec<String>) -> Self {
        Self {
            counts: Counts {
                status,
                passed: 0,
                total: 0,
            },
            diagnostics,
        }
    }

    fn completed(report: TestReport, mut diagnostics: Vec<String>) -> Self {
        let total = report.subtests.len();
        let mut passed = report
            .subtests
            .iter()
            .filter(|test| test.status == 0)
            .count();
        // TODO(spec): dispatch ErrorEvent and unhandledrejection in the engine.
        let uncaught =
            !report.allow_uncaught && diagnostics.iter().any(|line| line.starts_with("Uncaught "));
        let status = match report.status {
            0 if uncaught && report.single_test => {
                passed = 0;
                Status::Fail
            }
            0 if uncaught => Status::Error,
            0 if passed == total => Status::Pass,
            0 => Status::Fail,
            2 => Status::Timeout,
            _ => Status::Error,
        };
        if !report.message.is_empty() {
            diagnostics.push(report.message);
        }
        diagnostics.extend(
            report
                .subtests
                .into_iter()
                .filter(|test| test.status != 0)
                .map(|test| {
                    if test.message.is_empty() {
                        format!(
                            "{}: {}",
                            test.name,
                            ["FAIL", "FAIL", "TIMEOUT", "NOTRUN", "PRECONDITION_FAILED"]
                                .get(test.status as usize)
                                .unwrap_or(&"unknown status")
                        )
                    } else {
                        format!("{}: {}", test.name, test.message)
                    }
                }),
        );
        Self {
            counts: Counts {
                status,
                passed,
                total,
            },
            diagnostics,
        }
    }
}

/// Run the same stage from the CLI or the workspace's integration test.
pub fn stage(checkout: &Path, args: &[&str]) -> Result<(), Error> {
    let update = args.contains(&"--update");
    let prefixes: Vec<_> = args
        .iter()
        .copied()
        .filter(|&arg| arg != "--update")
        .collect();
    let prefixes = if prefixes.is_empty() {
        DEFAULT_PREFIXES
    } else {
        &prefixes
    };
    let checkout = checkout.canonicalize()?;
    let paths = discover(&checkout, prefixes)?;
    let harness = fs::read_to_string(checkout.join(&HARNESS[1..]))?;
    let fetcher = Fetcher::local_origin(
        ORIGIN,
        &checkout,
        [
            (HARNESS, headless_harness(&harness)),
            (
                REPORTER,
                include_str!("../../../tests/wpt/testharnessreport.js").to_owned(),
            ),
        ]
        .into(),
    )?;

    let mut outcomes = BTreeMap::new();
    for path in paths {
        // Only the immutable local mapping survives an unwind; the page is dropped.
        let outcome =
            catch_unwind(AssertUnwindSafe(|| run_one(&fetcher, &path))).unwrap_or_else(|_| {
                Some(Outcome::unsuccessful(
                    Status::Crash,
                    vec!["Rust panic".into()],
                ))
            });
        if let Some(outcome) = outcome {
            println!("{}", outcome.counts.line(&path));
            outcomes.insert(path, outcome);
        }
    }
    print_summary(outcomes.values().map(|outcome| outcome.counts));
    let mut expected = match fs::read_to_string(EXPECTED) {
        Ok(text) => read_expected(&text)?,
        Err(e) if update && e.kind() == io::ErrorKind::NotFound => BTreeMap::new(),
        Err(e) => return Err(e.into()),
    };
    if update {
        if outcomes.is_empty() {
            return Err("no WPT results to write to the baseline".into());
        }
        expected.retain(|path, _| !selected(path, prefixes));
        expected.extend(
            outcomes
                .into_iter()
                .map(|(path, outcome)| (path, outcome.counts)),
        );
        let text: String = expected
            .into_iter()
            .map(|(path, counts)| counts.line(&path) + "\n")
            .collect();
        let temporary = Path::new(EXPECTED).with_extension(format!("{}.tmp", std::process::id()));
        fs::write(&temporary, text)?;
        fs::rename(temporary, EXPECTED)?;
        return Ok(());
    }

    let mut regressions = 0;
    for (path, outcome) in &outcomes {
        let old = expected.get(path).copied();
        if let Some(old) = old
            && outcome.counts.regressed(old)
        {
            regressions += 1;
            eprintln!(
                "regression: {} -> {}",
                old.line(path),
                outcome.counts.line(path)
            );
            for diagnostic in outcome.diagnostics.iter().take(3) {
                eprintln!("  {diagnostic}");
            }
        } else if outcome.counts.improved(old) {
            println!("newly passing: {}", outcome.counts.line(path));
        }
    }
    for (path, counts) in expected {
        if selected(&path, prefixes) && !outcomes.contains_key(&path) {
            regressions += 1;
            eprintln!("regression: {} -> missing test", counts.line(&path));
        }
    }
    if regressions > 0 {
        return Err(format!("{regressions} WPT regressions").into());
    }
    Ok(())
}

fn selected(path: &str, prefixes: &[&str]) -> bool {
    prefixes.iter().any(|prefix| path.starts_with(prefix))
}

fn discover(root: &Path, prefixes: &[&str]) -> Result<BTreeSet<String>, Error> {
    for prefix in prefixes {
        let prefix_path = Path::new(prefix);
        if prefix.is_empty()
            || prefix_path
                .components()
                .any(|part| !matches!(part, Component::Normal(_)))
        {
            return Err(format!("invalid WPT path prefix: {prefix}").into());
        }
    }
    let mut files = BTreeSet::new();
    let mut pending = vec![(root.to_owned(), String::new())];
    while let Some((dir, parent)) = pending.pop() {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let name = entry
                .file_name()
                .into_string()
                .map_err(|_| "non-UTF-8 WPT path")?;
            if name.starts_with('.') {
                continue;
            }
            let path = format!("{parent}{name}");
            let kind = entry.file_type()?;
            if kind.is_dir() {
                let path = format!("{path}/");
                if selected(&path, prefixes)
                    || prefixes.iter().any(|prefix| prefix.starts_with(&path))
                {
                    pending.push((entry.path(), path));
                }
            } else if kind.is_file() && selected(&path, prefixes) && test_kind(&path).is_some() {
                files.insert(path);
            }
        }
    }
    Ok(files)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Html,
    Script,
}

fn test_kind(path: &str) -> Option<Kind> {
    let name = path.rsplit('/').next()?;
    // TODO(spec): WPT server pipes and substitutions, secure origins, and workers.
    if [
        "-manual.",
        ".sharedworker.",
        ".serviceworker.",
        ".https.",
        ".sub.",
    ]
    .iter()
    .any(|marker| name.contains(marker))
        || name.ends_with(".worker.js")
    {
        return None;
    }
    if name.ends_with(".any.js") || name.ends_with(".window.js") {
        Some(Kind::Script)
    } else if [".html", ".htm", ".xhtml"]
        .iter()
        .any(|ext| name.ends_with(ext))
    {
        Some(Kind::Html)
    } else {
        None
    }
}

fn is_harness_test(html: &str, url: &str) -> bool {
    if !html.contains("testharness.js") {
        return false;
    }
    let doc = dom::parse(html);
    let mut harness = false;
    for node in doc.descendants(dom::DOCUMENT) {
        match doc.tag(node) {
            Some("link")
                if doc.attr(node, "rel").is_some_and(|rel| {
                    rel.split_ascii_whitespace().any(|rel| {
                        rel.eq_ignore_ascii_case("match") || rel.eq_ignore_ascii_case("mismatch")
                    })
                }) =>
            {
                return false;
            }
            Some("script")
                if doc
                    .attr(node, "src")
                    .and_then(|src| net::resolve(url, src))
                    .is_some_and(|src| {
                        src.split(['?', '#']).next()
                            == Some(concat!(
                                "http://web-platform.test",
                                "/resources/testharness.js"
                            ))
                    }) =>
            {
                harness = true
            }
            _ => {}
        }
    }
    harness
}

fn headless_harness(source: &str) -> String {
    // Adapt only harness internals so missing DOM APIs still fail in the tests.
    source
        .replace(
            "document.getElementsByTagName(",
            "document.querySelectorAll(",
        )
        .replace("metas[i].name", "metas[i].getAttribute('name')")
        .replace("metas[i].content", "metas[i].getAttribute('content')")
        .replace("while (w != w.parent)", "while (w.parent && w != w.parent)")
        .replace(
            "callback(this_obj.tests, this_obj.status, this_obj.asserts_run);",
            "callback(this_obj.tests, this_obj.status, this_obj.asserts_run, this_obj.allow_uncaught_exception, this_obj.file_is_test);",
        )
}

fn escape_html(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
}

fn wrapper(source: &str, test_url: &str) -> String {
    use std::fmt::Write;

    let mut head = String::from("<!doctype html>\n");
    let mut scripts =
        format!("<script src=\"{HARNESS}\"></script>\n<script src=\"{REPORTER}\"></script>\n");
    for line in source
        .lines()
        .filter_map(|line| line.trim_start().strip_prefix("// META:"))
    {
        if let Some((key, value)) = line.trim().split_once('=') {
            let value = escape_html(value.trim());
            match key {
                "script" => writeln!(scripts, "<script src=\"{value}\"></script>").unwrap(),
                "title" => writeln!(head, "<title>{value}</title>").unwrap(),
                "timeout" => writeln!(head, "<meta name=timeout content=\"{value}\">").unwrap(),
                _ => {}
            }
        }
    }
    head.push_str(&scripts);
    writeln!(head, "<script src=\"{}\"></script>", escape_html(test_url)).unwrap();
    head
}

fn run_one(fetcher: &Fetcher, path: &str) -> Option<Outcome> {
    let url = format!(
        "{ORIGIN}/{}",
        path.replace('%', "%25")
            .replace('#', "%23")
            .replace('?', "%3F")
    );
    let body = match fetcher.fetch(&url) {
        Ok(response) => response.body,
        Err(e) => return Some(Outcome::unsuccessful(Status::Error, vec![e.to_string()])),
    };
    let source = String::from_utf8_lossy(&body);
    let (url, html) = match test_kind(path)? {
        Kind::Html if is_harness_test(&source, &url) => (url, source.into_owned()),
        Kind::Html => return None,
        Kind::Script => (
            format!("{}.html", url.strip_suffix(".js").unwrap()),
            wrapper(&source, &url),
        ),
    };
    // TODO(spec): XHTML still goes through the HTML parser until there is an XML parser.
    let mut page = Page::from_source(
        fetcher,
        &url,
        &html,
        ScriptClock::ManualVirtual(EXECUTION_LIMIT),
    );
    let mut result = None;
    let mut diagnostics = Vec::new();
    page.drain_tasks_until(|runtime| {
        for line in runtime.take_console() {
            if let Some(payload) = line.strip_prefix(RESULT) {
                result = Some(payload.to_owned());
                break;
            } else if line.starts_with("Uncaught ") || line.starts_with('[') {
                diagnostics.push(line);
            }
        }
        result.is_some() || runtime.internal_errors() > 0 || runtime.execution_expired()
    });
    let runtime = page.runtime.as_mut().expect("scripted page");
    if runtime.internal_errors() > 0 {
        diagnostics.push(format!(
            "{} native callback panics",
            runtime.internal_errors()
        ));
        return Some(Outcome::unsuccessful(Status::Crash, diagnostics));
    }
    if runtime.execution_expired() {
        diagnostics.push(format!(
            "JavaScript exceeded {} s wall time",
            EXECUTION_LIMIT.as_secs()
        ));
        return Some(Outcome::unsuccessful(Status::Timeout, diagnostics));
    }
    Some(match result {
        Some(json) => match runtime.parse_test_report(&json) {
            Some(report) => Outcome::completed(report, diagnostics),
            None => {
                diagnostics.push("malformed testharness result".into());
                Outcome::unsuccessful(Status::Error, diagnostics)
            }
        },
        None => {
            diagnostics.push("no testharness result".into());
            Outcome::unsuccessful(Status::Timeout, diagnostics)
        }
    })
}

fn read_expected(text: &str) -> Result<BTreeMap<String, Counts>, Error> {
    fn parse(line: &str) -> Option<(&str, Counts)> {
        let (status, rest) = line.split_once(' ')?;
        let (path, counts) = rest.strip_suffix(')')?.rsplit_once(" (")?;
        let (passed, total) = counts.split_once('/')?;
        let status = match status {
            "PASS" => Status::Pass,
            "FAIL" => Status::Fail,
            "TIMEOUT" => Status::Timeout,
            "ERROR" => Status::Error,
            "CRASH" => Status::Crash,
            _ => return None,
        };
        let (passed, total) = (passed.parse().ok()?, total.parse().ok()?);
        (passed <= total && !path.is_empty()).then_some((
            path,
            Counts {
                status,
                passed,
                total,
            },
        ))
    }

    let mut expected = BTreeMap::new();
    for line in text.lines() {
        let (path, counts) =
            parse(line).ok_or_else(|| format!("invalid WPT expectation: {line}"))?;
        if expected.insert(path.to_owned(), counts).is_some() {
            return Err(format!("duplicate WPT expectation: {path}").into());
        }
    }
    Ok(expected)
}

fn print_summary(counts: impl Iterator<Item = Counts>) {
    fn rate(passed: usize, total: usize) -> String {
        if total == 0 {
            "n/a".to_owned()
        } else {
            format!("{:.2}%", 100.0 * passed as f64 / total as f64)
        }
    }
    let (mut files, mut passed_files, mut subtests, mut passed_subtests) = (0, 0, 0, 0);
    for counts in counts {
        files += 1;
        passed_files += usize::from(counts.status == Status::Pass);
        subtests += counts.total;
        passed_subtests += counts.passed;
    }
    println!(
        "WPT: {passed_files}/{files} files ({}), {passed_subtests}/{subtests} subtests ({})",
        rate(passed_files, files),
        rate(passed_subtests, subtests)
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_wrapper_loads_metadata_in_order_and_stops_at_completion() {
        let fetcher = Fetcher::local_origin(ORIGIN, Path::new(env!("CARGO_MANIFEST_DIR")), [
            (HARNESS, "function setup() {} let result; function add_completion_callback(cb) { result = cb; }".into()),
            (REPORTER, include_str!("../../../tests/wpt/testharnessreport.js").into()),
            ("/test/first.js", "let order = 'first';".into()),
            ("/test/second.js", "order += ' second';".into()),
            ("/test/order.any.js", r#"// META: script=first.js
// META: script=/test/second.js
setTimeout(() => result([
    { name: "order", status: Number(order !== 'first second') },
    { name: "quote\" and newline\n", status: 1, message: "a\tb" },
], { status: 0 }), 10);
setTimeout(() => console.error('late task'), 11);
"#.into()),
        ].into()).unwrap();
        let outcome = run_one(&fetcher, "test/order.any.js").unwrap();
        assert_eq!(
            outcome.counts,
            Counts {
                status: Status::Fail,
                passed: 1,
                total: 2
            }
        );
        assert_eq!(outcome.diagnostics, ["quote\" and newline\n: a\tb"]);
        assert!(fetcher.fetch("file:///etc/hosts").is_err());
        assert!(fetcher.fetch("http://elsewhere.test/").is_err());
    }

    #[test]
    fn synchronous_script_cannot_stall_the_next_page() {
        let fetcher = Fetcher::default();
        let page = Page::from_source(
            &fetcher,
            ORIGIN,
            "<script>for (;;) {}</script>",
            ScriptClock::ManualVirtual(Duration::from_millis(50)),
        );
        let runtime = page.runtime.unwrap();
        assert!(runtime.execution_expired());
        assert_eq!(runtime.internal_errors(), 0);
        drop(runtime);
        let mut page = Page::from_source(
            &fetcher,
            ORIGIN,
            "<script>console.log('loaded')</script>",
            ScriptClock::Virtual,
        );
        assert_eq!(page.runtime.as_mut().unwrap().take_console(), ["loaded"]);
    }

    #[test]
    fn the_deadline_stops_every_runaway_listener() {
        let started = std::time::Instant::now();
        let mut page = Page::from_source(
            &Fetcher::default(),
            ORIGIN,
            "<script>
                addEventListener('load', () => { for (;;) {} });
                addEventListener('load', () => { for (;;) {} });
                addEventListener('load', () => console.log('third'));
            </script>",
            ScriptClock::ManualVirtual(Duration::from_millis(100)),
        );
        page.drain_tasks();
        let runtime = page.runtime.as_mut().unwrap();
        assert!(runtime.execution_expired());
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(runtime.internal_errors(), 0);
    }

    #[test]
    fn baseline_detects_count_and_status_regressions() {
        let expected = read_expected("PASS test/a.html (3/3)\nFAIL test/b.html (1/3)\n").unwrap();
        let old = expected["test/a.html"];
        assert!(
            Counts {
                status: Status::Pass,
                passed: 2,
                total: 2
            }
            .regressed(old)
        );
        assert!(
            Counts {
                status: Status::Timeout,
                passed: 3,
                total: 4
            }
            .regressed(old)
        );
        assert!(
            Counts {
                status: Status::Fail,
                passed: 2,
                total: 3
            }
            .improved(Some(expected["test/b.html"]))
        );
        assert!(!old.improved(Some(old)));
    }
}
