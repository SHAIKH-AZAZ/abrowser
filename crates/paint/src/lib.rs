//! blink/core/paint + cc/raster: the fragment tree becomes a display list (what to draw, in
//! order), which is then rasterized into pixels with tiny-skia.
//!
//! Paint order follows CSS 2.1 Appendix E for in-flow blocks: every box's background and
//! borders in tree order first, then all text, so text is never hidden by a later box.

use std::fmt::Write as _;

use cosmic_text::{Color, FontSystem, PhysicalGlyph, Renderer, SwashCache, render_decoration};
use dom::{Document, NodeId};
use layout::{Fragment, Paragraph, Rect};
use style::{BorderStyle, ComputedStyle, Rgba};
use tiny_skia::{Paint, Pixmap, PremultipliedColorU8, Transform};

pub enum Item<'a> {
    /// A filled rectangle: a background, or one side of a border.
    Rect {
        rect: Rect,
        color: Rgba,
    },
    Text(&'a Paragraph),
}

pub struct DisplayList<'a> {
    /// The canvas colour, from the root element (or `<body>`) background.
    pub canvas: Rgba,
    pub items: Vec<Item<'a>>,
}

const WHITE: Rgba = Rgba {
    r: 255,
    g: 255,
    b: 255,
    a: 255,
};

pub fn build<'a>(
    doc: &Document,
    styles: &[Option<ComputedStyle>],
    root: &'a Fragment,
) -> DisplayList<'a> {
    // CSS Backgrounds §2.11.2: the root's background paints the whole canvas; if it has
    // none, an HTML `<body>`'s background does instead.
    let background = |n: NodeId| styles[n].as_ref().map(|s| s.background_color);
    let body = root
        .children
        .iter()
        .filter_map(|c| c.node)
        .find(|&n| doc.tag(n) == Some("body"));
    let canvas_node = root
        .node
        .filter(|&n| background(n).is_some_and(|c| c.a > 0))
        .or(body);
    let canvas = canvas_node.and_then(background).filter(|c| c.a > 0);

    let mut list = DisplayList {
        canvas: canvas.map_or(WHITE, |c| over(c, WHITE)),
        items: Vec::new(),
    };
    boxes(styles, root, canvas_node, &mut list.items);
    texts(root, &mut list.items);
    list
}

fn boxes<'a>(
    styles: &[Option<ComputedStyle>],
    fragment: &'a Fragment,
    canvas_node: Option<NodeId>,
    out: &mut Vec<Item<'a>>,
) {
    if let Some(node) = fragment.node
        && let Some(style) = &styles[node]
    {
        let r = fragment.rect;
        if Some(node) != canvas_node && style.background_color.a > 0 {
            out.push(Item::Rect {
                rect: r,
                color: style.background_color,
            });
        }
        let [top, right, bottom, left] = style.border_width;
        let inner = r.height - top - bottom;
        // TODO(spec): dotted, dashed, double, groove, ridge, inset and outset paint solid;
        // corners are square instead of mitred.
        let sides = [
            (0, Rect { height: top, ..r }),
            (
                2,
                Rect {
                    y: r.y + r.height - bottom,
                    height: bottom,
                    ..r
                },
            ),
            (
                3,
                Rect {
                    y: r.y + top,
                    width: left,
                    height: inner,
                    ..r
                },
            ),
            (
                1,
                Rect {
                    x: r.x + r.width - right,
                    y: r.y + top,
                    width: right,
                    height: inner,
                },
            ),
        ];
        for (side, rect) in sides {
            let shown = !matches!(
                style.border_style[side],
                BorderStyle::None | BorderStyle::Hidden
            );
            let color = style.border_color[side];
            if shown && color.a > 0 && rect.width > 0.0 && rect.height > 0.0 {
                out.push(Item::Rect { rect, color });
            }
        }
    }
    for child in &fragment.children {
        boxes(styles, child, canvas_node, out);
    }
}

fn texts<'a>(fragment: &'a Fragment, out: &mut Vec<Item<'a>>) {
    if let Some(p) = &fragment.text {
        out.push(Item::Text(p));
    }
    for child in &fragment.children {
        texts(child, out);
    }
}

/// Draw `list` into `pixmap`, with page point (0, 0) at pixmap point `origin`.
pub fn raster(
    list: &DisplayList,
    pixmap: &mut Pixmap,
    fonts: &mut FontSystem,
    cache: &mut SwashCache,
    origin: (f32, f32),
) {
    let Rgba { r, g, b, a } = list.canvas;
    pixmap.fill(tiny_skia::Color::from_rgba8(r, g, b, a));
    for item in &list.items {
        match item {
            Item::Rect { rect, color } => {
                let moved = Rect {
                    x: rect.x + origin.0,
                    y: rect.y + origin.1,
                    ..*rect
                };
                fill_rect(pixmap, moved, *color);
            }
            Item::Text(p) => {
                let (x, y) = (p.x + origin.0, p.y + origin.1);
                draw_text(pixmap, fonts, cache, &p.buffer, x, y);
            }
        }
    }
}

pub fn fill_rect(pixmap: &mut Pixmap, rect: Rect, Rgba { r, g, b, a }: Rgba) {
    let Some(rect) = tiny_skia::Rect::from_xywh(rect.x, rect.y, rect.width, rect.height) else {
        return;
    };
    let mut paint = Paint::default();
    paint.set_color_rgba8(r, g, b, a);
    paint.anti_alias = false;
    pixmap.fill_rect(rect, &paint, Transform::identity(), None);
}

