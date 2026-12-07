//! chrome/browser: the window, URL bar and input handling, plus headless dump modes.

mod page;

use std::num::NonZeroU32;
use std::rc::Rc;

use cosmic_text::{Attrs, Buffer, Color, Family, Metrics, Shaping, SwashCache, Wrap};
use layout::{FontSystem, Rect};
use page::Page;
use style::Rgba;
use tiny_skia::Pixmap;
use winit::application::ApplicationHandler;
use winit::event::{ElementState, KeyEvent, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, ModifiersState, NamedKey};
use winit::window::{CursorIcon, Window, WindowId};

/// Height of the URL bar above the page, in px.
const BAR: u32 = 36;
const LINE_SCROLL: f32 = 40.0;
const HEADLESS_VIEWPORT: (u32, u32) = (800, 600);

const START_PAGE: &str = "<title>rustBrowser</title>
<body style='font-family: sans-serif; max-width: 600px; margin: 40px auto; padding: 0 16px'>
<h1>rustBrowser</h1>
<p>A browser engine in Rust, built stage by stage after Chromium.</p>
<p><a href='https://example.com'>example.com</a></p>
<h3>Keys</h3>
<p>Ctrl+L or click the bar: type a URL &middot; Enter: go &middot; Esc: cancel<br>
Alt+Left: back &middot; Ctrl+R or F5: reload<br>
Wheel, arrows, Page Up/Down, Space, Home, End: scroll</p>";

struct PageLoaded {
    request: u64,
    page: Page,
}

struct Shell {
    window: Option<Rc<Window>>,
    surface: Option<softbuffer::Surface<Rc<Window>, Rc<Window>>>,
    fonts: FontSystem,
    cache: SwashCache,
    fetcher: net::Fetcher,
    events: EventLoopProxy<PageLoaded>,
    request: u64,
    loading: Option<String>,
    initial_url: Option<String>,
    page: Page,
    history: Vec<String>,
    scroll: f32,
    /// The URL bar's text while the user types; `None` shows the page's URL.
    editing: Option<String>,
    cursor: (f32, f32),
    modifiers: ModifiersState,
}

impl Shell {
    fn new(events: EventLoopProxy<PageLoaded>, url: &str) -> Self {
        let fetcher = net::Fetcher::default();
        Shell {
            window: None,
            surface: None,
            fonts: system_fonts(),
            cache: SwashCache::new(),
            page: load(&fetcher, "about:start"),
            fetcher,
            events,
            request: 0,
            loading: None,
            initial_url: (url != "about:start").then(|| url.to_owned()),
            history: Vec::new(),
            scroll: 0.0,
            editing: None,
            cursor: (0.0, 0.0),
            modifiers: ModifiersState::empty(),
        }
    }

    fn navigate(&mut self, url: String) {
        self.history.push(self.current_url().to_owned());
        self.start_load(url);
    }

    /// A clicked link. On the certificate interstitial, "Proceed" accepts the certificate
    /// error for the failing host, then reloads in place of the interstitial (the requested
    /// URL, so its redirects run again).
    fn follow(&mut self, link: String) {
        let Some(failed) = self.page.proceed_target(&link).map(str::to_string) else {
            return self.navigate(link);
        };
        self.fetcher.allow_invalid_certificate(&failed);
        self.reload();
    }

    fn back(&mut self) {
        if let Some(url) = self.history.pop() {
            self.start_load(url);
        }
    }

    fn reload(&mut self) {
        self.start_load(self.current_url().to_owned());
    }

    fn current_url(&self) -> &str {
        self.loading.as_deref().unwrap_or(&self.page.url)
    }

    fn start_load(&mut self, url: String) {
        self.request += 1;
        let request = self.request;
        let fetcher = self.fetcher.clone();
        let events = self.events.clone();
        let viewport = self.viewport();
        // The worker has its own shaping caches and the same font IDs as the painter.
        let locale = self.fonts.locale().to_owned();
        let db = self.fonts.db().clone();
        self.loading = Some(url.clone());
        self.editing = None;
        self.update_title();
        self.request_redraw();

        std::thread::spawn(move || {
            let mut page = load(&fetcher, &url);
            if viewport.0 > 0.0 && viewport.1 > 0.0 {
                let mut fonts = FontSystem::new_with_locale_and_db(locale, db);
                layout::add_placeholder_font(&mut fonts);
                page.layout(&mut fonts, viewport);
                page.display_list();
            }
            let _ = events.send_event(PageLoaded { request, page });
        });
    }

