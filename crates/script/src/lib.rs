//! Classic script execution, browser console output and DOM bindings.

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;
use std::time::{Duration, Instant};

use dom::{Document, NodeId};

mod v8;

/// Start the script engine and its threads now rather than with the first page. A sandboxed
/// renderer does this before installing its system call filter, so the engine's start-up
/// needn't be allowed by it.
pub fn init() {
    v8::init();
}

type FetchScript = dyn FnMut(&str) -> Option<String>;

pub struct Host {
    /// Fetch script source from an absolute URL.
    pub fetch: Box<FetchScript>,
}

/// A target for a trusted event fired by the host.
#[derive(Clone, Copy)]
pub enum Target {
    Window,
    Document,
    Node(NodeId),
}

pub struct TestReport {
    pub status: u32,
    pub message: String,
    pub allow_uncaught: bool,
    pub single_test: bool,
    pub subtests: Vec<Subtest>,
}

pub struct Subtest {
    pub name: String,
    pub status: u32,
    pub message: String,
}

/// A JavaScript isolate and its persistent page context.
pub struct Runtime {
    engine: v8::Runtime,
    document: Rc<RefCell<Document>>,
    base_url: String,
    host: Host,
    started: HashSet<NodeId>,
    deferred: Vec<(String, String)>,
}

impl Runtime {
    /// Create a runtime on the current thread for the shared page document.
    pub fn new(document: Rc<RefCell<Document>>) -> Runtime {
        Self::with_host(
            document,
            "",
            Host {
                fetch: Box::new(|_| None),
            },
        )
    }

    /// Create a runtime that can prepare and fetch scripts for this page.
    pub fn with_host(document: Rc<RefCell<Document>>, base_url: &str, host: Host) -> Self {
        Self {
            engine: v8::Runtime::new(Rc::clone(&document)),
            document,
            base_url: base_url.to_owned(),
            host,
            started: HashSet::new(),
            deferred: Vec::new(),
        }
    }

    /// Prepare a parser-inserted script and run it if it blocks the parser.
    /// TODO(spec): prepare scripts inserted by DOM mutations.
    pub fn prepare(&mut self, script: NodeId) {
        self.engine.sync_handlers();
        if self.started.contains(&script) {
            return;
        }
        let (src, deferred, inline) = {
            let doc = self.document.borrow();
            // Template contents live in disconnected fragments.
            if doc.nodes.get(script).is_none()
                || doc.tag(script) != Some("script")
                || !doc.is_html_element(script)
                || !doc.is_connected(script)
                || doc.attr(script, "nomodule").is_some()
            {
                return;
            }
            let attr = |name| doc.attr(script, name);
            let kind = match (attr("type"), attr("language")) {
                (Some(""), _) | (None, None | Some("")) => "text/javascript".to_owned(),
                (Some(kind), _) => kind.to_ascii_lowercase(),
                (None, Some(language)) => format!("text/{}", language.to_ascii_lowercase()),
            };
            let src = attr("src");
            if kind == "module" {
                // TODO(spec): module scripts and their dependency graphs.
                self.engine.log(format!(
                    "[warn] module scripts are not supported: {}",
                    src.unwrap_or("inline"),
                ));
                self.started.insert(script);
                return;
            }
            let mime = if attr("type").is_some() {
                kind.trim_ascii()
            } else {
                &kind
            };
            if !is_javascript_mime_type(mime) {
                return;
            }
            let inline = src.is_none().then(|| doc.text_content(script));
            // TODO(spec): async scripts run as soon as fetched, even during parsing.
            let deferred = src.is_some() && (attr("defer").is_some() || attr("async").is_some());
            (src.map(str::to_owned), deferred, inline)
        };
        self.started.insert(script);
        let (source, url) = if let Some(src) = src {
            // TODO(spec): use the document base URL when <base href> is supported.
            let url = net::resolve(&self.base_url, &src);
            if let Some(url) = &url
                && !src.trim_ascii().is_empty()
                && let Some(source) = (self.host.fetch)(url)
            {
                (source, url.clone())
            } else {
                let url = url.unwrap_or(src);
                self.engine
                    .log(format!("[error] Failed to load script: {url}"));
                return;
            }
        } else {
            (inline.unwrap(), self.base_url.clone())
        };
        if deferred {
            self.deferred.push((source, url));
        } else {
            let _ = self.run_classic(&source, &url);
        }
    }

