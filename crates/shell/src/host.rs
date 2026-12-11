//! The browser's side of a renderer (Chromium's `RenderProcessHost`): it starts the renderer,
//! relays its messages to the UI, does its fetches under the browser's own policy, and notices
//! when it dies. Nothing a renderer sends is trusted: it may be a compromised process.

use std::os::unix::process::ExitStatusExt;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use ipc_channel::ipc::{self, IpcOneShotServer, IpcReceiver, IpcSender};
use net::{Code, Fetcher};
use paint::wire::GlyphStore;

use crate::page::may_load;
use crate::renderer::{Bootstrap, Families, FetchResult, FromRenderer, ToRenderer};

/// What the UI hears from its renderer.
pub enum Event {
    /// A message, tagged with the navigation it belongs to.
    Message(u64, FromRenderer),
    /// The renderer died or was stopped: why, for the sad tab.
    Gone(String),
}

/// How long a new renderer process may take to connect.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Fetches one renderer may have in flight.
const MAX_FETCHES: usize = 32;
/// What a renderer process inherits from the browser's environment: what fontconfig and the
/// locale need, nothing else (no tokens, no session addresses).
const RENDERER_ENV: &[&str] = &[
    "HOME",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_DATA_DIRS",
    "FONTCONFIG_FILE",
    "FONTCONFIG_PATH",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "RUSTBROWSER_SECCOMP_LOG",
];

pub struct Renderer {
    commands: IpcSender<ToRenderer>,
    pub events: Receiver<Event>,
    shared: Arc<Shared>,
    #[cfg(test)]
    thread: Option<thread::JoinHandle<()>>,
}

/// State the UI thread and the host thread share.
struct Shared {
    fetcher: Mutex<Fetcher>,
    policy: Mutex<Policy>,
    /// Glyph images the renderer has sent, for drawing its frames. Each is sent once, so
    /// they are kept from every frame, current or not.
    glyphs: Mutex<GlyphStore>,
    /// Whether the renderer's pages are local files: set by its first navigation. A
    /// renderer never serves both, so a web page that took one over can't read files.
    local: Mutex<Option<bool>>,
    /// The renderer process; `None` for a renderer thread.
    process: Option<Mutex<Child>>,
    /// Why we stopped the renderer ourselves, if we did.
    stopped: Mutex<Option<String>>,
    gone: AtomicBool,
    fetches: AtomicUsize,
}

/// What the browser knows about the page, to judge the renderer's requests.
#[derive(Default)]
struct Policy {
    /// The navigation's request id: messages for older ones are stale.
    request: u64,
    /// The URL the browser asked the renderer to load: the only document it may fetch.
    navigating: Option<String>,
    /// The page's URL once its document was fetched (after redirects).
    page: Option<String>,
    /// The URL whose certificate failed while fetching this page, if one did.
    cert_error: Option<String>,
}

/// What to do with a message from the renderer.
enum Verdict {
    Pass,
    /// For an older navigation: drop it.
    Stale,
    Kill(&'static str),
}

impl Policy {
    /// The URL subresource requests are judged against.
    fn base(&self) -> &str {
        self.page
            .as_deref()
            .or(self.navigating.as_deref())
            .unwrap_or("about:blank")
    }
}

impl Renderer {
    /// Start a renderer process: this executable with `--renderer`.
    pub fn spawn(
        fetcher: Fetcher,
        families: &Families,
        wake: impl Fn() + Send + 'static,
    ) -> std::io::Result<Self> {
        let (server, name) = IpcOneShotServer::<IpcSender<Bootstrap>>::new()?;
        let mut child = Command::new("/proc/self/exe")
            .args(["--renderer", &name])
            .env_clear()
            .envs(
                RENDERER_ENV
                    .iter()
                    .filter_map(|k| Some((k, std::env::var_os(k)?))),
            )
            .stdin(Stdio::null())
            .spawn()?;
        let boot = match accept(server, &name, &mut child) {
            Ok(boot) => boot,
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(e);
            }
        };
        // If this fails, the renderer's bootstrap channel closes and it exits.
        Self::start(fetcher, families, Some(child), wake, |b| {
            boot.send(b).map_err(std::io::Error::other)
        })
    }

