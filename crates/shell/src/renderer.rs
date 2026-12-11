//! A tab's DOM, script runtime, layout and hit-testing live on its renderer thread.

use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use layout::FontSystem;
use net::Fetcher;
use paint::DisplayList;

use crate::page::{Page, ScriptClock};

pub enum ToRenderer {
    Navigate { request: u64, url: String },
    Resize((f32, f32)),
    Click { x: f32, y: f32, scroll_y: f32 },
    Hover { x: f32, y: f32 },
    SetFetcher(Fetcher),
    Shutdown,
}

pub enum FromRenderer {
    Loaded {
        request: u64,
        url: String,
        title: Option<String>,
    },
    Frame {
        display_list: Option<Arc<DisplayList>>,
        height: f32,
        title: Option<String>,
    },
    Navigate(String),
    Proceed(String),
    Hover(Option<String>),
}

pub struct Renderer {
    commands: Sender<ToRenderer>,
    /// Each message is tagged with the active navigation so the UI can discard stale output.
    pub messages: Receiver<(u64, FromRenderer)>,
    thread: JoinHandle<()>,
}

impl Renderer {
    pub fn spawn(fetcher: Fetcher, fonts: &FontSystem, wake: impl Fn() + Send + 'static) -> Self {
        let (commands, incoming) = mpsc::channel();
        let (outgoing, messages) = mpsc::channel();
        let locale = fonts.locale().to_owned();
        let db = fonts.db().clone();
        // Style, layout and paint recurse over the tree: give them the main thread's room
        // and more, so a deep page can't overflow the stack and take the UI down with it.
        let thread = thread::Builder::new()
            .name("renderer".into())
            .stack_size(64 << 20)
            .spawn(move || {
                // Keep the painter's font IDs and shape with renderer-local caches.
                let fonts = FontSystem::new_with_locale_and_db(locale, db);
                render(incoming, fetcher, fonts, |request, message| {
                    if outgoing.send((request, message)).is_ok() {
                        wake();
                    }
                });
            })
            .expect("spawn the renderer thread");
        Self {
            commands,
            messages,
            thread,
        }
    }

    pub fn send(&self, message: ToRenderer) {
        let _ = self.commands.send(message);
    }

    #[cfg(test)]
    pub fn shutdown(self) -> thread::Result<()> {
        self.send(ToRenderer::Shutdown);
        self.thread.join()
    }

    /// Ask the renderer to stop without waiting: a page stuck in a script never reads the
    /// message, and the process is about to exit anyway.
    // TODO(phase 7): kill the renderer process instead.
    pub fn detach(self) {
        self.send(ToRenderer::Shutdown);
        drop(self.thread);
    }
}

fn render(
    incoming: Receiver<ToRenderer>,
    mut fetcher: Fetcher,
    mut fonts: FontSystem,
    send: impl Fn(u64, FromRenderer),
) {
    let mut page: Option<Page> = None;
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
            Some(wait) => incoming.recv_timeout(wait),
            None => incoming.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        let navigating = matches!(message, Ok(ToRenderer::Navigate { .. }));
        match message {
            Ok(ToRenderer::Navigate { request: id, url }) => {
                drop(page.take());
                request = id;
                page = Some(Page::load(
                    &fetcher,
                    &url,
                    ScriptClock::Real(Instant::now()),
                ));
            }
            Ok(ToRenderer::Resize(size)) => viewport = size,
            Ok(ToRenderer::Click { x, y, scroll_y }) => {
                if let Some(page) = &mut page
                    && let Some(link) = page.click_at(&mut fonts, viewport, (x, y), scroll_y)
                {
                    // Only Page::load can mark a certificate error as eligible for Proceed.
                    let navigation = match page.proceed_target(&link) {
                        Some(target) => FromRenderer::Proceed(target.to_owned()),
                        None => FromRenderer::Navigate(link),
                    };
                    send(request, navigation);
                }
            }
            Ok(ToRenderer::Hover { x, y }) => {
                let link = page
                    .as_mut()
                    .and_then(|page| page.link_at(&mut fonts, viewport, x, y));
                send(request, FromRenderer::Hover(link));
            }
            Ok(ToRenderer::SetFetcher(updated)) => fetcher = updated,
            Ok(ToRenderer::Shutdown) | Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {}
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
                    display_list: page.display_list().cloned(),
                    height: page.height(),
                    title: page.title(),
                },
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TIMEOUT: Duration = Duration::from_secs(5);

    fn start(fixture: &str) -> (Renderer, Receiver<()>, String) {
        let font = include_bytes!("../../../tests/fonts/Ahem.ttf").to_vec();
        let fonts = layout::fonts_from_data(vec![font]);
        let (wake, wakes) = mpsc::channel();
        let renderer = Renderer::spawn(Fetcher::default(), &fonts, move || {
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
        let (request, message) = renderer.messages.recv_timeout(TIMEOUT).unwrap();
        assert_eq!(request, 1);
        message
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
                display_list: Some(list),
                title,
                ..
            } = receive(&renderer, &wakes)
            else {
                panic!("expected a display list");
            };
            (paint::dump(&list), title)
        };
        let (first, title) = frame();
        assert!(first.contains("\"Waiting\""), "{first}");
        assert_eq!(title.as_deref(), Some("Timer"));
        let (second, title) = frame();
        assert!(second.contains("\"Finished\""), "{second}");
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
        assert!(matches!(
            receive(&renderer, &wakes),
            FromRenderer::Frame { .. }
        ));
        renderer.send(ToRenderer::Click {
            x: 5.0,
            y: 5.0,
            scroll_y: 0.0,
        });
        let FromRenderer::Frame {
            display_list: Some(list),
            ..
        } = receive(&renderer, &wakes)
        else {
            panic!("click should produce a new frame")
        };
        assert!(paint::dump(&list).contains("Item 3"));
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