    fn finish_load(&mut self, loaded: PageLoaded) {
        if self.request != loaded.request || self.loading.is_none() {
            return;
        }
        self.loading = None;
        self.page = loaded.page;
        self.scroll = 0.0;
        self.update_title();
        self.request_redraw();
    }

    fn update_title(&self) {
        if let Some(window) = &self.window {
            let title = if let Some(url) = &self.loading {
                format!("Loading {url}…")
            } else {
                self.page.title().unwrap_or_else(|| self.page.url.clone())
            };
            window.set_title(&format!("{title} - rustBrowser"));
        }
    }

    fn request_redraw(&self) {
        if let Some(window) = &self.window {
            window.request_redraw();
        }
    }

    /// The page's viewport: the window below the URL bar.
    fn viewport(&self) -> (f32, f32) {
        let size = self
            .window
            .as_ref()
            .map_or_else(Default::default, |w| w.inner_size());
        (size.width as f32, size.height.saturating_sub(BAR) as f32)
    }

    fn scroll_by(&mut self, dy: f32) {
        self.scroll += dy;
        self.clamp_scroll();
        self.request_redraw();
    }

    /// Keep the scroll position within the page (it may have shrunk on resize).
    fn clamp_scroll(&mut self) {
        let max = (self.page.height() - self.viewport().1).max(0.0);
        self.scroll = self.scroll.clamp(0.0, max);
    }

    /// The link under the mouse, if any.
    fn hovered_link(&self) -> Option<String> {
        if self.loading.is_some() {
            return None;
        }
        let (x, y) = self.cursor;
        let page_y = y - BAR as f32 + self.scroll;
        (page_y >= self.scroll).then(|| self.page.link_at(x, page_y))?
    }

    fn redraw(&mut self) {
        let Some(window) = self.window.clone() else {
            return;
        };
        let size = window.inner_size();
        let (Some(width), Some(height)) =
            (NonZeroU32::new(size.width), NonZeroU32::new(size.height))
        else {
            return; // minimised
        };
        let viewport = self.viewport();
        self.page.layout(&mut self.fonts, viewport);
        self.clamp_scroll();

        let mut pixmap = Pixmap::new(size.width, size.height).expect("non-zero size");
        if let Some(list) = self.page.display_list() {
            let origin = (0.0, BAR as f32 - self.scroll);
            paint::raster(list, &mut pixmap, &mut self.fonts, &mut self.cache, origin);
        } else {
            pixmap.fill(tiny_skia::Color::WHITE);
        }
        self.draw_bar(&mut pixmap);

        let Some(surface) = &mut self.surface else {
            return;
        };
        surface.resize(width, height).expect("resize surface");
        let mut buffer = surface.buffer_mut().expect("get surface buffer");
        for (out, px) in buffer.iter_mut().zip(pixmap.pixels()) {
            *out = u32::from(px.red()) << 16 | u32::from(px.green()) << 8 | u32::from(px.blue());
        }
        buffer.present().expect("present buffer");
    }

    fn draw_bar(&mut self, pixmap: &mut Pixmap) {
        let width = pixmap.width() as f32;
        let rgb = |r, g, b| Rgba { r, g, b, a: 255 };
        let rect = |x, y, width, height| Rect {
            x,
            y,
            width,
            height,
        };
        paint::fill_rect(
            pixmap,
            rect(0.0, 0.0, width, BAR as f32),
            rgb(241, 243, 244),
        );
        paint::fill_rect(
            pixmap,
            rect(0.0, BAR as f32 - 1.0, width, 1.0),
            rgb(218, 220, 224),
        );
        let field = rect(8.0, 5.0, width - 16.0, 26.0);
        if self.editing.is_some() {
            paint::fill_rect(pixmap, field, rgb(26, 115, 232));
            paint::fill_rect(
                pixmap,
                rect(10.0, 7.0, width - 20.0, 22.0),
                rgb(255, 255, 255),
            );
        } else {
            paint::fill_rect(pixmap, field, rgb(255, 255, 255));
        }

        let text = self
            .editing
            .as_deref()
            .or(self.loading.as_deref())
            .unwrap_or(&self.page.url);
        let mut buffer = Buffer::new(&mut self.fonts, Metrics::new(14.0, 20.0));
        buffer.set_size(Some(width - 40.0), Some(20.0));
        buffer.set_wrap(Wrap::None);
        let attrs = Attrs::new()
            .family(Family::SansSerif)
            .color(Color::rgb(32, 33, 36));
        buffer.set_text(text, &attrs, Shaping::Advanced, None);
        buffer.shape_until_scroll(&mut self.fonts, false);
        paint::draw_text(pixmap, &mut self.fonts, &mut self.cache, &buffer, 18.0, 8.0);
        if self.editing.is_some() {
            let end = buffer.layout_runs().map(|r| r.line_w).next().unwrap_or(0.0);
            paint::fill_rect(pixmap, rect(19.0 + end, 9.0, 1.5, 18.0), rgb(32, 33, 36));
        }
    }

