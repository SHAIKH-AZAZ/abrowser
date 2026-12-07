use std::num::NonZeroU32;
use std::rc::Rc;

use winit::application::ApplicationHandler;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, EventLoop};
use winit::window::{Window, WindowId};

/// Page background, as 0RGB.
const BACKGROUND: u32 = 0x00_20_24_2c;

#[derive(Default)]
struct Shell {
    window: Option<Rc<Window>>,
    surface: Option<softbuffer::Surface<Rc<Window>, Rc<Window>>>,
}

impl Shell {
    fn redraw(&mut self) {
        let (Some(window), Some(surface)) = (&self.window, &mut self.surface) else {
            return;
        };
        let size = window.inner_size();
        let (Some(width), Some(height)) =
            (NonZeroU32::new(size.width), NonZeroU32::new(size.height))
        else {
            return; // minimised
        };
        surface.resize(width, height).expect("resize surface");
        let mut buffer = surface.buffer_mut().expect("get surface buffer");
        buffer.fill(BACKGROUND);
        buffer.present().expect("present buffer");
    }
}

impl ApplicationHandler for Shell {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        let attrs = Window::default_attributes().with_title("rustBrowser");
        let window = Rc::new(event_loop.create_window(attrs).expect("create window"));
        let context = softbuffer::Context::new(window.clone()).expect("softbuffer context");
        self.surface =
            Some(softbuffer::Surface::new(&context, window.clone()).expect("softbuffer surface"));
        self.window = Some(window);
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::Resized(_) => {
                if let Some(window) = &self.window {
                    window.request_redraw();
                }
            }
            WindowEvent::RedrawRequested => self.redraw(),
            _ => {}
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let mut args = std::env::args().skip(1);
    if let Some(stage @ ("--dump-dom" | "--dump-style")) = args.next().as_deref() {
        let url = args
            .next()
            .ok_or("usage: rustbrowser --dump-dom|--dump-style <url or path>")?;
        let doc = dom::parse(&fetch_text(&url)?);
        if stage == "--dump-dom" {
            print!("{}", doc.dump());
        } else {
            let sheets = style::author_sheets(&doc, |href| {
                let css_url = net::resolve(&url, href)?;
                fetch_text(&css_url)
                    .inspect_err(|e| eprintln!("stylesheet {css_url}: {e}"))
                    .ok()
            });
            print!("{}", style::dump(&doc, &style::compute(&doc, &sheets)));
        }
        return Ok(());
    }

    EventLoop::new()?.run_app(&mut Shell::default())?;
    Ok(())
}

/// Fetch a resource as text. TODO(spec): encoding sniffing; UTF-8 assumed for now.
fn fetch_text(url: &str) -> Result<String, net::Error> {
    Ok(String::from_utf8_lossy(&net::fetch(url)?).into_owned())
}
