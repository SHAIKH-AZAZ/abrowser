//! A loaded page: fetch, parse, style and lay out (very roughly Chromium's `RenderFrame`).

use std::cell::{OnceCell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use dom::{DOCUMENT, Document, NodeId};
use layout::{FontSystem, Fragment};
use net::{Code, Fetcher};
use script::{Host, Runtime, Target};
use style::ComputedStyle;

/// The interstitial's "Proceed" link. Only honoured on the interstitial itself: see
/// [`Page::proceed_target`].
const PROCEED: &str = "about:proceed";

const START_PAGE: &str = "<title>rustBrowser</title>
<body style='font-family: sans-serif; max-width: 600px; margin: 40px auto; padding: 0 16px'>
<h1>rustBrowser</h1>
<p>A browser engine in Rust, built stage by stage after Chromium.</p>
<p><a href='https://example.com'>example.com</a></p>
<h3>Keys</h3>
<p>Ctrl+L or click the bar: type a URL &middot; Enter: go &middot; Esc: cancel<br>
Alt+Left: back &middot; Ctrl+R or F5: reload<br>
Wheel, arrows, Page Up/Down, Space, Home, End: scroll</p>";

#[derive(Clone, Copy)]
pub enum ScriptClock {
    Virtual,
    ManualVirtual(Duration),
    Real(Instant),
}

pub struct Page {
    pub doc: Rc<RefCell<Document>>,
    pub runtime: Option<Runtime>,
    pub data: PageData,
}

pub struct PageData {
    /// The page's URL: after redirects if it loaded, as requested if it failed.
    pub url: String,
    fetcher: Fetcher,
    sheets: Vec<style::Stylesheet>,
    css: HashMap<String, Option<String>>,
    sheets_version: Option<u64>,
    /// Computed for the viewport last passed to [`Page::update_rendering`] (`@media`, `vw`).
    pub styles: Vec<Option<ComputedStyle>>,
    /// The laid-out root box, for the viewport last passed to [`Page::update_rendering`].
    pub root: Option<Fragment>,
    viewport: Option<(f32, f32)>,
    version: u64,
    display_list: OnceCell<Arc<paint::DisplayList>>,
    /// Set only by [`Page::load`] when this page is a certificate interstitial: the URL
    /// whose certificate failed (maybe a redirect hop of `url`). A field, not something
    /// in the HTML, so no web page can forge it.
    proceed: Option<String>,
}

impl Page {
    /// Load the built-in start page or a URL. Fetch failures become an error page.
    pub fn load(fetcher: &Fetcher, url: &str, clock: ScriptClock) -> Page {
        if url == "about:start" {
            return Page::from_html(fetcher, url, START_PAGE, None);
        }
        match Page::fetch(fetcher, url, clock) {
            Ok(page) => page,
            Err(e) => {
                let failed = e.url.clone().unwrap_or_else(|| url.to_string());
                let mut page = Page::from_html(fetcher, url, &error_page(&failed, &e), None);
                if e.code.is_cert() {
                    page.data.proceed = Some(failed);
                }
                page
            }
        }
    }

    pub fn fetch(fetcher: &Fetcher, url: &str, clock: ScriptClock) -> Result<Page, net::Error> {
        let response = fetcher.fetch_document(url)?;
        // TODO(spec): encoding sniffing; UTF-8 assumed for now.
        let html = String::from_utf8_lossy(&response.body);
        Ok(Page::from_source(fetcher, &response.url, &html, clock))
    }

    pub(crate) fn from_source(
        fetcher: &Fetcher,
        url: &str,
        html: &str,
        clock: ScriptClock,
    ) -> Page {
        let host = {
            let page_url = url.to_owned();
            let fetcher = fetcher.clone();
            Host {
                fetch: Box::new(move |url| {
                    // TODO(spec): apply the full script subresource fetch policy.
                    if !may_load(&page_url, url) {
                        return None;
                    }
                    let response = fetcher.fetch(url).ok()?;
                    (200..300)
                        .contains(&response.status)
                        .then(|| String::from_utf8_lossy(&response.body).into_owned())
                }),
            }
        };
        Page::from_html(fetcher, url, html, Some((host, clock)))
    }

    fn from_html(
        fetcher: &Fetcher,
        url: &str,
        html: &str,
        script: Option<(Host, ScriptClock)>,
    ) -> Page {
        let mut runtime = None;
        let script_clock = script.as_ref().map(|(_, clock)| *clock);
        let doc = if let Some((host, clock)) = script {
            let mut host = Some(host);
            let mut create_runtime = |doc: &Rc<RefCell<Document>>| {
                let mut runtime = Runtime::with_host(Rc::clone(doc), url, host.take().unwrap());
                match clock {
                    ScriptClock::Real(origin) => runtime.use_real_time(origin),
                    ScriptClock::ManualVirtual(limit) => runtime.limit_execution(limit),
                    ScriptClock::Virtual => {}
                }
                runtime
            };
            let doc = dom::parse_with_scripts(html, |doc, script| {
                let runtime = runtime.get_or_insert_with(|| create_runtime(doc));
                if !runtime.execution_expired() {
                    runtime.prepare(script);
                }
            });
            let runtime = runtime.get_or_insert_with(|| create_runtime(&doc));
            if !runtime.execution_expired() {
                runtime.run_deferred();
            }
            if !runtime.execution_expired() {
                runtime.fire(Target::Document, "DOMContentLoaded");
            }
            doc
        } else {
            Rc::new(RefCell::new(dom::parse(html)))
        };
        let mut page = Page {
            doc,
            runtime,
            data: PageData {
                url: url.to_owned(),
                fetcher: fetcher.clone(),
                sheets: Vec::new(),
                css: HashMap::new(),
                sheets_version: None,
                styles: Vec::new(),
                root: None,
                viewport: None,
                version: 0,
                display_list: OnceCell::new(),
                proceed: None,
            },
        };
        if let Some(runtime) = &mut page.runtime
            && !runtime.execution_expired()
        {
            // Linked stylesheets are the only remaining initial subresource load.
            page.data.load_stylesheets(&page.doc.borrow());
            runtime.complete_load();
            if matches!(script_clock, Some(ScriptClock::Virtual)) {
                drain_tasks(runtime, |_| false);
            }
        }
        page
    }

    /// Update rendering and report whether the viewport or DOM changed.
    pub fn update_rendering(&mut self, fonts: &mut FontSystem, viewport: (f32, f32)) -> bool {
        let doc = self.doc.borrow();
        let data = &mut self.data;
        if data.viewport == Some(viewport) && data.version == doc.version() {
            return false;
        }
        data.load_stylesheets(&doc);
        let device = style::Device {
            width: viewport.0,
            height: viewport.1,
        };
        data.styles = style::compute(&doc, &data.sheets, &device);
        data.root = layout::layout(&doc, &data.styles, fonts, viewport);
        data.display_list.take();
        data.viewport = Some(viewport);
        data.version = doc.version();
        true
    }

    /// Paint commands for the current layout, shared by rasterization and hit-testing.
    pub fn display_list(&self) -> Option<&Arc<paint::DisplayList>> {
        let data = &self.data;
        let root = data.root.as_ref()?;
        Some(
            data.display_list
                .get_or_init(|| Arc::new(paint::build(&self.doc.borrow(), &data.styles, root))),
        )
    }

    /// Height of the laid-out page, for scrolling.
    pub fn height(&self) -> f32 {
        self.data
            .root
            .as_ref()
            .map_or(0.0, |r| r.rect.y + r.rect.height)
    }

    /// The `<title>`, with white space collapsed.
    pub fn title(&self) -> Option<String> {
        let doc = self.doc.borrow();
        let title = doc
            .descendants(DOCUMENT)
            .find(|&n| doc.tag(n) == Some("title"))?;
        let text = doc.text_content(title);
        let words: Vec<&str> = text.split_whitespace().collect();
        (!words.is_empty()).then(|| words.join(" "))
    }

    /// The absolute URL of the link at page point (`x`, `y`), if any.
    pub fn link_at(
        &mut self,
        fonts: &mut FontSystem,
        viewport: (f32, f32),
        x: f32,
        y: f32,
    ) -> Option<String> {
        let node = self.hit_at(fonts, viewport, (x, y))?;
        self.link_url(self.anchor_from(node)?)
    }

    /// Dispatch the page click before following the original activation target.
    pub fn click_at(
        &mut self,
        fonts: &mut FontSystem,
        viewport: (f32, f32),
        point: (f32, f32),
        scroll_y: f32,
    ) -> Option<String> {
        let node = self.hit_at(fonts, viewport, point)?;
        let anchor = self.anchor_from(node);
        if let Some(runtime) = &mut self.runtime
            && !runtime.dispatch_click(node, point.0, point.1 - scroll_y)
        {
            return None;
        }
        // A listener may have removed the link; disconnected links don't navigate.
        let anchor = anchor.filter(|&a| self.doc.borrow().is_connected(a))?;
        self.link_url(anchor)
    }

    fn hit_at(
        &mut self,
        fonts: &mut FontSystem,
        viewport: (f32, f32),
        (x, y): (f32, f32),
    ) -> Option<NodeId> {
        self.update_rendering(fonts, viewport);
        let node = paint::hit_test(self.display_list()?, x, y)?;
        let doc = self.doc.borrow();
        // Text painted by a glyph targets its parent element for mouse input.
        Some(if matches!(doc.nodes[node].data, dom::NodeData::Text(_)) {
            doc.nodes[node].parent.unwrap_or(node)
        } else {
            node
        })
    }

    fn anchor_from(&self, node: NodeId) -> Option<NodeId> {
        let doc = self.doc.borrow();
        std::iter::successors(Some(node), |&n| doc.nodes[n].parent)
            .find(|&n| doc.tag(n) == Some("a") && doc.attr(n, "href").is_some())
    }

    fn link_url(&self, anchor: NodeId) -> Option<String> {
        let doc = self.doc.borrow();
        let href = doc.attr(anchor, "href")?.trim();
        // TODO(spec): scroll to `#fragment` targets and run `javascript:` URLs.
        if href.starts_with('#') {
            return None;
        }
        let url = net::resolve(&self.data.url, href)?;
        (!url.starts_with("javascript:") && may_load(&self.data.url, &url)).then_some(url)
    }

    pub fn drain_tasks(&mut self) {
        self.drain_tasks_until(|_| false);
    }

    pub(crate) fn drain_tasks_until(&mut self, stop: impl FnMut(&mut Runtime) -> bool) {
        if let Some(runtime) = &mut self.runtime {
            drain_tasks(runtime, stop);
        }
    }

    /// Clicking `link` on this page means "proceed past the certificate error": returns the
    /// URL whose host's certificate checks to turn off. Only the interstitial says so.
    pub fn proceed_target(&self, link: &str) -> Option<&str> {
        (link == PROCEED).then_some(self.data.proceed.as_deref())?
    }
}

impl PageData {
    fn load_stylesheets(&mut self, doc: &Document) {
        if self.sheets_version != Some(doc.sheets_version()) {
            self.sheets = style::author_sheets(doc, |href| {
                let css_url = net::resolve(&self.url, href)?;
                if !may_load(&self.url, &css_url) {
                    eprintln!("blocked: {} may not load {css_url}", self.url);
                    return None;
                }
                self.css
                    .entry(css_url.clone())
                    .or_insert_with(|| {
                        let response = self
                            .fetcher
                            .fetch(&css_url)
                            .inspect_err(|e| eprintln!("stylesheet {css_url}: {e}"))
                            .ok()?;
                        Some(String::from_utf8_lossy(&response.body).into_owned())
                    })
                    .clone()
            });
            self.sheets_version = Some(doc.sheets_version());
        }
    }
}

/// Only `file:` pages may load or open `file:` URLs, as in Chrome; typed URLs are not
/// subject to this.
pub fn may_load(page: &str, url: &str) -> bool {
    !net::is_file(url) || net::is_file(page)
}

fn drain_tasks(runtime: &mut Runtime, mut stop: impl FnMut(&mut Runtime) -> bool) {
    const TASK_LIMIT: usize = 10_000;
    const TIME_LIMIT: f64 = 60_000.0;

    if stop(runtime) || runtime.execution_expired() {
        return;
    }
    runtime.pump();
    let mut tasks = 0;
    while !stop(runtime)
        && let Some(deadline) = runtime.next_timer()
    {
        if tasks == TASK_LIMIT {
            runtime.warn("stopped after 10,000 timer tasks");
            break;
        }
        if deadline > TIME_LIMIT {
            runtime.warn("stopped after 60 s of virtual time");
            break;
        }
        runtime.run_timer(deadline);
        tasks += 1;
        if runtime.execution_expired() {
            break;
        }
        runtime.pump();
    }
}

/// What the user typed into the URL bar, as a URL.
pub fn fixup_url(input: &str) -> String {
    let input = input.trim();
    if input.contains("://")
        || input.starts_with('/')
        || input.starts_with('.')
        || input.starts_with("about:")
    {
        input.to_string()
    } else {
        format!("https://{input}")
    }
}

/// Chrome's error pages (`components/error_page`, `components/security_interstitials`),
/// in our own words: a heading per kind of failure, the reason, then the code.
fn error_page(url: &str, error: &net::Error) -> String {
    let escape = |s: &str| {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    };
    let host = escape(&net::host(url).unwrap_or_else(|| url.to_string()));
    let (heading, reason) = match error.code {
        Code::NameNotResolved => (
            "This site can't be reached",
            format!("The server IP address of <b>{host}</b> could not be found."),
        ),
        Code::ConnectionRefused => (
            "This site can't be reached",
            format!("<b>{host}</b> refused to connect."),
        ),
        Code::ConnectionReset | Code::ConnectionFailed => (
            "This site can't be reached",
            "The connection was interrupted.".into(),
        ),
        Code::TimedOut => (
            "This site can't be reached",
            format!("<b>{host}</b> took too long to respond."),
        ),
        Code::CertCommonNameInvalid => (
            "Your connection is not private",
            format!("The certificate of <b>{host}</b> was issued for a different name."),
        ),
        Code::CertDateInvalid => (
            "Your connection is not private",
            format!("The certificate of <b>{host}</b> has expired or is not valid yet."),
        ),
        Code::CertAuthorityInvalid => (
            "Your connection is not private",
            format!(
                "The certificate of <b>{host}</b> is not signed by an authority this browser trusts."
            ),
        ),
        code if code.is_cert() => (
            "Your connection is not private",
            format!("The certificate of <b>{host}</b> is not valid."),
        ),
        Code::SslProtocolError => (
            "This site can't provide a secure connection",
            format!("<b>{host}</b> sent an invalid response."),
        ),
        Code::TooManyRedirects => (
            "This page isn't working",
            format!("<b>{host}</b> redirected you too many times."),
        ),
        Code::FileNotFound => (
            "Your file couldn't be accessed",
            "It may have been moved, edited or deleted.".into(),
        ),
        _ => ("This page can't be opened", String::new()),
    };
    let proceed = if error.code.is_cert() {
        format!(
            "<p>Someone could be pretending to be {host} to read what you send it. \
             Go back unless you know why the certificate is wrong.</p>\
             <p><a href='{PROCEED}'>Proceed to {host} (unsafe)</a></p>"
        )
    } else {
        String::new()
    };
    format!(
        "<title>{heading}</title>\
         <body style='font-family: sans-serif; margin: 40px'>\
         <h1>{heading}</h1><p>{reason}</p>{proceed}\
         <p style='color: gray'>{}</p><p style='color: gray'>{}</p>",
        error.code.name(),
        escape(&error.detail)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ahem() -> FontSystem {
        let font = include_bytes!("../../../tests/fonts/Ahem.ttf").to_vec();
        layout::fonts_from_data(vec![font])
    }

    fn cert_error() -> net::Error {
        net::Error::new(Code::CertCommonNameInvalid, "not valid for name")
    }

    #[test]
    fn parser_blocks_for_classics_and_runs_deferred_after_parsing() {
        let url = "https://example.test/dir/index.html";
        let requests = Rc::new(RefCell::new(Vec::new()));
        let host = Host {
            fetch: Box::new({
                let requests = Rc::clone(&requests);
                move |url| {
                    requests.borrow_mut().push(url.to_owned());
                    Some(
                        match url.strip_prefix("https://example.test/dir/")? {
                            "blocking.js" => {
                                "console.log('external', document.getElementById('later') === null)"
                            }
                            "defer.js" => {
                                "console.log('defer', document.getElementById('later') !== null)"
                            }
                            "second.js" => "console.log('second defer')",
                            "async.js" => {
                                "console.log('async', document.getElementById('later') !== null)"
                            }
                            _ => return None,
                        }
                        .to_owned(),
                    )
                }
            }),
        };
        let html = r#"<!doctype html>
            <body><script defer async>
              console.log('inline', document.getElementById('later') === null);
              Promise.resolve().then(() => console.log('parser microtask'));
            </script>
            <script src="defer.js" defer></script>
            <script id="blocking" src="blocking.js"></script>
            <script src="async.js" async></script>
            <script src="second.js" defer></script>
            <script src="missing.js"></script>
            <script type="module" src="module.js"></script>
            <script type="module">console.log('module')</script>
            <script nomodule src="legacy.js"></script>
            <script type="text/plain" src="data.js"></script>
            <template><script src="template.js"></script></template>
            <p id="later"></p>
            <script type=" Application/X-JavaScript ">console.log('later', !!document.getElementById('later'))</script>
            <script language="JavaScript1.2">console.log('language')</script>
            <script>
              const inserted = document.createElement("script");
              inserted.textContent = "console.log('dynamic')";
              document.body.appendChild(inserted);
            </script>
        "#;
        let mut page = Page::from_html(
            &Fetcher::default(),
            url,
            html,
            Some((host, ScriptClock::Virtual)),
        );
        let runtime = page.runtime.as_mut().unwrap();
        let script = page.doc.borrow().get_element_by_id("blocking").unwrap();
        runtime.prepare(script);
        assert_eq!(
            *requests.borrow(),
            [
                "defer.js",
                "blocking.js",
                "async.js",
                "second.js",
                "missing.js"
            ]
            .map(|name| format!("https://example.test/dir/{name}"))
        );
        assert_eq!(
            runtime.take_console(),
            [
                "inline true",
                "parser microtask",
                "external true",
                "[error] Failed to load script: https://example.test/dir/missing.js",
                "[warn] module scripts are not supported: module.js",
                "[warn] module scripts are not supported: inline",
                "later true",
                "language",
                "defer true",
                "async true",
                "second defer",
            ]
        );
        assert_eq!(runtime.internal_errors(), 0);
    }

    #[test]
    fn lifecycle_events_follow_parser_deferred_scripts_and_ready_state() {
        let mut page = Page::from_html(
            &Fetcher::default(),
            "https://example.test/index.html",
            r#"
              <script>
                console.log('parser', document.readyState);
                window.addEventListener('DOMContentLoaded', event =>
                  console.log('ready', document.readyState, event.target === document,
                              event.bubbles, event.isTrusted));
                window.addEventListener('load', event =>
                  console.log('load', document.readyState, event.target === document,
                              event.currentTarget === window, event.bubbles, event.isTrusted));
                document.addEventListener('load', () => console.log('unexpected document load'));
              </script>
              <body onload="console.log('body handler', this === window)">
                <script defer src="deferred.js"></script>
                <script>setTimeout(() => console.log('timer', document.readyState), 0)</script>
            "#,
            Some((
                Host {
                    fetch: Box::new(|_| Some("console.log('defer', document.readyState)".into())),
                },
                ScriptClock::Virtual,
            )),
        );
        let runtime = page.runtime.as_mut().unwrap();
        assert_eq!(
            runtime.take_console(),
            [
                "parser loading",
                "defer interactive",
                "ready interactive true true true",
                "load complete true true false true",
                "body handler true",
                "timer complete",
            ]
        );
        assert_eq!(runtime.internal_errors(), 0);
    }

    #[test]
    fn todo_clicks_update_dom_and_rendering_without_navigating() {
        let mut page = Page::from_html(
            &Fetcher::default(),
            "https://example.test/todo.html",
            include_str!("../../../tests/pages/todo.html"),
            Some((
                Host {
                    fetch: Box::new(|_| None),
                },
                ScriptClock::Virtual,
            )),
        );
        let viewport = (800.0, 600.0);
        let mut fonts = ahem();
        // Add twice, mark Item 1 done, remove Item 2, and click the canceled link.
        let counter = page.doc.borrow().get_element_by_id("counter").unwrap();
        for (point, expected) in [
            ((5.0, 5.0), "3 left"),
            ((5.0, 5.0), "4 left"),
            ((85.0, 65.0), "3 left"),
            ((155.0, 85.0), "2 left"),
            ((5.0, 45.0), "2 left"),
        ] {
            assert_eq!(page.click_at(&mut fonts, viewport, point, 0.0), None);
            page.drain_tasks();
            assert_eq!(page.doc.borrow().text_content(counter), expected);
        }
        page.update_rendering(&mut fonts, viewport);
        let doc = page.doc.borrow();
        let items = doc.get_element_by_id("items").unwrap();
        let labels = doc.nodes[items]
            .children
            .iter()
            .copied()
            .filter(|&id| doc.tag(id) == Some("li"))
            .map(|id| doc.nodes[id].children[0])
            .collect::<Vec<_>>();
        assert_eq!(
            labels
                .iter()
                .map(|&id| doc.text_content(id))
                .collect::<Vec<_>>(),
            ["Item 1", "Item 3", "Item 4"]
        );
        let first_label = labels[0];
        assert_eq!(doc.attr(first_label, "class"), Some("label done"));
        let style = page.data.styles[first_label].as_ref().unwrap();
        assert!(style.text_decoration.line_through);
        assert_eq!(
            style.color,
            style::Rgba {
                r: 128,
                g: 128,
                b: 128,
                a: 255
            }
        );
        let dump = layout::dump(&doc, page.data.root.as_ref().unwrap());
        for text in ["Item 1", "Item 3", "Item 4", "2 left", "Stay here"] {
            assert!(dump.contains(text), "{dump}");
        }
        assert!(!dump.contains("Item 2"), "{dump}");
        let mut pixmap = tiny_skia::Pixmap::new(280, 160).unwrap();
        pixmap.fill(tiny_skia::Color::WHITE);
        paint::raster(
            page.display_list().unwrap(),
            &mut pixmap,
            &mut fonts,
            (0.0, 0.0),
        );
        let snapshot = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/pages/todo-clicked.png"
        );
        if std::env::var_os("UPDATE_SNAPSHOTS").is_some() {
            pixmap.save_png(snapshot).unwrap();
        } else {
            let expected = tiny_skia::Pixmap::load_png(snapshot).unwrap();
            assert!(
                pixmap == expected,
                "clicked todo pixels differ from {snapshot}"
            );
        }
        let runtime = page.runtime.as_mut().unwrap();
        assert_eq!(runtime.take_console(), ["link prevented"]);
        assert_eq!(runtime.internal_errors(), 0);
    }

    #[test]
    fn layout_dump_sees_script_and_timer_dom_mutations() {
        let fetcher = Fetcher::default();
        let url = concat!(
            "file://",
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/scripts.html"
        );
        let mut page = Page::fetch(&fetcher, url, ScriptClock::Virtual).unwrap();
        page.update_rendering(&mut ahem(), (800.0, 600.0));
        let doc = page.doc.borrow();
        let dump = layout::dump(&doc, page.data.root.as_ref().unwrap());
        assert!(dump.contains("line 0,0 70x10 \"Updated\""), "{dump}");
        assert!(dump.contains("line 0,10 50x10 \"Added\""), "{dump}");
        assert_eq!(page.runtime.as_ref().unwrap().internal_errors(), 0);
    }

    #[test]
    fn hit_testing_restyles_and_rebuilds_paint_after_dom_mutation() {
        let mut page = Page::from_html(
            &Fetcher::default(),
            "https://example.test/",
            "<body style='margin:0; font:10px/1 Ahem'><a href=/next>text</a>",
            Some((
                Host {
                    fetch: Box::new(|_| None),
                },
                ScriptClock::Virtual,
            )),
        );
        let mut fonts = ahem();
        let viewport = (800.0, 600.0);
        assert!(page.link_at(&mut fonts, viewport, 5.0, 5.0).is_some());
        let runtime = page.runtime.as_mut().unwrap();
        runtime
            .run_classic(
                "document.querySelector('a').setAttribute('style', 'margin-left:50px')",
                "https://example.test/",
            )
            .unwrap();
        assert_eq!(runtime.internal_errors(), 0);
        assert_eq!(page.link_at(&mut fonts, viewport, 5.0, 5.0), None);
        assert_eq!(
            page.link_at(&mut fonts, viewport, 55.0, 5.0).as_deref(),
            Some("https://example.test/next")
        );
    }

    #[test]
    fn stylesheet_rebuild_uses_cached_external_css() {
        let path =
            std::env::temp_dir().join(format!("rustbrowser-sheet-{}.css", std::process::id()));
        std::fs::write(&path, "p { color: rgb(13, 0, 0) }").unwrap();
        let href = net::resolve(path.to_str().unwrap(), "").unwrap();
        let html = format!("<link id=sheet rel=stylesheet media=print href='{href}'><p id=text>x");
        let mut page = Page::from_html(&Fetcher::default(), "file:///page.html", &html, None);
        let viewport = (800.0, 600.0);
        let mut fonts = ahem();
        page.update_rendering(&mut fonts, viewport);
        std::fs::remove_file(path).unwrap();

        let mut doc = page.doc.borrow_mut();
        let p = doc.get_element_by_id("text").unwrap();
        let sheet = doc.get_element_by_id("sheet").unwrap();
        assert_ne!(page.data.styles[p].as_ref().unwrap().color.r, 13);
        doc.set_attribute(sheet, "media", "screen").unwrap();
        drop(doc);
        page.update_rendering(&mut fonts, viewport);
        assert_eq!(page.data.styles[p].as_ref().unwrap().color.r, 13);
    }

    #[test]
    fn web_pages_cannot_load_or_open_file_urls() {
        let path =
            std::env::temp_dir().join(format!("rustbrowser-local-{}.css", std::process::id()));
        std::fs::write(&path, "p { color: rgb(13, 0, 0) }").unwrap();
        let href = net::resolve(path.to_str().unwrap(), "").unwrap();
        let html = format!(
            "<link rel=stylesheet href='{href}'><body style=margin:0><a href='{href}' style='display:block'>x</a><p id=p>p"
        );
        let mut fonts = ahem();
        let viewport = (800.0, 600.0);
        let mut results = Vec::new();
        for url in ["https://example.test/", "file:///page.html"] {
            let mut page = Page::from_html(&Fetcher::default(), url, &html, None);
            page.update_rendering(&mut fonts, viewport);
            let p = page.doc.borrow().get_element_by_id("p").unwrap();
            let red = page.data.styles[p].as_ref().unwrap().color.r;
            let link = page.click_at(&mut fonts, viewport, (2.0, 2.0), 0.0);
            results.push((red == 13, link.is_some()));
        }
        std::fs::remove_file(path).unwrap();
        assert_eq!(results, [(false, false), (true, true)]);
        assert!(may_load("about:start", "https://example.test/"));
        assert!(!may_load("https://example.test/", "file:///etc/passwd"));
        assert!(!may_load("https://example.test/", "/etc/passwd"));
        assert!(!may_load("https://example.test/", "FILE:///etc/passwd"));
        assert!(!may_load("about:start", "/etc/passwd"));
        assert!(may_load("/tmp/a.html", "file:///tmp/b.css"));
    }

    #[test]
    fn a_link_removed_by_its_click_listener_does_not_navigate() {
        let html = "<body style=margin:0><a id=a href=/next style='display:block'>go</a><script>
            const a = document.getElementById('a');
            a.addEventListener('click', () => a.parentNode.removeChild(a));
        </script>";
        let mut page = Page::from_html(
            &Fetcher::default(),
            "https://example.test/",
            html,
            Some((
                Host {
                    fetch: Box::new(|_| None),
                },
                ScriptClock::Virtual,
            )),
        );
        let mut fonts = ahem();
        assert_eq!(
            page.click_at(&mut fonts, (800.0, 600.0), (2.0, 2.0), 0.0),
            None
        );
        assert!(page.doc.borrow().get_element_by_id("a").is_none());
        assert_eq!(page.runtime.as_ref().unwrap().internal_errors(), 0);
    }

    #[test]
    fn scripts_cannot_make_the_parser_build_a_cycle() {
        let html = "<div id=ca><b><p id=fb>x<script>const fb = document.getElementById('fb'); document.body.appendChild(fb); fb.appendChild(document.getElementById('ca'))</script></b>\
                    <i>after</i><script>console.log('second script ran')</script>";
        let mut page = Page::from_html(
            &Fetcher::default(),
            "https://example.test/",
            html,
            Some((
                Host {
                    fetch: Box::new(|_| None),
                },
                ScriptClock::Virtual,
            )),
        );
        let doc = page.doc.borrow();
        for id in 0..doc.nodes.len() {
            let steps = std::iter::successors(Some(id), |&n| doc.nodes[n].parent)
                .take(doc.nodes.len() + 1)
                .count();
            assert!(steps <= doc.nodes.len(), "node {id} is in a cycle");
        }
        drop(doc);
        // Where the second script lands is the parser's business; it must not throw or hang.
        let runtime = page.runtime.as_mut().unwrap();
        let console = runtime.take_console();
        assert!(
            !console.iter().any(|l| l.contains("Uncaught")),
            "{console:?}"
        );
        assert_eq!(runtime.internal_errors(), 0);
    }

    #[test]
    fn headless_drain_enforces_both_limits() {
        for (source, expected) in [
            (
                "let count = 0; setInterval(() => ++count);",
                "[warn] stopped after 10,000 timer tasks",
            ),
            (
                "setTimeout(() => console.log('too late'), 60001);",
                "[warn] stopped after 60 s of virtual time",
            ),
        ] {
            let mut runtime = Runtime::new(Rc::new(RefCell::new(dom::parse(""))));
            runtime.run_classic(source, "").unwrap();
            drain_tasks(&mut runtime, |_| false);
            assert_eq!(runtime.take_console(), [expected]);
            if source.starts_with("let count") {
                runtime.run_classic("console.log(count)", "").unwrap();
                assert_eq!(runtime.take_console(), ["10000"]);
            }
            assert_eq!(runtime.internal_errors(), 0);
        }
    }

    #[test]
    fn link_at_resolves_the_link_under_a_point() {
        let html = "<body style='margin:0; font-size:10px'>\
                    <p style='margin:0'>aa <a href='/next'><b>bb</b></a> <a href='#top'>cc</a>";
        let mut page = Page::from_html(
            &Fetcher::default(),
            "https://example.com/dir/page",
            html,
            None,
        );
        let mut fonts = ahem();
        let viewport = (800.0, 600.0);
        // Ahem glyphs are 10px squares: "aa " is x 0..30, "bb" 30..50, " cc" 50..80.
        assert_eq!(
            page.link_at(&mut fonts, viewport, 35.0, 5.0).as_deref(),
            Some("https://example.com/next")
        );
        assert_eq!(
            page.link_at(&mut fonts, viewport, 5.0, 5.0),
            None,
            "plain text"
        );
        assert_eq!(
            page.link_at(&mut fonts, viewport, 65.0, 5.0),
            None,
            "#fragment links stay on the page"
        );
    }

    #[test]
    fn title_and_error_pages() {
        let fetcher = Fetcher::default();
        let page = Page::from_html(&fetcher, "x", "<title>\n  Hello   world </title>", None);
        assert_eq!(page.title().as_deref(), Some("Hello world"));
        let page = Page::load(&fetcher, "/no/such/<file>", ScriptClock::Virtual);
        assert!(page.runtime.is_none());
        assert_eq!(
            page.title().as_deref(),
            Some("Your file couldn't be accessed")
        );
        let text = page.doc.borrow().text_content(DOCUMENT);
        assert!(text.contains("ERR_FILE_NOT_FOUND"), "{text}");
        let refused = net::Error::new(Code::ConnectionRefused, "x");
        let page = Page::from_html(&fetcher, "x", &error_page("/a<b>", &refused), None);
        let text = page.doc.borrow().text_content(DOCUMENT);
        assert!(
            text.contains("/a<b> refused"),
            "shown as text, not markup: {text}"
        );

        let html = error_page("https://bad.test/x", &cert_error());
        let page = Page::from_html(&fetcher, "x", &html, None);
        let text = page.doc.borrow().text_content(DOCUMENT);
        assert!(text.contains("Proceed to bad.test (unsafe)"), "{text}");
        assert!(text.contains("ERR_CERT_COMMON_NAME_INVALID"), "{text}");
    }

    #[test]
    fn only_the_interstitial_can_proceed() {
        let fetcher = Fetcher::default();
        // A web page carrying the same link must not add a certificate exception.
        let forged = format!("<a href='{PROCEED}'>Proceed</a>");
        let page = Page::from_html(&fetcher, "https://evil.test/", &forged, None);
        assert_eq!(page.proceed_target(PROCEED), None);
        // Nor may a page that failed for any other reason.
        let page = Page::load(&fetcher, "/no/such/file", ScriptClock::Virtual);
        assert_eq!(page.proceed_target(PROCEED), None);

        let url = "https://bad-cert.test/";
        let mut page = Page::from_html(&fetcher, url, &error_page(url, &cert_error()), None);
        page.data.proceed = Some(url.into()); // as `Page::load` sets it
        assert_eq!(page.proceed_target(PROCEED), Some(url));
        assert_eq!(page.proceed_target("https://elsewhere.test/"), None);
    }

    #[test]
    fn resizing_restyles_for_media_queries() {
        let html = "<style>p { color: rgb(1, 1, 1) } \
                    @media (max-width: 600px) { p { color: rgb(2, 2, 2) } }</style><p id=t>x";
        let mut page = Page::from_html(&Fetcher::default(), "x", html, None);
        let p = page.doc.borrow().get_element_by_id("t").unwrap();
        let color = |page: &Page| page.data.styles[p].as_ref().unwrap().color.r;
        let mut fonts = ahem();
        page.update_rendering(&mut fonts, (1000.0, 600.0));
        assert_eq!(color(&page), 1);
        page.update_rendering(&mut fonts, (500.0, 600.0));
        assert_eq!(color(&page), 2);
    }

    #[test]
    fn display_list_reuses_layout_and_refreshes_on_resize() {
        let html =
            "<body style='margin:0'><a href=/x style='margin-left:50vw;background:red'>text</a>";
        let mut page = Page::from_html(&Fetcher::default(), "http://x/", html, None);
        let mut fonts = ahem();

        page.update_rendering(&mut fonts, (800.0, 600.0));
        let first = page.display_list().unwrap().items.as_ptr();
        assert_eq!(
            page.link_at(&mut fonts, (800.0, 600.0), 405.0, 5.0)
                .as_deref(),
            Some("http://x/x")
        );

        page.update_rendering(&mut fonts, (800.0, 600.0));
        assert_eq!(page.display_list().unwrap().items.as_ptr(), first);

        page.update_rendering(&mut fonts, (400.0, 600.0));
        assert_eq!(
            page.link_at(&mut fonts, (400.0, 600.0), 205.0, 5.0)
                .as_deref(),
            Some("http://x/x")
        );
        assert_eq!(page.link_at(&mut fonts, (400.0, 600.0), 405.0, 5.0), None);
    }

    #[test]
    fn a_hidden_overlay_does_not_take_clicks() {
        let html = "<body style='margin: 0; font-size: 10px'><a href=/under>link</a>\
                    <nav style='position: fixed; inset: 0; visibility: hidden; background: white'>\
                    <a href=/menu>menu</a></nav>";
        let mut page = Page::from_html(&Fetcher::default(), "http://x/", html, None);
        assert_eq!(
            page.link_at(&mut ahem(), (800.0, 600.0), 5.0, 5.0)
                .as_deref(),
            Some("http://x/under")
        );
    }

    #[test]
    fn fixup_url_adds_a_scheme() {
        assert_eq!(fixup_url("about:crash"), "about:crash");
        assert_eq!(fixup_url(" example.com "), "https://example.com");
        assert_eq!(fixup_url("http://a.b/c"), "http://a.b/c");
        assert_eq!(fixup_url("file:///tmp/x.html"), "file:///tmp/x.html");
        assert_eq!(fixup_url("/tmp/x.html"), "/tmp/x.html");
    }
}