    /// Run queued external scripts after the parser finishes.
    pub fn run_deferred(&mut self) {
        self.engine.sync_handlers();
        self.engine.set_ready_state("interactive");
        for (source, url) in std::mem::take(&mut self.deferred) {
            let _ = self.run_classic(&source, &url);
        }
    }

    /// Complete the initial document load before firing the window's load event.
    pub fn complete_load(&mut self) {
        self.engine.set_ready_state("complete");
        self.fire(Target::Window, "load");
    }

    /// Dispatch a trusted primary-button click and return whether it was uncanceled.
    pub fn dispatch_click(&mut self, target: NodeId, x: f32, y: f32) -> bool {
        self.engine.dispatch_click(target, x, y)
    }

    /// Dispatch a simple trusted event. DOMContentLoaded bubbles.
    pub fn fire(&mut self, target: Target, kind: &str) {
        self.engine.fire(target, kind);
    }

    /// Run a classic script with `url` as its resource name.
    /// Log uncaught exceptions as `Uncaught <message>` and return the message.
    pub fn run_classic(&mut self, source: &str, url: &str) -> Result<(), String> {
        self.engine.run_classic(source, url)
    }

    /// Drain V8 tasks and microtasks.
    pub fn pump(&mut self) {
        self.engine.pump();
    }

    /// Use elapsed time for timer scheduling and performance.now() in the window.
    pub fn use_real_time(&mut self, origin: Instant) {
        self.engine.use_real_time(origin);
    }

    /// Bound JavaScript execution independently of the page's timer clock.
    pub fn limit_execution(&mut self, duration: Duration) {
        self.engine.limit_execution(duration);
    }

    pub fn execution_expired(&self) -> bool {
        self.engine.execution_expired()
    }

    /// Milliseconds on the current timer clock.
    pub fn now(&self) -> f64 {
        self.engine.now()
    }

    /// Earliest timer deadline in milliseconds on the host's clock.
    pub fn next_timer(&self) -> Option<f64> {
        self.engine.next_timer()
    }

    /// Run one due task at `now` (milliseconds), for event loops with a task budget.
    pub fn run_timer(&mut self, now: f64) -> bool {
        self.engine.run_timer(now, &self.base_url)
    }

    /// Run due timers in deadline and ID order, with a microtask checkpoint per task.
    pub fn run_timers(&mut self, now: f64) -> usize {
        let mut count = 0;
        while self.run_timer(now) {
            count += 1;
        }
        count
    }

    /// Record a warning from the host in the page console.
    pub fn warn(&mut self, message: &str) {
        self.engine.log(format!("[warn] {message}"));
    }

    /// Number of native callback panics caught by this runtime.
    pub fn internal_errors(&self) -> usize {
        self.engine.internal_errors()
    }

    /// Drain console lines, oldest first.
    pub fn take_console(&mut self) -> Vec<String> {
        self.engine.take_console()
    }

    /// Decode a test harness console payload without evaluating it as a script.
    pub fn parse_test_report(&mut self, json: &str) -> Option<TestReport> {
        self.engine.parse_test_report(json)
    }
}

// MIME Sniffing §4.6, JavaScript MIME type essence match.
fn is_javascript_mime_type(kind: &str) -> bool {
    matches!(
        kind,
        "application/ecmascript"
            | "application/javascript"
            | "application/x-ecmascript"
            | "application/x-javascript"
            | "text/ecmascript"
            | "text/javascript"
            | "text/javascript1.0"
            | "text/javascript1.1"
            | "text/javascript1.2"
            | "text/javascript1.3"
            | "text/javascript1.4"
            | "text/javascript1.5"
            | "text/jscript"
            | "text/livescript"
            | "text/x-ecmascript"
            | "text/x-javascript"
    )
}

#[cfg(test)]
mod tests;
