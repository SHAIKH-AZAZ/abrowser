//! chrome/browser: the window, URL bar and input handling, plus headless dump modes.

mod host;
mod renderer;
mod sandbox;

use std::num::NonZeroU32;
use std::rc::Rc;

use cosmic_text::{Attrs, Buffer, Color, Family, Metrics, Shaping, SwashCache, Wrap};
use host::{Event, Renderer};
use layout::{FontSystem, Rect};
use page::{Page, ScriptClock};
use renderer::{FromRenderer, ToRenderer};
use shell::{page, wpt};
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

/// Wake the window to drain renderer messages.
struct PageLoaded;

struct Shell {
    window: Option<Rc<Window>>,
    surface: Option<softbuffer::Surface<Rc<Window>, Rc<Window>>>,
    fonts: FontSystem,
    cache: SwashCache,
    /// The browser's network: renderers fetch through it.
    fetcher: net::Fetcher,
    renderer: Renderer,
    families: renderer::Families,
    /// Wakes the window when the renderer has news.
    events: EventLoopProxy<PageLoaded>,
    /// Why the renderer died, shown instead of the page until the next navigation.
    sad: Option<String>,
    request: u64,
    loading: Option<String>,
    initial_url: Option<String>,
    url: String,
    title: Option<String>,
    frame: Option<paint::wire::Frame>,
    page_height: f32,
    history: Vec<String>,
    scroll: f32,
    /// The URL bar's text while the user types; `None` shows the page's URL.
    editing: Option<String>,
    cursor: Option<(f32, f32)>,
    modifiers: ModifiersState,
}

impl Shell {
    fn new(events: EventLoopProxy<PageLoaded>, url: &str) -> std::io::Result<Self> {
        let fetcher = net::Fetcher::default();
        let families = generic_families();
        let renderer = spawn_renderer(&fetcher, &families, &events)?;
        Ok(Shell {
            window: None,
            surface: None,
            fonts: system_fonts(&families),
            families,
            cache: SwashCache::new(),
            fetcher,
            renderer,
            events,
            sad: None,
            request: 0,
            loading: None,
            initial_url: Some(url.to_owned()),
            url: "about:start".to_owned(),
            title: None,
            frame: None,
            page_height: 0.0,
            history: Vec::new(),
            scroll: 0.0,
            editing: None,
            cursor: None,
            modifiers: ModifiersState::empty(),
        })
    }

    fn navigate(&mut self, url: String) {
        self.history.push(self.current_url().to_owned());
        self.start_load(url);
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
        self.loading.as_deref().unwrap_or(&self.url)
    }

    fn start_load(&mut self, url: String) {
        self.request += 1;
        self.loading = Some(url.clone());
        self.editing = None;
        self.update_cursor(None);
        self.update_title();
        self.request_redraw();
        // After a crash (Chromium's sad tab), or between local files and the web.
        if self.renderer.is_gone() || !self.renderer.serves(&url) {
            match spawn_renderer(&self.fetcher, &self.families, &self.events) {
                Ok(renderer) => {
                    self.renderer = renderer;
                    self.frame = None;
                    self.renderer.send(ToRenderer::Resize(self.viewport()));
                }
                Err(e) => {
                    self.loading = None;
                    self.sad = Some(format!("Could not start a renderer: {e}."));
                    return;
                }
            }
        }
        self.sad = None;
        self.renderer.send(ToRenderer::Navigate {
            request: self.request,
            url,
        });
    }

    fn receive(&mut self) {
        while let Ok(event) = self.renderer.events.try_recv() {
            let (request, message) = match event {
                Event::Message(request, message) => (request, message),
                Event::Gone(why) => {
                    eprintln!("{why}");
                    self.sad = Some(why);
                    // Show (and reload) the page that crashed, as Chrome does.
                    if let Some(url) = self.loading.take() {
                        self.url = url;
                    }
                    self.frame = None;
                    self.page_height = 0.0;
                    self.scroll = 0.0;
                    self.update_title();
                    self.request_redraw();
                    continue;
                }
            };
            if request != self.request {
                continue;
            }
            match message {
                FromRenderer::Loaded {
                    request,
                    url,
                    title,
                } => {
                    debug_assert_eq!(request, self.request);
                    self.loading = None;
                    self.url = url;
                    self.title = title;
                    self.frame = None;
                    self.page_height = 0.0;
                    self.scroll = 0.0;
                    self.update_title();
                    self.request_redraw();
                }
                FromRenderer::Frame {
                    frame,
                    height,
                    title,
                } => {
                    // Checked by the host, which keeps its glyph images.
                    self.frame = frame;
                    self.page_height = height;
                    self.title = title;
                    self.clamp_scroll();
                    self.update_title();
                    self.request_redraw();
                    self.send_hover();
                }
                // The host has checked that this page may open it.
                FromRenderer::Navigate(url) => self.navigate(url),
                FromRenderer::Proceed(failed) => {
                    // Retry the original URL so redirects run again with the new host policy.
                    self.fetcher.allow_invalid_certificate(&failed);
                    self.renderer.allow_invalid_certificate(&failed);
                    self.reload();
                }
                FromRenderer::Hover(link) => self.update_cursor(link.as_deref()),
                // The host serves fetches itself.
                FromRenderer::Fetch { .. } => {}
            }
        }
    }