    /// Run the renderer on a thread of this process, with `fonts`' faces: for tests.
    #[cfg(test)]
    pub fn spawn_thread(
        fetcher: Fetcher,
        fonts: &layout::FontSystem,
        wake: impl Fn() + Send + 'static,
    ) -> Self {
        let locale = fonts.locale().to_owned();
        let db = fonts.db().clone();
        let mut thread = None;
        let mut renderer = Self::start(fetcher, &Default::default(), None, wake, |boot| {
            thread = Some(
                thread::Builder::new()
                    .name("renderer".into())
                    .stack_size(64 << 20)
                    .spawn(move || {
                        let fonts = layout::FontSystem::new_with_locale_and_db(locale, db);
                        crate::renderer::run(boot, fonts, &|| panic!("{}", crate::renderer::CRASH));
                    })
                    .expect("spawn the renderer thread"),
            );
            Ok(())
        })
        .expect("in-process channels");
        renderer.thread = thread;
        renderer
    }

    /// Make the channels, hand the renderer its ends with `hand_over`, and start relaying.
    fn start(
        fetcher: Fetcher,
        families: &Families,
        process: Option<Child>,
        wake: impl Fn() + Send + 'static,
        hand_over: impl FnOnce(Bootstrap) -> std::io::Result<()>,
    ) -> std::io::Result<Self> {
        let (commands, commands_in) = ipc::channel()?;
        let (messages_out, messages) = ipc::channel()?;
        // The renderer holds the only sender of `messages`: when it dies, receiving fails.
        hand_over(Bootstrap {
            families: families.clone(),
            commands: commands_in,
            messages: messages_out,
        })?;
        let shared = Arc::new(Shared {
            fetcher: Mutex::new(fetcher),
            policy: Mutex::default(),
            glyphs: Mutex::default(),
            local: Mutex::default(),
            process: process.map(Mutex::new),
            stopped: Mutex::new(None),
            gone: AtomicBool::new(false),
            fetches: AtomicUsize::new(0),
        });
        let (events_out, events) = mpsc::channel();
        let host = Arc::clone(&shared);
        thread::Builder::new()
            .name("renderer host".into())
            .spawn(move || relay(&messages, &host, &events_out, &wake))?;
        Ok(Renderer {
            commands,
            events,
            shared,
            #[cfg(test)]
            thread: None,
        })
    }

    pub fn send(&self, message: ToRenderer) {
        if let ToRenderer::Navigate { request, url } = &message {
            debug_assert!(self.serves(url), "{url} needs a new renderer");
            self.shared
                .local
                .lock()
                .unwrap()
                .get_or_insert(net::is_file(url));
            *self.shared.policy.lock().unwrap() = Policy {
                request: *request,
                navigating: Some(url.clone()),
                ..Policy::default()
            };
        }
        let _ = self.commands.send(message);
    }

    /// May this renderer load `url`? Not if it has shown local files and `url` is on the
    /// web, or the other way round.
    pub fn serves(&self, url: &str) -> bool {
        let local = *self.shared.local.lock().unwrap();
        local.is_none_or(|local| local == net::is_file(url))
    }

    /// The glyph images its frames use.
    pub fn glyphs(&self) -> MutexGuard<'_, GlyphStore> {
        self.shared.glyphs.lock().unwrap()
    }

    /// Let `url`'s host past certificate errors from now on: the user chose "Proceed".
    pub fn allow_invalid_certificate(&self, url: &str) {
        self.shared
            .fetcher
            .lock()
            .unwrap()
            .allow_invalid_certificate(url);
    }

    /// Is the renderer dead, or stopped?
    pub fn is_gone(&self) -> bool {
        self.shared.gone.load(Ordering::SeqCst)
    }

    #[cfg(test)]
    pub fn shutdown(mut self) -> thread::Result<()> {
        self.send(ToRenderer::Shutdown);
        self.thread.take().map_or(Ok(()), thread::JoinHandle::join)
    }
}

