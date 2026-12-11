//! A tab's renderer: DOM, scripts, style, layout, paint and hit-testing (Chromium's renderer
//! process, `content/renderer/`). It reaches the browser only through the IPC channels in
//! [`Bootstrap`]: commands in; frames, navigation requests and fetches out. Fetches go through
//! the browser, which owns the network and decides what a page may load.

use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use ipc_channel::ipc::{self, IpcReceiver, IpcSender};
use ipc_channel::{IpcError, TryRecvError};
use layout::FontSystem;
use net::{Code, Fetcher};
use paint::wire::{Frame, GlyphAtlas};
use serde::{Deserialize, Serialize};

use crate::page::{Page, ScriptClock};
use crate::sandbox;

/// Navigating here makes the renderer crash on purpose, like Chrome's `chrome://crash`.
pub const CRASH: &str = "about:crash";

#[derive(Debug, Serialize, Deserialize)]
pub enum ToRenderer {
    Navigate { request: u64, url: String },
    Resize((f32, f32)),
    Click { x: f32, y: f32, scroll_y: f32 },
    Hover { x: f32, y: f32 },
    Shutdown,
}

#[derive(Debug, Serialize, Deserialize)]
pub enum FromRenderer {
    Loaded {
        request: u64,
        url: String,
        title: Option<String>,
    },
    /// The page as drawing ops and glyph images, for the browser to raster.
    Frame {
        frame: Option<Frame>,
        height: f32,
        title: Option<String>,
    },
    Navigate(String),
    /// The user chose "Proceed" on a certificate error page for this URL.
    Proceed(String),
    Hover(Option<String>),
    /// Fetch `url` (the page itself if `document`) and send the result to `reply`.
    Fetch {
        url: String,
        document: bool,
        reply: IpcSender<FetchResult>,
    },
}

pub type FetchResult = Result<net::Response, net::Error>;

/// The font families for `serif`, `sans-serif` and `monospace`, as fontconfig names them.
pub type Families = [Option<String>; 3];

/// The renderer's ends of its channels, sent by the browser when the renderer connects.
#[derive(Serialize, Deserialize)]
pub struct Bootstrap {
    /// Resolved by the browser: the renderer can't run fontconfig's tools.
    pub families: Families,
    pub commands: IpcReceiver<ToRenderer>,
    /// Each message is tagged with the navigation it belongs to.
    pub messages: IpcSender<(u64, FromRenderer)>,
}

/// `rustbrowser --renderer <server>`: connect to the browser that started us, sandbox
/// ourselves, then serve it.
pub fn process_main(server: &str) -> ! {
    sandbox::close_inherited_files();
    sandbox::die_with_parent();
    let boot = match connect(server) {
        Ok(boot) => boot,
        Err(e) => {
            eprintln!("renderer: cannot reach the browser: {e}");
            std::process::exit(1);
        }
    };
    // Namespaces are defence in depth (some systems refuse them); the filter is required.
    if let Err(e) = sandbox::unshare() {
        eprintln!("renderer: running without namespaces: {e}");
    }
    let mut fonts = crate::system_fonts(&boot.families);
    sandbox::map_fonts(&mut fonts);
    script::init();
    if let Err(e) = sandbox::seccomp() {
        eprintln!("renderer: refusing to run without the sandbox: {e}");
        std::process::exit(1);
    }
    // Style, layout and paint recurse over the tree: give them more room than the main
    // thread's 8 MiB, so a deep page can't overflow the stack.
    let thread = thread::Builder::new()
        .name("renderer".into())
        .stack_size(64 << 20)
        .spawn(move || run(boot, fonts, &|| std::process::abort()))
        .expect("spawn the renderer thread");
    std::process::exit(if thread.join().is_ok() { 0 } else { 1 });
}

fn connect(server: &str) -> Result<Bootstrap, Box<dyn std::error::Error>> {
    let (sender, boot) = ipc::channel::<Bootstrap>()?;
    IpcSender::<IpcSender<Bootstrap>>::connect(server.to_owned())?.send(sender)?;
    Ok(boot.recv()?)
}