    fn key(&mut self, event: KeyEvent) {
        let ctrl = self.modifiers.control_key();
        if let Some(text) = &mut self.editing {
            match event.logical_key {
                Key::Named(NamedKey::Enter) => {
                    let url = page::fixup_url(text);
                    return self.navigate(url);
                }
                Key::Named(NamedKey::Escape) => self.editing = None,
                Key::Named(NamedKey::Backspace) => {
                    text.pop();
                }
                _ if !ctrl => {
                    let typed = event.text.as_deref().unwrap_or_default();
                    text.extend(typed.chars().filter(|c| !c.is_control()));
                }
                _ => {}
            }
            return self.request_redraw();
        }

        let page_step = (self.viewport().1 - LINE_SCROLL).max(LINE_SCROLL);
        match event.logical_key.as_ref() {
            Key::Character("l") if ctrl => {
                self.editing = Some(String::new());
                self.request_redraw();
            }
            Key::Named(NamedKey::F6) => {
                self.editing = Some(String::new());
                self.request_redraw();
            }
            Key::Character("r") if ctrl => self.reload(),
            Key::Named(NamedKey::F5) => self.reload(),
            Key::Named(NamedKey::ArrowLeft) if self.modifiers.alt_key() => self.back(),
            Key::Named(NamedKey::BrowserBack) => self.back(),
            Key::Named(NamedKey::ArrowDown) => self.scroll_by(LINE_SCROLL),
            Key::Named(NamedKey::ArrowUp) => self.scroll_by(-LINE_SCROLL),
            Key::Named(NamedKey::PageDown | NamedKey::Space) => self.scroll_by(page_step),
            Key::Named(NamedKey::PageUp) => self.scroll_by(-page_step),
            Key::Named(NamedKey::Home) => self.scroll_by(-self.scroll),
            Key::Named(NamedKey::End) => self.scroll_by(f32::MAX / 2.0),
            _ => {}
        }
    }
}

impl ApplicationHandler<PageLoaded> for Shell {
    fn user_event(&mut self, _: &ActiveEventLoop, event: PageLoaded) {
        self.finish_load(event);
    }

    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        let attrs = Window::default_attributes().with_title("rustBrowser");
        let window = Rc::new(event_loop.create_window(attrs).expect("create window"));
        let context = softbuffer::Context::new(window.clone()).expect("softbuffer context");
        self.surface =
            Some(softbuffer::Surface::new(&context, window.clone()).expect("softbuffer surface"));
        self.window = Some(window);
        if let Some(url) = self.initial_url.take() {
            self.start_load(url);
        } else {
            self.update_title();
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::Resized(_) => self.request_redraw(),
            WindowEvent::RedrawRequested => self.redraw(),
            WindowEvent::ModifiersChanged(modifiers) => self.modifiers = modifiers.state(),
            WindowEvent::MouseWheel { delta, .. } => self.scroll_by(match delta {
                MouseScrollDelta::LineDelta(_, lines) => -lines * LINE_SCROLL,
                MouseScrollDelta::PixelDelta(px) => -px.y as f32,
            }),
            WindowEvent::CursorMoved { position, .. } => {
                self.cursor = (position.x as f32, position.y as f32);
                let icon = match self.hovered_link() {
                    Some(_) => CursorIcon::Pointer,
                    None if self.cursor.1 < BAR as f32 => CursorIcon::Text,
                    None => CursorIcon::Default,
                };
                if let Some(window) = &self.window {
                    window.set_cursor(icon);
                }
            }
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                button: MouseButton::Left,
                ..
            } => {
                if self.cursor.1 < BAR as f32 {
                    self.editing = Some(String::new());
                    self.request_redraw();
                } else if let Some(url) = self.hovered_link() {
                    self.follow(url);
                } else if self.editing.take().is_some() {
                    self.request_redraw();
                }
            }
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
                self.key(event);
            }
            _ => {}
        }
    }
}

const USAGE: &str = "usage:
  rustbrowser [url or path]                    open a window
  rustbrowser --dump-dom|--dump-style|--dump-layout|--dump-paint <url>
  rustbrowser --dump-net <url>                 DNS, TCP, TLS, certificate, HTTP steps
  rustbrowser --screenshot <url> <out.png>     render 800x600 headless
  rustbrowser --link-at <url> <x> <y>          the link a click at page point (x, y) follows
  --size <W>x<H> before a dump or screenshot sets the viewport (default 800x600)";

fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut args: Vec<&str> = args.iter().map(String::as_str).collect();
    let mut size = HEADLESS_VIEWPORT;
    if let ["--size", wh, ..] = args[..] {
        let parsed = wh
            .split_once('x')
            .and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)));
        size = parsed.filter(|&(w, h)| w > 0 && h > 0).ok_or(USAGE)?;
        args.drain(..2);
    }
    match args.as_slice() {
        [] => run("about:start"),
        ["--help" | "-h"] => {
            println!("{USAGE}");
            Ok(())
        }
        [url] if !url.starts_with("--") => run(&page::fixup_url(url)),
        [stage, url, rest @ ..] => headless(stage, url, rest, size),
        _ => Err(USAGE.into()),
    }
}

/// Load a URL, including the built-in start page.
fn load(fetcher: &net::Fetcher, url: &str) -> Page {
    match url {
        "about:start" => Page::from_html(fetcher, url, START_PAGE),
        _ => Page::load(fetcher, url),
    }
}

fn run(url: &str) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let events = EventLoop::<PageLoaded>::with_user_event().build()?;
    let mut shell = Shell::new(events.create_proxy(), url);
    events.run_app(&mut shell)?;
    Ok(())
}

/// The dump and screenshot modes: one page, no window.
fn headless(
    stage: &str,
    url: &str,
    rest: &[&str],
    size: (u32, u32),
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let fetcher = net::Fetcher::default();
    if (stage, rest) == ("--dump-net", &[][..]) {
        print!("{}", net::diagnose(&fetcher, url));
        return Ok(());
    }
    // A screenshot shows the error page, as the window would; dumps report the error.
    let mut page = match stage {
        "--screenshot" => Page::load(&fetcher, url),
        _ => Page::fetch(&fetcher, url)?,
    };
    let mut fonts = system_fonts();
    let viewport = (size.0 as f32, size.1 as f32);
    page.layout(&mut fonts, viewport);
    let root = page.root.as_ref();
    match (stage, rest) {
        ("--dump-dom", []) => print!("{}", page.doc.dump()),
        ("--dump-style", []) => print!("{}", style::dump(&page.doc, &page.styles)),
        ("--dump-layout", []) => print!(
            "{}",
            root.map_or_else(String::new, |r| layout::dump(&page.doc, r))
        ),
        ("--dump-paint", []) => {
            print!(
                "{}",
                page.display_list().map_or_else(String::new, paint::dump)
            );
        }
        ("--link-at", [x, y]) => {
            let (x, y) = (x.parse()?, y.parse()?);
            let hit = page
                .display_list()
                .and_then(|list| paint::hit_test(list, x, y));
            let element = hit.map_or("nothing".into(), |n| {
                let tag = page.doc.tag(n).unwrap_or("#text");
                let class = page.doc.attr(n, "class").unwrap_or_default();
                format!("<{tag} class={class:?}>")
            });
            let link = page.link_at(x, y);
            println!("{} (hit {element})", link.as_deref().unwrap_or("(none)"));
        }
        ("--screenshot", [out]) => {
            let mut pixmap = Pixmap::new(size.0, size.1).expect("size");
            pixmap.fill(tiny_skia::Color::WHITE);
            if let Some(list) = page.display_list() {
                let mut cache = SwashCache::new();
                paint::raster(list, &mut pixmap, &mut fonts, &mut cache, (0.0, 0.0));
            }
            pixmap.save_png(out)?;
            println!("saved {out}");
        }
        _ => return Err(USAGE.into()),
    }
    Ok(())
}

/// System fonts, with the CSS generic families mapped as fontconfig maps them.
/// (cosmic-text's defaults name fonts that may not be installed.)
fn system_fonts() -> FontSystem {
    let mut fonts = FontSystem::new();
    layout::add_placeholder_font(&mut fonts);
    let fc_match = |generic: &str| {
        let out = std::process::Command::new("fc-match")
            .args(["-f", "%{family[0]}", generic])
            .output()
            .ok()?;
        String::from_utf8(out.stdout).ok().filter(|f| !f.is_empty())
    };
    let db = fonts.db_mut();
    if let Some(family) = fc_match("serif") {
        db.set_serif_family(family);
    }
    if let Some(family) = fc_match("sans-serif") {
        db.set_sans_serif_family(family);
    }
    if let Some(family) = fc_match("monospace") {
        db.set_monospace_family(family);
    }
    fonts
}