impl Drop for Renderer {
    fn drop(&mut self) {
        // A renderer stuck in a script never reads `Shutdown`: kill it outright.
        let _ = self.commands.send(ToRenderer::Shutdown);
        self.shared.kill("the tab was closed");
    }
}

impl Shared {
    fn kill(&self, reason: &str) {
        let mut stopped = self.stopped.lock().unwrap();
        if stopped.is_none() && !self.gone.load(Ordering::SeqCst) {
            *stopped = Some(reason.to_owned());
        }
        if let Some(process) = &self.process {
            let _ = process.lock().unwrap().kill();
        }
    }

    /// Why the renderer went away.
    fn epitaph(&self) -> String {
        if let Some(reason) = self.stopped.lock().unwrap().clone() {
            return format!("The page was stopped: {reason}.");
        }
        let Some(process) = &self.process else {
            return "The page's renderer stopped.".to_owned();
        };
        let mut child = process.lock().unwrap();
        // It closed its channel: it is exiting, or it should be. Give it a moment, so a crash
        // is reported as one, then make sure.
        let deadline = Instant::now() + Duration::from_secs(1);
        while matches!(child.try_wait(), Ok(None)) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        let _ = child.kill();
        match child.wait() {
            // SIGSYS: a system call the sandbox forbids.
            Ok(s) if s.signal() == Some(31) => {
                "The page's renderer broke the sandbox (a forbidden system call).".to_owned()
            }
            Ok(s) if s.signal().is_some() => format!(
                "The page's renderer crashed (signal {}).",
                s.signal().unwrap_or_default()
            ),
            Ok(s) => format!(
                "The page's renderer exited (code {}).",
                s.code().unwrap_or_default()
            ),
            Err(e) => format!("The page's renderer is gone: {e}."),
        }
    }
}

/// Wait for a new renderer to connect, unless it dies or takes too long first.
fn accept(
    server: IpcOneShotServer<IpcSender<Bootstrap>>,
    name: &str,
    child: &mut Child,
) -> std::io::Result<IpcSender<Bootstrap>> {
    let (accepted, connection) = mpsc::channel();
    thread::spawn(move || {
        let _ = accepted.send(server.accept());
    });
    let deadline = Instant::now() + CONNECT_TIMEOUT;
    let failure = loop {
        match connection.recv_timeout(Duration::from_millis(20)) {
            Ok(Ok((_, boot))) => return Ok(boot),
            Ok(Err(e)) => break e.to_string(),
            Err(RecvTimeoutError::Timeout) => {
                if let Some(status) = child.try_wait()? {
                    break format!("renderer exited before connecting: {status}");
                }
                if Instant::now() > deadline {
                    break "renderer did not connect in time".to_owned();
                }
            }
            Err(RecvTimeoutError::Disconnected) => break "accept failed".to_owned(),
        }
    };
    // Unblock the accepting thread with a connection of our own.
    if let (Ok(unblock), Ok((dummy, _))) = (
        IpcSender::<IpcSender<Bootstrap>>::connect(name.to_owned()),
        ipc::channel::<Bootstrap>(),
    ) {
        let _ = unblock.send(dummy);
    }
    Err(std::io::Error::other(failure))
}

/// The host thread: pass the renderer's messages on, serve its fetches, report its death.
fn relay(
    messages: &IpcReceiver<(u64, FromRenderer)>,
    shared: &Arc<Shared>,
    events: &Sender<Event>,
    wake: &(dyn Fn() + Send),
) {
    let tell = |event| {
        if events.send(event).is_ok() {
            wake();
        }
    };
    // Until the renderer goes, or we stop it (then its messages are not wanted).
    while shared.stopped.lock().unwrap().is_none() {
        let Ok((request, mut message)) = messages.recv() else {
            break;
        };
        if let FromRenderer::Frame {
            frame: Some(frame), ..
        } = &mut message
        {
            let images = std::mem::take(&mut frame.glyphs);
            if shared.glyphs.lock().unwrap().add(images).is_err() {
                shared.kill("its renderer sent malformed glyphs");
                continue;
            }
        }
        if let FromRenderer::Fetch {
            url,
            document,
            reply,
        } = message
        {
            fetch(shared, url, document, reply);
            continue;
        }
        let verdict = judge(&shared.policy.lock().unwrap(), request, &message);
        match verdict {
            Verdict::Pass => tell(Event::Message(request, message)),
            Verdict::Stale => {}
            Verdict::Kill(why) => shared.kill(why),
        }
    }
    shared.gone.store(true, Ordering::SeqCst);
    tell(Event::Gone(shared.epitaph()));
}