    fn update_title(&self) {
        if let Some(window) = &self.window {
            let title = if let Some(url) = &self.loading {
                format!("Loading {url}…")
            } else {
                self.title.clone().unwrap_or_else(|| self.url.clone())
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
        self.send_hover();
    }

    /// Keep the scroll position within the page (it may have shrunk on resize).
    fn clamp_scroll(&mut self) {
        let max = (self.page_height - self.viewport().1).max(0.0);
        self.scroll = self.scroll.clamp(0.0, max);
    }

    fn page_point(&self) -> Option<(f32, f32)> {
        if self.loading.is_some() || self.frame.is_none() {
            return None;
        }
        let (x, y) = self.cursor?;
        (y >= BAR as f32).then_some((x, y - BAR as f32 + self.scroll))
    }

    fn send_hover(&self) {
        if let Some((x, y)) = self.page_point() {
            self.renderer.send(ToRenderer::Hover { x, y });
        } else {
            self.update_cursor(None);
        }
    }

    fn update_cursor(&self, link: Option<&str>) {
        if let Some(window) = &self.window {
            let icon = if self.cursor.is_some_and(|(_, y)| y < BAR as f32) {
                CursorIcon::Text
            } else if link.is_some() && self.page_point().is_some() {
                CursorIcon::Pointer
            } else {
                CursorIcon::Default
            };
            window.set_cursor(icon);
        }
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
        let mut pixmap = Pixmap::new(size.width, size.height).expect("non-zero size");
        if let Some(frame) = &self.frame {
            let origin = (0.0, BAR as f32 - self.scroll);
            paint::raster_frame(frame, &self.renderer.glyphs(), &mut pixmap, origin);
        } else {
            pixmap.fill(tiny_skia::Color::WHITE);
        }
        if let Some(why) = self.sad.clone() {
            self.draw_message(&mut pixmap, &format!("Aw, snap!\n\n{why}"));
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

    /// Text in the page area, where the page would be.
    fn draw_message(&mut self, pixmap: &mut Pixmap, text: &str) {
        let width = pixmap.width() as f32 - 48.0;
        let mut buffer = Buffer::new(&mut self.fonts, Metrics::new(16.0, 24.0));
        buffer.set_size(Some(width), None);
        let attrs = Attrs::new()
            .family(Family::SansSerif)
            .color(Color::rgb(32, 33, 36));
        buffer.set_text(text, &attrs, Shaping::Advanced, None);
        buffer.shape_until_scroll(&mut self.fonts, false);
        let y = BAR as f32 + 40.0;
        paint::draw_text(pixmap, &mut self.fonts, &mut self.cache, &buffer, 24.0, y);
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
            .unwrap_or(&self.url);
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
    fn user_event(&mut self, _: &ActiveEventLoop, _: PageLoaded) {
        self.receive();
    }

    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        let attrs = Window::default_attributes().with_title("rustBrowser");
        let window = Rc::new(event_loop.create_window(attrs).expect("create window"));
        let context = softbuffer::Context::new(window.clone()).expect("softbuffer context");
        self.surface =
            Some(softbuffer::Surface::new(&context, window.clone()).expect("softbuffer surface"));
        self.window = Some(window);
        self.renderer.send(ToRenderer::Resize(self.viewport()));
        if let Some(url) = self.initial_url.take() {
            self.start_load(url);
        } else {
            self.update_title();
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::Resized(_) => {
                self.renderer.send(ToRenderer::Resize(self.viewport()));
                self.clamp_scroll();
                self.request_redraw();
            }
            WindowEvent::RedrawRequested => self.redraw(),
            WindowEvent::ModifiersChanged(modifiers) => self.modifiers = modifiers.state(),
            WindowEvent::MouseWheel { delta, .. } => self.scroll_by(match delta {
                MouseScrollDelta::LineDelta(_, lines) => -lines * LINE_SCROLL,
                MouseScrollDelta::PixelDelta(px) => -px.y as f32,
            }),
            WindowEvent::CursorMoved { position, .. } => {
                self.cursor = Some((position.x as f32, position.y as f32));
                self.send_hover();
            }
            WindowEvent::CursorLeft { .. } => self.cursor = None,
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                button: MouseButton::Left,
                ..
            } => {
                if self.cursor.is_some_and(|(_, y)| y < BAR as f32) {
                    self.editing = Some(String::new());
                    self.request_redraw();
                } else {
                    if let Some((x, y)) = self.page_point() {
                        self.renderer.send(ToRenderer::Click {
                            x,
                            y,
                            scroll_y: self.scroll,
                        });
                    }
                    if self.editing.take().is_some() {
                        self.request_redraw();
                    }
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
  rustbrowser --dump-dom|--dump-style|--dump-layout|--dump-paint|--dump-console <url>
  rustbrowser --dump-net <url>                 DNS, TCP, TLS, certificate, HTTP steps
  rustbrowser --screenshot <url> <out.png>     render 800x600 headless
  rustbrowser --screenshot-tab <out.png> <url> [<url> ...]
                                               load each URL in turn in a renderer process,
                                               as a tab would; screenshot the last
  rustbrowser --click <url> <x> <y> [<x> <y> ...]  click and dump the final layout
  rustbrowser --link-at <url> <x> <y>          the link a click at page point (x, y) follows
  rustbrowser --wpt <checkout> [<path prefix> ...] [--update]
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
        ["--renderer", server] => renderer::process_main(server),
        ["--sandbox-probe", what] => sandbox::probe(what),
        [] => run("about:start"),
        ["--help" | "-h"] => {
            println!("{USAGE}");
            Ok(())
        }
        [url] if !url.starts_with("--") => run(&page::fixup_url(url)),
        ["--screenshot-tab", out, urls @ ..] if !urls.is_empty() => tab_screenshot(out, urls, size),
        ["--wpt", checkout, rest @ ..] if !checkout.starts_with("--") => {
            wpt::stage(std::path::Path::new(checkout), rest)
        }
        [stage, url, rest @ ..] => headless(stage, url, rest, size),
        _ => Err(USAGE.into()),
    }
}

fn run(url: &str) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let events = EventLoop::<PageLoaded>::with_user_event().build()?;
    let mut shell = Shell::new(events.create_proxy(), url)?;
    // Dropping the shell stops its renderer.
    Ok(events.run_app(&mut shell)?)
}

/// A tab without a window: each URL in a renderer process, which is replaced if it dies.
fn tab_screenshot(
    out: &str,
    urls: &[&str],
    (width, height): (u32, u32),
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let fetcher = net::Fetcher::default();
    let families = generic_families();
    let mut renderer = Renderer::spawn(fetcher.clone(), &families, || {})?;
    let mut frame = None;
    for (request, url) in (1..).zip(urls) {
        let url = page::fixup_url(url);
        if renderer.is_gone() || !renderer.serves(&url) {
            renderer = Renderer::spawn(fetcher.clone(), &families, || {})?;
        }
        renderer.send(ToRenderer::Resize((width as f32, height as f32)));
        renderer.send(ToRenderer::Navigate {
            request,
            url: url.clone(),
        });
        frame = None;
        // The first frame after the load: what `--screenshot` draws.
        loop {
            match renderer
                .events
                .recv_timeout(std::time::Duration::from_secs(30))?
            {
                Event::Gone(why) => {
                    println!("{url}: {why}");
                    break;
                }
                Event::Message(r, FromRenderer::Frame { frame: f, .. }) if r == request => {
                    frame = f;
                    println!("{url}: loaded");
                    break;
                }
                Event::Message(..) => {}
            }
        }
    }
    let mut pixmap = Pixmap::new(width, height).expect("size");
    pixmap.fill(tiny_skia::Color::WHITE);
    if let Some(frame) = &frame {
        paint::raster_frame(frame, &renderer.glyphs(), &mut pixmap, (0.0, 0.0));
    }
    pixmap.save_png(out)?;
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
    let clicks = if stage == "--click" {
        let (points, rest) = rest.as_chunks::<2>();
        if points.is_empty() || !rest.is_empty() {
            return Err(USAGE.into());
        }
        points
            .iter()
            .map(|&[x, y]| {
                let x: f32 = x.parse()?;
                let y: f32 = y.parse()?;
                if !x.is_finite() || !y.is_finite() {
                    return Err("click coordinates must be finite".into());
                }
                Ok((x, y))
            })
            .collect::<Result<Vec<_>, Box<dyn std::error::Error + Send + Sync>>>()?
    } else {
        Vec::new()
    };
    // A screenshot shows the error page, as the window would; dumps report the error.
    let mut page = match (stage, url) {
        (_, "about:start") | ("--screenshot", _) => Page::load(&fetcher, url, ScriptClock::Virtual),
        _ => Page::fetch(&fetcher, url, ScriptClock::Virtual)?,
    };
    let mut fonts = system_fonts(&generic_families());
    let viewport = (size.0 as f32, size.1 as f32);
    for point in clicks {
        let link = page.click_at(&mut fonts, viewport, point, 0.0);
        page.drain_tasks();
        if let Some(link) = link {
            print_console_stderr(&mut page);
            page = Page::load(&fetcher, &link, ScriptClock::Virtual);
        }
    }
    if stage == "--click" {
        print_console_stderr(&mut page);
    }
    page.update_rendering(&mut fonts, viewport);
    match (stage, rest) {
        ("--dump-dom", []) => print!("{}", page.doc.borrow().dump()),
        ("--dump-style", []) => print!("{}", style::dump(&page.doc.borrow(), &page.data.styles)),
        ("--dump-layout", []) | ("--click", _) => print!(
            "{}",
            page.data
                .root
                .as_ref()
                .map_or_else(String::new, |r| layout::dump(&page.doc.borrow(), r))
        ),
        ("--dump-console", []) => {
            if let Some(runtime) = &mut page.runtime {
                for line in runtime.take_console() {
                    println!("{line}");
                }
            }
        }
        ("--dump-paint", []) => {
            print!(
                "{}",
                page.display_list()
                    .map_or_else(String::new, |list| paint::dump(list))
            );
        }
        ("--link-at", [x, y]) => {
            let (x, y) = (x.parse()?, y.parse()?);
            let hit = page
                .display_list()
                .and_then(|list| paint::hit_test(list, x, y));
            let element = hit.map_or("nothing".into(), |n| {
                let doc = page.doc.borrow();
                let tag = doc.tag(n).unwrap_or("#text");
                let class = doc.attr(n, "class").unwrap_or_default();
                format!("<{tag} class={class:?}>")
            });
            let link = page.link_at(&mut fonts, viewport, x, y);
            println!("{} (hit {element})", link.as_deref().unwrap_or("(none)"));
        }
        ("--screenshot", [out]) => {
            let mut pixmap = Pixmap::new(size.0, size.1).expect("size");
            pixmap.fill(tiny_skia::Color::WHITE);
            if let Some(list) = page.display_list() {
                paint::raster(list, &mut pixmap, &mut fonts, (0.0, 0.0));
            }
            pixmap.save_png(out)?;
            println!("saved {out}");
        }
        _ => return Err(USAGE.into()),
    }
    Ok(())
}

fn print_console_stderr(page: &mut Page) {
    if let Some(runtime) = &mut page.runtime {
        for line in runtime.take_console() {
            eprintln!("{line}");
        }
    }
}

/// System fonts, with the CSS generic families mapped as fontconfig maps them.
/// (cosmic-text's defaults name fonts that may not be installed.)
fn spawn_renderer(
    fetcher: &net::Fetcher,
    families: &renderer::Families,
    events: &EventLoopProxy<PageLoaded>,
) -> std::io::Result<Renderer> {
    let events = events.clone();
    Renderer::spawn(fetcher.clone(), families, move || {
        let _ = events.send_event(PageLoaded);
    })
}

/// The system's choices for the generic font families, from fontconfig.
fn generic_families() -> renderer::Families {
    ["serif", "sans-serif", "monospace"].map(|generic| {
        let out = std::process::Command::new("fc-match")
            .args(["-f", "%{family[0]}", generic])
            .output()
            .ok()?;
        String::from_utf8(out.stdout).ok().filter(|f| !f.is_empty())
    })
}

fn system_fonts([serif, sans_serif, monospace]: &renderer::Families) -> FontSystem {
    let mut fonts = FontSystem::new();
    layout::add_placeholder_font(&mut fonts);
    let db = fonts.db_mut();
    if let Some(family) = serif {
        db.set_serif_family(family);
    }
    if let Some(family) = sans_serif {
        db.set_sans_serif_family(family);
    }
    if let Some(family) = monospace {
        db.set_monospace_family(family);
    }
    fonts
}
