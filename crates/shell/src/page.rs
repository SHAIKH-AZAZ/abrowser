//! A loaded page: fetch, parse, style and lay out (very roughly Chromium's `RenderFrame`).

use std::cell::OnceCell;

use dom::{DOCUMENT, Document};
use layout::{FontSystem, Fragment};
use net::{Code, Fetcher};
use style::ComputedStyle;

/// The interstitial's "Proceed" link. Only honoured on the interstitial itself: see
/// [`Page::proceed_target`].
const PROCEED: &str = "about:proceed";

pub struct Page {
    /// The page's URL: after redirects if it loaded, as requested if it failed.
    pub url: String,
    pub doc: Document,
    sheets: Vec<style::Stylesheet>,
    /// Computed for the viewport last passed to [`Page::layout`] (`@media`, `vw`).
    pub styles: Vec<Option<ComputedStyle>>,
    /// The laid-out root box, for the viewport last passed to [`Page::layout`].
    pub root: Option<Fragment>,
    viewport: Option<(f32, f32)>,
    display_list: OnceCell<paint::DisplayList>,
    /// Set only by [`Page::load`] when this page is a certificate interstitial: the URL
    /// whose certificate failed (maybe a redirect hop of `url`). A field, not something
    /// in the HTML, so no web page can forge it.
    proceed: Option<String>,
}

impl Page {
    /// Fetch and parse `url`. Failures become an error page, as in any browser.
    pub fn load(fetcher: &Fetcher, url: &str) -> Page {
        match Page::fetch(fetcher, url) {
            Ok(page) => page,
            Err(e) => {
                let failed = e.url.clone().unwrap_or_else(|| url.to_string());
                let mut page = Page::from_html(fetcher, url, &error_page(&failed, &e));
                if e.code.is_cert() {
                    page.proceed = Some(failed);
                }
                page
            }
        }
    }

    pub fn fetch(fetcher: &Fetcher, url: &str) -> Result<Page, net::Error> {
        let response = fetcher.fetch(url)?;
        // TODO(spec): encoding sniffing; UTF-8 assumed for now.
        let html = String::from_utf8_lossy(&response.body);
        Ok(Page::from_html(fetcher, &response.url, &html))
    }

    pub fn from_html(fetcher: &Fetcher, url: &str, html: &str) -> Page {
        let doc = dom::parse(html);
        let sheets = style::author_sheets(&doc, |href| {
            let css_url = net::resolve(url, href)?;
            let css = fetcher
                .fetch(&css_url)
                .inspect_err(|e| eprintln!("stylesheet {css_url}: {e}"))
                .ok()?;
            Some(String::from_utf8_lossy(&css.body).into_owned())
        });
        Page {
            url: url.to_string(),
            doc,
            sheets,
            styles: Vec::new(),
            root: None,
            viewport: None,
            display_list: OnceCell::new(),
            proceed: None,
        }
    }

    /// Style and lay out for a `viewport` (width, height), unless already done for it.
    pub fn layout(&mut self, fonts: &mut FontSystem, viewport: (f32, f32)) {
        if self.viewport != Some(viewport) {
            let device = style::Device {
                width: viewport.0,
                height: viewport.1,
            };
            // TODO(perf): restyle only when the set of matching media queries changes.
            self.styles = style::compute(&self.doc, &self.sheets, &device);
            self.root = layout::layout(&self.doc, &self.styles, fonts, viewport);
            self.display_list.take();
            self.viewport = Some(viewport);
        }
    }

    /// Paint commands for the current layout, shared by rasterization and hit-testing.
    pub fn display_list(&self) -> Option<&paint::DisplayList> {
        let root = self.root.as_ref()?;
        Some(
            self.display_list
                .get_or_init(|| paint::build(&self.doc, &self.styles, root)),
        )
    }

    /// Height of the laid-out page, for scrolling.
    pub fn height(&self) -> f32 {
        self.root.as_ref().map_or(0.0, |r| r.rect.y + r.rect.height)
    }

    /// The `<title>`, with white space collapsed.
    pub fn title(&self) -> Option<String> {
        let title = self
            .doc
            .descendants(DOCUMENT)
            .find(|&n| self.doc.tag(n) == Some("title"))?;
        let text = self.doc.text_content(title);
        let words: Vec<&str> = text.split_whitespace().collect();
        (!words.is_empty()).then(|| words.join(" "))
    }

    /// The absolute URL of the link at page point (`x`, `y`), if any.
    pub fn link_at(&self, x: f32, y: f32) -> Option<String> {
        let node = paint::hit_test(self.display_list()?, x, y)?;
        let link = std::iter::successors(Some(node), |&n| self.doc.nodes[n].parent)
            .find(|&n| self.doc.tag(n) == Some("a") && self.doc.attr(n, "href").is_some())?;
        let href = self.doc.attr(link, "href")?.trim();
        // TODO(spec): scroll to `#fragment` targets; run `javascript:` once there is JS.
        if href.starts_with('#') || href.starts_with("javascript:") {
            return None;
        }
        net::resolve(&self.url, href)
    }

    /// Clicking `link` on this page means "proceed past the certificate error": returns the
    /// URL whose host's certificate checks to turn off. Only the interstitial says so.
    pub fn proceed_target(&self, link: &str) -> Option<&str> {
        (link == PROCEED).then_some(self.proceed.as_deref())?
    }
}