/// Check a message against what the browser knows. The page a renderer reports loading
/// becomes the URL that later navigations are judged against, so it must be the one the
/// browser fetched.
fn judge(policy: &Policy, request: u64, message: &FromRenderer) -> Verdict {
    match message {
        FromRenderer::Loaded { request: r, .. } if *r != request => {
            Verdict::Kill("its renderer sent a malformed message")
        }
        _ if request != policy.request => Verdict::Stale,
        FromRenderer::Loaded { url, .. } if url != policy.base() => {
            Verdict::Kill("its renderer lied about its page")
        }
        // Links are resolved by an honest renderer: anything else is an attempt to reach
        // the disk through a spelling the browser might not recognise.
        FromRenderer::Navigate(url) if !canonical(policy, url) => {
            Verdict::Kill("its renderer sent a malformed URL")
        }
        FromRenderer::Navigate(url) if !may_load(policy.base(), url) => {
            eprintln!("blocked: {} may not open {url}", policy.base());
            Verdict::Stale
        }
        FromRenderer::Proceed(target) if policy.cert_error.as_ref() != Some(target) => {
            eprintln!("blocked: renderer asked to proceed past {target}");
            Verdict::Stale
        }
        FromRenderer::Frame {
            frame: Some(frame), ..
        } if frame.check().is_err() => Verdict::Kill("its renderer sent a malformed frame"),
        FromRenderer::Frame { height, .. } if !height.is_finite() || *height < 0.0 => {
            Verdict::Kill("its renderer sent a malformed frame")
        }
        _ => Verdict::Pass,
    }
}

/// Is `url` absolute and in the form the URL parser writes it?
fn canonical(policy: &Policy, url: &str) -> bool {
    net::resolve(policy.base(), url).as_deref() == Some(url)
}