/// Draw shaped text with its top-left at (`x`, `y`). Lines outside the pixmap are skipped.
pub fn draw_text(
    pixmap: &mut Pixmap,
    fonts: &mut FontSystem,
    cache: &mut SwashCache,
    buffer: &cosmic_text::Buffer,
    x: f32,
    y: f32,
) {
    let height = pixmap.height() as f32;
    let mut renderer = TextRenderer {
        pixmap,
        fonts,
        cache,
        offset: (x.round() as i32, y.round() as i32),
    };
    for run in buffer.layout_runs() {
        let top = y + run.line_top;
        if top > height || top + run.line_height < 0.0 {
            continue;
        }
        for glyph in run.glyphs {
            let color = glyph.color_opt.unwrap_or(Color::rgb(0, 0, 0));
            renderer.glyph(glyph.physical((x, y + run.line_y), 1.0), color);
        }
        // Decorations come after glyphs, so a line-through is drawn over them.
        render_decoration(&mut renderer, &run, Color::rgb(0, 0, 0));
    }
}

struct TextRenderer<'a> {
    pixmap: &'a mut Pixmap,
    fonts: &'a mut FontSystem,
    cache: &'a mut SwashCache,
    /// Added to decoration rectangles, which cosmic-text gives relative to the buffer.
    offset: (i32, i32),
}

impl Renderer for TextRenderer<'_> {
    fn rectangle(&mut self, x: i32, y: i32, w: u32, h: u32, color: Color) {
        let (ox, oy) = self.offset;
        for py in y + oy..y + oy + h as i32 {
            for px in x + ox..x + ox + w as i32 {
                blend(self.pixmap, px, py, color);
            }
        }
    }

    fn glyph(&mut self, glyph: PhysicalGlyph, color: Color) {
        let pixmap = &mut *self.pixmap;
        self.cache
            .with_pixels(self.fonts, glyph.cache_key, color, |x, y, c| {
                blend(pixmap, glyph.x + x, glyph.y + y, c);
            });
    }
}

/// Source-over blend of one pixel (`color` is not premultiplied).
fn blend(pixmap: &mut Pixmap, x: i32, y: i32, color: Color) {
    let (width, height) = (pixmap.width() as i32, pixmap.height() as i32);
    if x < 0 || y < 0 || x >= width || y >= height || color.a() == 0 {
        return;
    }
    let pixel = &mut pixmap.pixels_mut()[(y * width + x) as usize];
    let alpha = u32::from(color.a());
    let mix =
        |src: u8, dst: u8| ((u32::from(src) * alpha + u32::from(dst) * (255 - alpha)) / 255) as u8;
    let out_alpha = (alpha + u32::from(pixel.alpha()) * (255 - alpha) / 255) as u8;
    let [r, g, b] = [
        mix(color.r(), pixel.red()),
        mix(color.g(), pixel.green()),
        mix(color.b(), pixel.blue()),
    ]
    .map(|c| c.min(out_alpha));
    if let Some(blended) = PremultipliedColorU8::from_rgba(r, g, b, out_alpha) {
        *pixel = blended;
    }
}

/// `top` composited over an opaque `bottom`.
fn over(top: Rgba, bottom: Rgba) -> Rgba {
    let a = u32::from(top.a);
    let mix = |t: u8, b: u8| ((u32::from(t) * a + u32::from(b) * (255 - a)) / 255) as u8;
    Rgba {
        r: mix(top.r, bottom.r),
        g: mix(top.g, bottom.g),
        b: mix(top.b, bottom.b),
        a: 255,
    }
}

/// The display list as text, one item per line, for snapshot tests.
pub fn dump(list: &DisplayList) -> String {
    let n = |v: f32| (v * 100.0).round() / 100.0;
    let mut out = format!("canvas {}\n", list.canvas);
    for item in &list.items {
        let _ = match item {
            Item::Rect { rect: r, color } => {
                let (x, y, w, h) = (n(r.x), n(r.y), n(r.width), n(r.height));
                writeln!(out, "rect {x},{y} {w}x{h} {color}")
            }
            Item::Text(p) => {
                let first = p.buffer.layout_runs().next().map_or("", |run| run.text);
                let lines = p.buffer.layout_runs().count();
                writeln!(out, "text {},{} {lines} line(s) {first:?}", n(p.x), n(p.y))
            }
        };
    }
    out
}

#[cfg(test)]
mod tests {
    /// The display list dump for `html`, laid out in 800x600.
    fn paint(html: &str) -> String {
        let doc = dom::parse(html);
        let styles = style::compute(&doc, &[]);
        let ahem = include_bytes!("../../../tests/fonts/Ahem.ttf").to_vec();
        let mut fonts = layout::fonts_from_data(vec![ahem]);
        let root = layout::layout(&doc, &styles, &mut fonts, (800.0, 600.0)).unwrap();
        super::dump(&super::build(&doc, &styles, &root))
    }

    #[test]
    fn canvas_takes_the_root_or_body_background() {
        // The root's background wins; the body then paints its own as a box.
        let both = "<html style='background: red'><body style='background: blue; margin: 0; height: 10px'>";
        assert_eq!(
            paint(both),
            "canvas rgb(255, 0, 0)\nrect 0,0 800x10 rgb(0, 0, 255)\n"
        );
        // Neither: a white canvas and nothing else.
        assert_eq!(paint("<p>"), "canvas rgb(255, 255, 255)\n");
        // A translucent background is composited over white, and not painted twice.
        let half = "<body style='background: rgba(0, 0, 0, 0.5)'>";
        assert_eq!(paint(half), "canvas rgb(127, 127, 127)\n");
    }
}