/// What the user typed into the URL bar, as a URL.
pub fn fixup_url(input: &str) -> String {
    let input = input.trim();
    if input.contains("://") || input.starts_with('/') || input.starts_with('.') {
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
    fn link_at_resolves_the_link_under_a_point() {
        let html = "<body style='margin:0; font-size:10px'>\
                    <p style='margin:0'>aa <a href='/next'><b>bb</b></a> <a href='#top'>cc</a>";
        let mut page = Page::from_html(&Fetcher::default(), "https://example.com/dir/page", html);
        page.layout(&mut ahem(), (800.0, 600.0));
        // Ahem glyphs are 10px squares: "aa " is x 0..30, "bb" 30..50, " cc" 50..80.
        assert_eq!(
            page.link_at(35.0, 5.0).as_deref(),
            Some("https://example.com/next")
        );
        assert_eq!(page.link_at(5.0, 5.0), None, "plain text");
        assert_eq!(
            page.link_at(65.0, 5.0),
            None,
            "#fragment links stay on the page"
        );
    }

    #[test]
    fn title_and_error_pages() {
        let fetcher = Fetcher::default();
        let page = Page::from_html(&fetcher, "x", "<title>\n  Hello   world </title>");
        assert_eq!(page.title().as_deref(), Some("Hello world"));
        let page = Page::load(&fetcher, "/no/such/<file>");
        assert_eq!(
            page.title().as_deref(),
            Some("Your file couldn't be accessed")
        );
        let text = page.doc.text_content(DOCUMENT);
        assert!(text.contains("ERR_FILE_NOT_FOUND"), "{text}");
        let refused = net::Error::new(Code::ConnectionRefused, "x");
        let page = Page::from_html(&fetcher, "x", &error_page("/a<b>", &refused));
        let text = page.doc.text_content(DOCUMENT);
        assert!(
            text.contains("/a<b> refused"),
            "shown as text, not markup: {text}"
        );

        let html = error_page("https://bad.test/x", &cert_error());
        let page = Page::from_html(&fetcher, "x", &html);
        let text = page.doc.text_content(DOCUMENT);
        assert!(text.contains("Proceed to bad.test (unsafe)"), "{text}");
        assert!(text.contains("ERR_CERT_COMMON_NAME_INVALID"), "{text}");
    }

    #[test]
    fn only_the_interstitial_can_proceed() {
        let fetcher = Fetcher::default();
        // A web page carrying the same link must not add a certificate exception.
        let forged = format!("<a href='{PROCEED}'>Proceed</a>");
        let page = Page::from_html(&fetcher, "https://evil.test/", &forged);
        assert_eq!(page.proceed_target(PROCEED), None);
        // Nor may a page that failed for any other reason.
        let page = Page::load(&fetcher, "/no/such/file");
        assert_eq!(page.proceed_target(PROCEED), None);

        let url = "https://bad-cert.test/";
        let mut page = Page::from_html(&fetcher, url, &error_page(url, &cert_error()));
        page.proceed = Some(url.into()); // as `Page::load` sets it
        assert_eq!(page.proceed_target(PROCEED), Some(url));
        assert_eq!(page.proceed_target("https://elsewhere.test/"), None);
    }

    #[test]
    fn resizing_restyles_for_media_queries() {
        let html = "<style>p { color: rgb(1, 1, 1) } \
                    @media (max-width: 600px) { p { color: rgb(2, 2, 2) } }</style><p id=t>x";
        let mut page = Page::from_html(&Fetcher::default(), "x", html);
        let p = page
            .doc
            .descendants(DOCUMENT)
            .find(|&n| page.doc.tag(n) == Some("p"))
            .unwrap();
        let color = |page: &Page| page.styles[p].as_ref().unwrap().color.r;
        let mut fonts = ahem();
        page.layout(&mut fonts, (1000.0, 600.0));
        assert_eq!(color(&page), 1);
        page.layout(&mut fonts, (500.0, 600.0));
        assert_eq!(color(&page), 2);
    }

    #[test]
    fn display_list_reuses_layout_and_refreshes_on_resize() {
        let html =
            "<body style='margin:0'><a href=/x style='margin-left:50vw;background:red'>text</a>";
        let mut page = Page::from_html(&Fetcher::default(), "http://x/", html);
        let mut fonts = ahem();

        page.layout(&mut fonts, (800.0, 600.0));
        let first = page.display_list().unwrap().items.as_ptr();
        assert_eq!(page.link_at(405.0, 5.0).as_deref(), Some("http://x/x"));

        page.layout(&mut fonts, (800.0, 600.0));
        assert_eq!(page.display_list().unwrap().items.as_ptr(), first);

        page.layout(&mut fonts, (400.0, 600.0));
        assert_eq!(page.link_at(205.0, 5.0).as_deref(), Some("http://x/x"));
        assert_eq!(page.link_at(405.0, 5.0), None);
    }

    #[test]
    fn a_hidden_overlay_does_not_take_clicks() {
        let html = "<body style='margin: 0; font-size: 10px'><a href=/under>link</a>\
                    <nav style='position: fixed; inset: 0; visibility: hidden; background: white'>\
                    <a href=/menu>menu</a></nav>";
        let mut page = Page::from_html(&Fetcher::default(), "http://x/", html);
        page.layout(&mut ahem(), (800.0, 600.0));
        assert_eq!(page.link_at(5.0, 5.0).as_deref(), Some("http://x/under"));
    }

    #[test]
    fn fixup_url_adds_a_scheme() {
        assert_eq!(fixup_url(" example.com "), "https://example.com");
        assert_eq!(fixup_url("http://a.b/c"), "http://a.b/c");
        assert_eq!(fixup_url("file:///tmp/x.html"), "file:///tmp/x.html");
        assert_eq!(fixup_url("/tmp/x.html"), "/tmp/x.html");
    }
}