/// Serve the browser until it says stop or hangs up. `crash` is what [`CRASH`] does.
pub fn run(boot: Bootstrap, fonts: FontSystem, crash: &dyn Fn()) {
    let messages = Arc::new(Mutex::new(boot.messages));
    let requests = Arc::clone(&messages);
    let fetcher = Fetcher::remote(Arc::new(move |url: &str, document: bool| {
        let failed = |e: &dyn std::fmt::Display| net::Error::new(Code::Failed, e.to_string());
        let (reply, result) = ipc::channel().map_err(|e| failed(&e))?;
        let fetch = FromRenderer::Fetch {
            url: url.to_owned(),
            document,
            reply,
        };
        let sent = requests.lock().map_err(|e| failed(&e))?.send((0, fetch));
        sent.map_err(|e| failed(&e))?;
        result.recv().map_err(|e| failed(&e))?
    }));
    render(&boot.commands, fetcher, fonts, crash, |request, message| {
        if let Ok(messages) = messages.lock() {
            let _ = messages.send((request, message));
        }
    });
}

fn render(
    incoming: &IpcReceiver<ToRenderer>,
    fetcher: Fetcher,
    mut fonts: FontSystem,
    crash: &dyn Fn(),
    send: impl Fn(u64, FromRenderer),
) {
    let mut page: Option<Page> = None;
    // Glyphs sent to the UI so far: its copy lives as long as this renderer.
    let mut atlas = GlyphAtlas::default();
    let mut request = 0;
    let mut viewport = (0.0, 0.0);
    loop {
        let wait = page
            .as_ref()
            .and_then(|page| page.runtime.as_ref())
            .and_then(|runtime| {
                let ms = runtime.next_timer()? - runtime.now();
                Some(Duration::from_secs_f64(ms.max(0.0) / 1000.0))
            });
        let message = match wait {
            Some(wait) => incoming
                .try_recv_timeout(wait)
                .map(Some)
                .or_else(|e| match e {
                    TryRecvError::Empty => Ok(None),
                    TryRecvError::IpcError(e) => Err(e),
                }),
            None => incoming.recv().map(Some),
        };
        let navigating = matches!(message, Ok(Some(ToRenderer::Navigate { .. })));
        match message {
            Ok(Some(ToRenderer::Navigate { url, .. })) if url == CRASH => crash(),
            Ok(Some(ToRenderer::Navigate { request: id, url })) => {
                drop(page.take());
                request = id;
                page = Some(Page::load(
                    &fetcher,
                    &url,
                    ScriptClock::Real(Instant::now()),
                ));
            }
            Ok(Some(ToRenderer::Resize(size))) => viewport = size,
            Ok(Some(ToRenderer::Click { x, y, scroll_y })) => {
                if let Some(page) = &mut page
                    && let Some(link) = page.click_at(&mut fonts, viewport, (x, y), scroll_y)
                {
                    // The browser checks this against the certificate error it saw itself.
                    let navigation = match page.proceed_target(&link) {
                        Some(target) => FromRenderer::Proceed(target.to_owned()),
                        None => FromRenderer::Navigate(link),
                    };
                    send(request, navigation);
                }
            }
            Ok(Some(ToRenderer::Hover { x, y })) => {
                let link = page
                    .as_mut()
                    .and_then(|page| page.link_at(&mut fonts, viewport, x, y));
                send(request, FromRenderer::Hover(link));
            }
            Ok(Some(ToRenderer::Shutdown)) | Err(IpcError::Disconnected) => break,
            Err(e) => {
                eprintln!("renderer: bad message from the browser: {e}");
                break;
            }
            Ok(None) => {}
        }

        let Some(page) = &mut page else { continue };
        if let Some(runtime) = &mut page.runtime {
            // Give the loaded document a frame before later timer tasks. Take one task
            // per turn so a repeating timer leaves room for input and rendering.
            if !navigating {
                runtime.run_timer(runtime.now());
            }
            runtime.pump();
            for line in runtime.take_console() {
                eprintln!("console: {line}");
            }
        }
        let updated =
            viewport.0 > 0.0 && viewport.1 > 0.0 && page.update_rendering(&mut fonts, viewport);
        if navigating {
            send(
                request,
                FromRenderer::Loaded {
                    request,
                    url: page.data.url.clone(),
                    title: page.title(),
                },
            );
        }
        if updated {
            send(
                request,
                FromRenderer::Frame {
                    frame: page
                        .display_list()
                        .map(|list| atlas.encode(list, &mut fonts)),
                    height: page.height(),
                    title: page.title(),
                },
            );
        }
    }
}