/// Fetch for the renderer on a worker thread, if the browser allows it.
fn fetch(shared: &Arc<Shared>, url: String, document: bool, reply: IpcSender<FetchResult>) {
    let refuse = |why: &str| {
        eprintln!("blocked: renderer fetch of {url}: {why}");
        let _ = reply.send(Err(net::Error::new(Code::Failed, why)));
    };
    let request = {
        let mut policy = shared.policy.lock().unwrap();
        if document {
            // One document per navigation, and only the one the browser asked for.
            if policy.navigating.as_deref() != Some(url.as_str()) || policy.page.is_some() {
                return refuse("not the page being loaded");
            }
            policy.page = Some(url.clone());
        } else if !canonical(&policy, &url) {
            drop(policy);
            refuse("not a resolved URL");
            return shared.kill("its renderer sent a malformed URL");
        } else if !may_load(policy.base(), &url) {
            return refuse("not allowed from this page");
        }
        policy.request
    };
    if shared.fetches.fetch_add(1, Ordering::SeqCst) >= MAX_FETCHES {
        shared.fetches.fetch_sub(1, Ordering::SeqCst);
        return refuse("too many fetches at once");
    }
    let fetcher = shared.fetcher.lock().unwrap().clone();
    let shared = Arc::clone(shared);
    thread::spawn(move || {
        let result = if document {
            fetcher.fetch_document(&url)
        } else {
            fetcher.fetch(&url)
        };
        if document {
            let mut policy = shared.policy.lock().unwrap();
            if policy.request == request {
                match &result {
                    Ok(response) => policy.page = Some(response.url.clone()),
                    Err(e) if e.code.is_cert() => {
                        policy.cert_error = Some(e.url.clone().unwrap_or_else(|| url.clone()));
                    }
                    Err(_) => {}
                }
            }
        }
        shared.fetches.fetch_sub(1, Ordering::SeqCst);
        let _ = reply.send(result);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::Receiver;

    const TIMEOUT: Duration = Duration::from_secs(5);

    fn start(fixture: &str) -> (Renderer, Receiver<()>, String) {
        let font = include_bytes!("../../../tests/fonts/Ahem.ttf").to_vec();
        let fonts = layout::fonts_from_data(vec![font]);
        let (wake, wakes) = mpsc::channel();
        let renderer = Renderer::spawn_thread(Fetcher::default(), &fonts, move || {
            let _ = wake.send(());
        });
        let url = format!("file://{}/{fixture}", env!("CARGO_MANIFEST_DIR"));
        renderer.send(ToRenderer::Resize((800.0, 600.0)));
        renderer.send(ToRenderer::Navigate {
            request: 1,
            url: url.clone(),
        });
        (renderer, wakes, url)
    }

    fn receive(renderer: &Renderer, wakes: &Receiver<()>) -> FromRenderer {
        wakes.recv_timeout(TIMEOUT).expect("renderer did not wake");
        match renderer.events.recv_timeout(TIMEOUT).unwrap() {
            Event::Message(request, message) => {
                assert_eq!(request, 1);
                message
            }
            Event::Gone(why) => panic!("renderer gone: {why}"),
        }
    }

    fn gone(renderer: &Renderer) -> String {
        loop {
            match renderer
                .events
                .recv_timeout(TIMEOUT)
                .expect("renderer should go")
            {
                Event::Gone(why) => return why,
                Event::Message(..) => {}
            }
        }
    }

    #[test]
    fn crash_is_reported() {
        let fonts = layout::fonts_from_data(Vec::new());
        let renderer = Renderer::spawn_thread(Fetcher::default(), &fonts, || {});
        renderer.send(ToRenderer::Navigate {
            request: 1,
            url: crate::renderer::CRASH.into(),
        });
        assert!(gone(&renderer).contains("renderer stopped"));
        assert!(renderer.is_gone());
    }

    /// A compromised renderer, played by the test, that was asked to load `url`.
    fn hostile(url: &str) -> (Renderer, Bootstrap) {
        let mut boot = None;
        let start = |b| {
            boot = Some(b);
            Ok(())
        };
        let families = Default::default();
        let renderer = Renderer::start(Fetcher::default(), &families, None, || {}, start).unwrap();
        renderer.send(ToRenderer::Navigate {
            request: 1,
            url: url.into(),
        });
        (renderer, boot.unwrap())
    }

    /// The browser refuses what the page couldn't do, and stops the renderer when it sends
    /// garbage.
    #[test]
    fn hostile_renderer_requests_are_refused() {
        let (renderer, boot) = hostile("https://example.test/");
        let fetch = |url: &str, document| {
            let (reply, result) = ipc::channel().unwrap();
            let url = url.to_owned();
            let message = FromRenderer::Fetch {
                url,
                document,
                reply,
            };
            boot.messages.send((1, message)).unwrap();
            result.recv().unwrap()
        };
        assert!(fetch("file:///etc/passwd", true).is_err());
        assert!(fetch("https://other.test/", true).is_err());
        assert!(fetch("file:///etc/passwd", false).is_err());

        // Proceed past a certificate error the browser never saw, or open a file: dropped.
        let send = |message| boot.messages.send((1, message)).unwrap();
        send(FromRenderer::Proceed("https://example.test/".into()));
        send(FromRenderer::Navigate("file:///etc/passwd".into()));
        send(FromRenderer::Hover(None));
        assert!(matches!(
            renderer.events.recv_timeout(TIMEOUT).unwrap(),
            Event::Message(1, FromRenderer::Hover(None))
        ));
    }

    /// Other spellings of a file, which no honest renderer sends (it resolves URLs first):
    /// refused, and the renderer stopped.
    #[test]
    fn unresolved_urls_stop_the_renderer() {
        for url in ["/etc/passwd", "FILE:///etc/passwd", " file:///etc/passwd"] {
            let (renderer, boot) = hostile("https://example.test/");
            let (reply, result) = ipc::channel().unwrap();
            let fetch = FromRenderer::Fetch {
                url: url.into(),
                document: false,
                reply,
            };
            boot.messages.send((1, fetch)).unwrap();
            assert!(result.recv().unwrap().is_err(), "{url}");
            assert!(gone(&renderer).contains("malformed URL"), "{url}");

            let (renderer, boot) = hostile("https://example.test/");
            let navigate = FromRenderer::Navigate(url.into());
            boot.messages.send((1, navigate)).unwrap();
            assert!(gone(&renderer).contains("malformed URL"), "{url}");
        }
    }

    #[test]
    fn renderers_serve_files_or_the_web_not_both() {
        let (renderer, _boot) = hostile("https://example.test/");
        assert!(renderer.serves("https://other.test/"));
        assert!(!renderer.serves("file:///tmp/a.html"));
        assert!(!renderer.serves("/tmp/a.html"));
        let (renderer, _boot) = hostile("/tmp/a.html");
        assert!(renderer.serves("file:///tmp/b.html"));
        assert!(!renderer.serves("https://example.test/"));
    }

    /// Each glyph image is sent once, in the first frame that uses it: images in a frame
    /// for an abandoned navigation are kept for later frames.
    #[test]
    fn glyphs_of_stale_frames_are_kept() {
        let (renderer, boot) = hostile("https://example.test/");
        renderer.send(ToRenderer::Navigate {
            request: 2,
            url: "https://example.test/".into(),
        });
        let mut frame = paint::wire::Frame::default();
        frame.glyphs.push(paint::wire::GlyphImage {
            id: 7,
            left: 0,
            top: 0,
            width: 1,
            height: 1,
            color: false,
            data: vec![255],
        });
        let stale = FromRenderer::Frame {
            frame: Some(frame),
            height: 0.0,
            title: None,
        };
        boot.messages.send((1, stale)).unwrap();
        boot.messages.send((2, FromRenderer::Hover(None))).unwrap();
        assert!(matches!(
            renderer.events.recv_timeout(TIMEOUT).unwrap(),
            Event::Message(2, FromRenderer::Hover(None))
        ));
        assert!(renderer.glyphs().contains(7));
    }

    #[test]
    fn malformed_frame_stops_the_renderer() {
        let (renderer, boot) = hostile("https://example.test/");
        let send = |message| boot.messages.send((1, message)).unwrap();
        let mut frame = paint::wire::Frame::default();
        frame.ops.push(paint::wire::Op::EndClip);
        send(FromRenderer::Frame {
            frame: Some(frame),
            height: 0.0,
            title: None,
        });
        send(FromRenderer::Hover(None));
        assert!(gone(&renderer).contains("malformed frame"));
    }

    /// Claiming to show a `file:` page would let a renderer open other files.
    #[test]
    fn renderer_cannot_choose_its_origin() {
        let (renderer, boot) = hostile("https://example.test/");
        let loaded = |request, url: &str| FromRenderer::Loaded {
            request,
            url: url.into(),
            title: None,
        };
        let send = |request, message| boot.messages.send((request, message)).unwrap();
        // Stale, from before this navigation: dropped.
        send(0, loaded(0, "file:///home/"));
        send(1, loaded(1, "https://example.test/"));
        assert!(matches!(
            renderer.events.recv_timeout(TIMEOUT).unwrap(),
            Event::Message(1, FromRenderer::Loaded { url, .. }) if url == "https://example.test/"
        ));
        send(1, loaded(1, "file:///home/"));
        send(1, FromRenderer::Navigate("file:///etc/passwd".into()));
        assert!(gone(&renderer).contains("lied about its page"));
    }

    #[test]
    fn timer_updates_the_frame_after_load() {
        let started = Instant::now();
        let (renderer, wakes, expected_url) = start("tests/fixtures/renderer-timer.html");
        assert!(matches!(
            receive(&renderer, &wakes),
            FromRenderer::Loaded { request: 1, url, title: Some(title) }
                if url == expected_url && title == "Timer"
        ));
        let frame = || {
            let FromRenderer::Frame {
                frame: Some(frame),
                title,
                ..
            } = receive(&renderer, &wakes)
            else {
                panic!("expected a frame");
            };
            frame.check().unwrap();
            (frame, title)
        };
        // The host keeps every glyph image the frames draw.
        let drawn = |f: &paint::wire::Frame| {
            let glyphs = renderer.glyphs();
            let lines = f.ops.iter().filter_map(|op| match op {
                paint::wire::Op::Line { glyphs, .. } => Some(glyphs),
                _ => None,
            });
            lines.flatten().all(|g| glyphs.contains(g.id))
        };
        let (first, title) = frame();
        assert!(first.glyphs.is_empty() && drawn(&first));
        assert_eq!(title.as_deref(), Some("Timer"));
        let (second, title) = frame();
        assert!(drawn(&second));
        assert_eq!(title.as_deref(), Some("Timer finished"));
        assert!(started.elapsed() >= Duration::from_millis(50));
        renderer.shutdown().unwrap();
    }

    #[test]
    fn renderer_clicks_dispatch_listeners_and_cancel_navigation() {
        let (renderer, wakes, _) = start("../../tests/pages/todo.html");
        assert!(matches!(
            receive(&renderer, &wakes),
            FromRenderer::Loaded { .. }
        ));
        let lines = |message| match message {
            FromRenderer::Frame {
                frame: Some(frame), ..
            } => frame
                .ops
                .iter()
                .filter(|op| matches!(op, paint::wire::Op::Line { .. }))
                .count(),
            _ => panic!("expected a frame"),
        };
        let before = lines(receive(&renderer, &wakes));
        renderer.send(ToRenderer::Click {
            x: 5.0,
            y: 5.0,
            scroll_y: 0.0,
        });
        // The click adds "Item 3": more lines of text.
        assert!(lines(receive(&renderer, &wakes)) > before);
        renderer.send(ToRenderer::Click {
            x: 5.0,
            y: 45.0,
            scroll_y: 0.0,
        });
        renderer.send(ToRenderer::Hover { x: 5.0, y: 45.0 });
        assert!(matches!(
            receive(&renderer, &wakes),
            FromRenderer::Hover(Some(_))
        ));
        renderer.shutdown().unwrap();
    }

    #[test]
    fn clicks_request_absolute_navigation_without_granting_certificate_exceptions() {
        let (renderer, wakes, url) = start("tests/fixtures/renderer-links.html");
        assert!(matches!(
            receive(&renderer, &wakes),
            FromRenderer::Loaded { .. }
        ));
        assert!(matches!(
            receive(&renderer, &wakes),
            FromRenderer::Frame { .. }
        ));

        renderer.send(ToRenderer::Resize((400.0, 600.0)));
        assert!(matches!(
            receive(&renderer, &wakes),
            FromRenderer::Frame { .. }
        ));
        let expected_url = net::resolve(&url, "renderer-timer.html").unwrap();
        renderer.send(ToRenderer::Hover { x: 205.0, y: 5.0 });
        assert!(matches!(
            receive(&renderer, &wakes),
            FromRenderer::Hover(Some(url)) if url == expected_url
        ));
        renderer.send(ToRenderer::Click {
            x: 205.0,
            y: 5.0,
            scroll_y: 0.0,
        });
        assert!(matches!(
            receive(&renderer, &wakes),
            FromRenderer::Navigate(url) if url == expected_url
        ));
        renderer.send(ToRenderer::Click {
            x: 5.0,
            y: 15.0,
            scroll_y: 0.0,
        });
        assert!(matches!(
            receive(&renderer, &wakes),
            FromRenderer::Navigate(url) if url == "about:proceed"
        ));
        renderer.shutdown().unwrap();
    }
}
