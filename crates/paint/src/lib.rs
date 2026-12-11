//! blink/core/paint + cc/raster: the fragment tree becomes a display list (what to draw, in
//! order), which is then rasterized into pixels with tiny-skia.
//!
//! Paint order is CSS 2.1 Appendix E. Each stacking context paints its own background, then
//! descendants with negative `z-index`, then its in-flow boxes' backgrounds and borders, then
//! their text, then positioned descendants by `z-index`. A positioned box with `z-index: auto`
//! paints as a unit in that last step, but its own positioned descendants join the enclosing
//! stacking context's list (Blink: `PaintLayer`'s z-order lists).

pub mod wire;

use std::fmt::Write as _;
use std::sync::Arc;

use cosmic_text::{
    Color, FontSystem, LayoutRun, PhysicalGlyph, Renderer, SwashCache, render_decoration,
};
use dom::{Document, NodeId};
use layout::{Fragment, Paragraph, Rect};
use style::{BorderStyle, ComputedStyle, Overflow, PointerEvents, Position, Rgba, Visibility};
use tiny_skia::{
    FillRule, Mask, Paint, PathBuilder, Pixmap, PixmapPaint, PremultipliedColorU8, Transform,
};

/// Horizontal and vertical radius per corner: top-left, top-right, bottom-right, bottom-left.
pub type Radii = [(f32, f32); 4];

pub enum Item {
    /// A filled rectangle: a background, or one side of a border. `node` is whose it is, for
    /// hit-testing: `None` if it takes no clicks (`pointer-events: none`).
    Rect {
        rect: Rect,
        color: Rgba,
        node: Option<NodeId>,
    },
    /// A background with rounded corners.
    RoundRect {
        rect: Rect,
        radii: Radii,
        color: Rgba,
        node: Option<NodeId>,
    },
    /// A border with rounded corners: between the outline and the inset one.
    Ring {
        rect: Rect,
        radii: Radii,
        widths: [f32; 4],
        color: Rgba,
        node: Option<NodeId>,
    },
    /// Text, except glyphs styled by the `hidden` elements (`visibility: hidden`). Glyphs of
    /// `inert` elements are painted but take no clicks (`pointer-events: none`).
    Text {
        paragraph: Arc<Paragraph>,
        hidden: Vec<NodeId>,
        inert: Vec<NodeId>,
    },
    /// Clip what follows, until the matching `EndClip`, to a (rounded) rectangle.
    Clip {
        rect: Rect,
        radii: Radii,
    },
    EndClip,
    /// Draw what follows, until `EndLayer`, apart; then composite it at `opacity`.
    Layer {
        opacity: f32,
    },
    EndLayer,
}

pub struct DisplayList {
    /// The canvas colour, from the root element (or `<body>`) background.
    pub canvas: Rgba,
    pub items: Vec<Item>,
}

const WHITE: Rgba = Rgba {
    r: 255,
    g: 255,
    b: 255,
    a: 255,
};

pub fn build(doc: &Document, styles: &[Option<ComputedStyle>], root: &Fragment) -> DisplayList {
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

    let mut builder = Builder {
        styles,
        canvas_node,
        items: Vec::new(),
    };
    builder.context(root);
    DisplayList {
        canvas: canvas.map_or(WHITE, |c| over(c, WHITE)),
        items: builder.items,
    }
}

/// A clip on the way down to a box: an ancestor's padding box, when it hides overflow.
type Clip = (Rect, Radii);

/// A descendant painted in a stacking context's z-order steps.
struct Entry<'a> {
    z: i32,
    fragment: &'a Fragment,
    /// A stacking context of its own, or a `z-index: auto` positioned box painted as a unit.
    context: bool,
    /// Clips of the ancestors between it and the stacking context.
    clips: Vec<Clip>,
}

struct Builder<'s> {
    styles: &'s [Option<ComputedStyle>],
    canvas_node: Option<NodeId>,
    items: Vec<Item>,
}

impl Builder<'_> {
    fn style(&self, f: &Fragment) -> Option<&ComputedStyle> {
        f.node.and_then(|n| self.styles[n].as_ref())
    }

    fn positioned(&self, f: &Fragment) -> bool {
        self.style(f)
            .is_some_and(|s| s.position != Position::Static)
    }

    /// Does `f` start a stacking context? Positioned with a `z-index`, translucent, or fixed
    /// or sticky (as Chrome makes them).
    /// TODO(spec): `z-index` on flex and grid items; transforms, filters, `isolation`.
    fn is_context(&self, f: &Fragment) -> bool {
        self.style(f).is_some_and(|s| {
            (s.position != Position::Static && s.z_index.is_some())
                || s.opacity < 1.0
                || matches!(s.position, Position::Fixed | Position::Sticky)
        })
    }

    /// The clip `f` puts on its contents, if its overflow is not visible: its padding box.
    /// TODO(spec): clip only the axis that hides; scroll containers don't scroll.
    fn clip(&self, f: &Fragment) -> Option<Clip> {
        let style = self.style(f)?;
        if style.overflow.iter().all(|o| *o == Overflow::Visible) {
            return None;
        }
        let [t, r, b, l] = style.border_width;
        let rect = Rect {
            x: f.rect.x + l,
            y: f.rect.y + t,
            width: (f.rect.width - l - r).max(0.0),
            height: (f.rect.height - t - b).max(0.0),
        };
        let outer = radii(style, f.rect).unwrap_or_default();
        Some((rect, inset_radii(outer, [t, r, b, l])))
    }

    fn push_clip(&mut self, clip: Option<Clip>) -> bool {
        if let Some((rect, radii)) = clip {
            self.items.push(Item::Clip { rect, radii });
        }
        clip.is_some()
    }

    fn pop_clip(&mut self, pushed: bool) {
        if pushed {
            self.items.push(Item::EndClip);
        }
    }

    /// Paint the stacking context `f` and everything in it.
    fn context(&mut self, f: &Fragment) {
        let opacity = self.style(f).map_or(1.0, |s| s.opacity);
        if opacity < 1.0 {
            self.items.push(Item::Layer { opacity });
        }
        let mut entries = Vec::new();
        self.collect(f, &mut Vec::new(), &mut entries);
        entries.sort_by_key(|e| e.z); // stable: tree order within a z-index
        self.own(f);
        let clipped = self.push_clip(self.clip(f));
        for e in entries.iter().filter(|e| e.z < 0) {
            self.entry(e);
        }
        self.flow_boxes(f);
        self.flow_text(f);
        for e in entries.iter().filter(|e| e.z >= 0) {
            self.entry(e);
        }
        self.pop_clip(clipped);
        if opacity < 1.0 {
            self.items.push(Item::EndLayer);
        }
    }

    /// The z-ordered descendants of a stacking context, below `f`.
    fn collect<'a>(&self, f: &'a Fragment, clips: &mut Vec<Clip>, out: &mut Vec<Entry<'a>>) {
        for child in &f.children {
            // `z-index` only applies to positioned boxes (TODO(spec): and flex/grid items).
            let z = self
                .style(child)
                .filter(|s| s.position != Position::Static)
                .and_then(|s| s.z_index)
                .unwrap_or(0);
            if self.is_context(child) {
                out.push(Entry {
                    z,
                    fragment: child,
                    context: true,
                    clips: clips.clone(),
                });
                continue;
            }
            if self.positioned(child) {
                out.push(Entry {
                    z: 0,
                    fragment: child,
                    context: false,
                    clips: clips.clone(),
                });
            }
            // TODO(spec): an absolute box escapes clips of boxes that aren't its containing
            // block, and these clips are kept regardless.
            let clip = self.clip(child);
            clips.extend(clip);
            self.collect(child, clips, out);
            if clip.is_some() {
                clips.pop();
            }
        }
    }

    fn entry(&mut self, e: &Entry<'_>) {
        for &(rect, radii) in &e.clips {
            self.items.push(Item::Clip { rect, radii });
        }
        if e.context {
            self.context(e.fragment);
        } else {
            self.flow_unit(e.fragment);
        }
        for _ in &e.clips {
            self.items.push(Item::EndClip);
        }
    }

    /// The box and its in-flow contents, painted together.
    fn flow_unit(&mut self, f: &Fragment) {
        self.own(f);
        let clipped = self.push_clip(self.clip(f));
        self.flow_boxes(f);
        self.flow_text(f);
        self.pop_clip(clipped);
    }

    /// Backgrounds and borders of `f`'s in-flow descendants, in tree order. Positioned ones
    /// and stacking contexts are entries. Atomic inlines paint with the paragraph.
    fn flow_boxes(&mut self, f: &Fragment) {
        let atomic_count = f.text.as_ref().map_or(0, |p| p.atomic_count);
        for child in &f.children[atomic_count..] {
            if self.positioned(child) || self.is_context(child) {
                continue;
            }
            self.own(child);
            let clipped = self.push_clip(self.clip(child));
            self.flow_boxes(child);
            self.pop_clip(clipped);
        }
    }

    /// The text of `f` and its in-flow descendants, in tree order.
    fn flow_text(&mut self, f: &Fragment) {
        let mut children = f.children.iter();
        if let Some(paragraph) = &f.text {
            for &(node, r) in &paragraph.boxes {
                let r = Rect {
                    x: paragraph.x + r.x,
                    y: paragraph.y + r.y,
                    ..r
                };
                self.decorate(node, r);
            }
            for child in children.by_ref().take(paragraph.atomic_count) {
                if !self.positioned(child) && !self.is_context(child) {
                    self.flow_unit(child);
                }
            }
            let mut nodes: Vec<NodeId> = paragraph
                .runs
                .iter()
                .map(layout::TextRun::as_layout_run)
                .flat_map(|run| run.glyphs.iter().map(|g| g.metadata))
                .collect();
            nodes.sort_unstable();
            nodes.dedup();
            let styles = self.styles;
            let styled = |test: fn(&ComputedStyle) -> bool| -> Vec<NodeId> {
                let has = |n: &&NodeId| styles[**n].as_ref().is_some_and(test);
                nodes.iter().filter(has).copied().collect()
            };
            let hidden = styled(|s| s.visibility != Visibility::Visible);
            let inert = styled(|s| s.pointer_events == PointerEvents::None);
            self.items.push(Item::Text {
                paragraph: Arc::clone(paragraph),
                hidden,
                inert,
            });
        }
        for child in children {
            if self.positioned(child) || self.is_context(child) {
                continue;
            }
            let clipped = self.push_clip(self.clip(child));
            self.flow_text(child);
            self.pop_clip(clipped);
        }
    }

    /// `f`'s own background and borders.
    fn own(&mut self, f: &Fragment) {
        if let Some(node) = f.node {
            self.decorate(node, f.rect);
        }
    }

    /// The background and borders of `node`'s border box `r`.
    fn decorate(&mut self, node: NodeId, r: Rect) {
        let Some(style) = &self.styles[node] else {
            return;
        };
        if style.visibility != Visibility::Visible {
            return;
        }
        let node = (style.pointer_events != PointerEvents::None).then_some(node);
        let rounded = radii(style, r);
        if node != self.canvas_node && style.background_color.a > 0 {
            let color = style.background_color;
            self.items.push(match rounded {
                Some(radii) => Item::RoundRect {
                    rect: r,
                    radii,
                    color,
                    node,
                },
                None => Item::Rect {
                    rect: r,
                    color,
                    node,
                },
            });
        }
        let shown = |side: usize| {
            !matches!(
                style.border_style[side],
                BorderStyle::None | BorderStyle::Hidden
            ) && style.border_width[side] > 0.0
                && style.border_color[side].a > 0
        };
        if let Some(radii) = rounded {
            // TODO(spec): sides of different colours around rounded corners.
            if let Some(side) = (0..4).find(|&s| shown(s)) {
                let widths =
                    std::array::from_fn(|s| if shown(s) { style.border_width[s] } else { 0.0 });
                self.items.push(Item::Ring {
                    rect: r,
                    radii,
                    widths,
                    color: style.border_color[side],
                    node,
                });
            }
            return;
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
            if shown(side) && rect.width > 0.0 && rect.height > 0.0 {
                let color = style.border_color[side];
                self.items.push(Item::Rect { rect, color, node });
            }
        }
    }
}

/// `style`'s corner radii for border box `rect`, scaled down so that adjacent ones don't
/// overlap (CSS Backgrounds §5.5). `None` if the corners are square.
fn radii(style: &ComputedStyle, rect: Rect) -> Option<Radii> {
    let mut radii: Radii = style.border_radius.map(|[h, v]| {
        let h = h.px(Some(rect.width)).unwrap_or(0.0).max(0.0);
        let v = v.px(Some(rect.height)).unwrap_or(0.0).max(0.0);
        if h == 0.0 || v == 0.0 {
            (0.0, 0.0)
        } else {
            (h, v)
        }
    });
    if radii.iter().all(|&(h, _)| h == 0.0) {
        return None;
    }
    let [tl, tr, br, bl] = radii;
    let fit = |side: f32, a: f32, b: f32| if a + b > 0.0 { side / (a + b) } else { 1.0 };
    let f = [
        fit(rect.width, tl.0, tr.0),
        fit(rect.height, tr.1, br.1),
        fit(rect.width, br.0, bl.0),
        fit(rect.height, bl.1, tl.1),
    ]
    .into_iter()
    .fold(1.0, f32::min);
    if f < 1.0 {
        radii = radii.map(|(h, v)| (h * f, v * f));
    }
    Some(radii)
}

/// The radii of the outline inset by border (or other) `widths`: top, right, bottom, left.
fn inset_radii(radii: Radii, [t, r, b, l]: [f32; 4]) -> Radii {
    let inset = [(l, t), (r, t), (r, b), (l, b)];
    std::array::from_fn(|i| {
        let ((h, v), (dx, dy)) = (radii[i], inset[i]);
        ((h - dx).max(0.0), (v - dy).max(0.0))
    })
}

/// A rectangle with elliptical corners as a closed subpath.
fn rounded_path(pb: &mut PathBuilder, r: Rect, [tl, tr, br, bl]: Radii) {
    // Control points at this fraction of the radius make a cubic close to a quarter ellipse.
    const K: f32 = 0.552_284_8;
    let (x0, y0, x1, y1) = (r.x, r.y, r.x + r.width, r.y + r.height);
    let c = 1.0 - K;
    pb.move_to(x0 + tl.0, y0);
    pb.line_to(x1 - tr.0, y0);
    pb.cubic_to(x1 - tr.0 * c, y0, x1, y0 + tr.1 * c, x1, y0 + tr.1);
    pb.line_to(x1, y1 - br.1);
    pb.cubic_to(x1, y1 - br.1 * c, x1 - br.0 * c, y1, x1 - br.0, y1);
    pb.line_to(x0 + bl.0, y1);
    pb.cubic_to(x0 + bl.0 * c, y1, x0, y1 - bl.1 * c, x0, y1 - bl.1);
    pb.line_to(x0, y0 + tl.1);
    pb.cubic_to(x0, y0 + tl.1 * c, x0 + tl.0 * c, y0, x0 + tl.0, y0);
    pb.close();
}

fn path(r: Rect, radii: Radii) -> Option<tiny_skia::Path> {
    let mut pb = PathBuilder::new();
    rounded_path(&mut pb, r, radii);
    pb.finish()
}

/// The ring between `r`'s rounded outline and the one inset by the border `widths`.
fn ring_path(r: Rect, radii: Radii, widths: [f32; 4]) -> Option<tiny_skia::Path> {
    let [t, right, b, l] = widths;
    let mut pb = PathBuilder::new();
    rounded_path(&mut pb, r, radii);
    let inner = Rect {
        x: r.x + l,
        y: r.y + t,
        width: (r.width - l - right).max(0.0),
        height: (r.height - t - b).max(0.0),
    };
    if inner.width > 0.0 && inner.height > 0.0 {
        rounded_path(&mut pb, inner, inset_radii(radii, widths));
    }
    pb.finish()
}

fn moved(r: Rect, (dx, dy): (f32, f32)) -> Rect {
    Rect {
        x: r.x + dx,
        y: r.y + dy,
        ..r
    }
}

fn paint_of(Rgba { r, g, b, a }: Rgba) -> Paint<'static> {
    let mut paint = Paint::default();
    paint.set_color_rgba8(r, g, b, a);
    paint
}

/// Draw `list` into `pixmap`, with page point (0, 0) at pixmap point `origin`. In-process
/// callers go through the same frame and glyph images a renderer process would send.
pub fn raster(list: &DisplayList, pixmap: &mut Pixmap, fonts: &mut FontSystem, origin: (f32, f32)) {
    let mut atlas = wire::GlyphAtlas::default();
    let mut frame = atlas.encode(list, fonts);
    let mut glyphs = wire::GlyphStore::default();
    glyphs
        .add(std::mem::take(&mut frame.glyphs))
        .expect("our own glyphs are well formed");
    raster_frame(&frame, &glyphs, pixmap, origin);
}

/// Draw a renderer's `frame` into `pixmap`, with page point (0, 0) at pixmap point `origin`,
/// rounded to whole pixels so glyph images land where the renderer placed them.
pub fn raster_frame(
    frame: &wire::Frame,
    glyphs: &wire::GlyphStore,
    pixmap: &mut Pixmap,
    origin: (f32, f32),
) {
    let origin = (origin.0.round(), origin.1.round());
    let [r, g, b, a] = frame.canvas;
    pixmap.fill(tiny_skia::Color::from_rgba8(r, g, b, a));
    let (width, height) = (pixmap.width(), pixmap.height());
    // Layers being drawn (with their opacity), and the clip in force after each `Clip`.
    let mut layers: Vec<(Pixmap, f32)> = Vec::new();
    let mut clips: Vec<Option<Mask>> = Vec::new();
    // Inside this many `opacity: 0` layers: nothing to draw.
    let mut invisible = 0;
    let rect = |[x, y, w, h]: wire::Bounds| {
        moved(
            Rect {
                x,
                y,
                width: w,
                height: h,
            },
            origin,
        )
    };
    let color = |[r, g, b, a]: [u8; 4]| Rgba { r, g, b, a };
    for op in &frame.ops {
        if invisible > 0 {
            match op {
                wire::Op::Layer { .. } => invisible += 1,
                wire::Op::EndLayer => invisible -= 1,
                _ => {}
            }
            continue;
        }
        let mask = clips.last().and_then(Option::as_ref);
        let target = layers.last_mut().map_or(&mut *pixmap, |(p, _)| p);
        let identity = Transform::identity();
        match op {
            wire::Op::Rect { rect: r, color: c } => {
                if let Some(r) = rect_of(rect(*r)) {
                    let mut paint = paint_of(color(*c));
                    paint.anti_alias = false;
                    target.fill_rect(r, &paint, identity, mask);
                }
            }
            wire::Op::RoundRect {
                rect: r,
                radii,
                color: c,
            } => {
                if let Some(path) = path(rect(*r), *radii) {
                    let paint = paint_of(color(*c));
                    target.fill_path(&path, &paint, FillRule::Winding, identity, mask);
                }
            }
            wire::Op::Ring {
                rect: r,
                radii,
                widths,
                color: c,
            } => {
                if let Some(path) = ring_path(rect(*r), *radii, *widths) {
                    let paint = paint_of(color(*c));
                    target.fill_path(&path, &paint, FillRule::EvenOdd, identity, mask);
                }
            }
            wire::Op::Line {
                top,
                bottom,
                glyphs: line,
                decorations,
            } => {
                if top + origin.1 > height as f32 || bottom + origin.1 < 0.0 {
                    continue;
                }
                let (dx, dy) = (origin.0 as i32, origin.1 as i32);
                for glyph in line {
                    if let Some(image) = glyphs.get(glyph.id) {
                        draw_glyph(target, mask, image, glyph, (dx, dy));
                    }
                }
                // Decorations come after glyphs, so a line-through is drawn over them.
                for d in decorations {
                    let [r, g, b, a] = d.color;
                    let c = Color::rgba(r, g, b, a);
                    for py in 0..d.height as i32 {
                        for px in 0..d.width as i32 {
                            blend(target, mask, d.x + dx + px, d.y + dy + py, c);
                        }
                    }
                }
            }
            wire::Op::Clip { rect: r, radii } => {
                let next = path(rect(*r), *radii).and_then(|path| {
                    let mut next = match mask {
                        Some(m) => m.clone(),
                        None => {
                            let mut m = Mask::new(width, height)?;
                            m.data_mut().fill(255);
                            m
                        }
                    };
                    next.intersect_path(&path, FillRule::Winding, true, identity);
                    Some(next)
                });
                // An empty clip rectangle hides everything: an all-zero mask.
                clips.push(next.or_else(|| Mask::new(width, height)));
            }
            wire::Op::EndClip => {
                clips.pop();
            }
            wire::Op::Layer { opacity } if *opacity <= 0.0 => invisible = 1,
            wire::Op::Layer { opacity } => {
                if let Some(layer) = Pixmap::new(width, height) {
                    layers.push((layer, *opacity));
                }
            }
            wire::Op::EndLayer => {
                if let Some((layer, opacity)) = layers.pop() {
                    let target = layers.last_mut().map_or(&mut *pixmap, |(p, _)| p);
                    let paint = PixmapPaint {
                        opacity,
                        ..PixmapPaint::default()
                    };
                    target.draw_pixmap(0, 0, layer.as_ref(), &paint, identity, None);
                }
            }
        }
    }
}

/// Blend a glyph image, as cosmic-text's `SwashCache::with_pixels` would: a mask takes the
/// glyph colour's RGB with the mask as alpha.
fn draw_glyph(
    pixmap: &mut Pixmap,
    mask: Option<&Mask>,
    image: &wire::GlyphImage,
    glyph: &wire::Glyph,
    (dx, dy): (i32, i32),
) {
    let (x, y) = (glyph.x + dx + image.left, glyph.y + dy - image.top);
    let [r, g, b, _] = glyph.color;
    let channels = if image.color { 4 } else { 1 };
    let width = image.width as usize;
    for (i, px) in image.data.chunks_exact(channels).enumerate() {
        let (ox, oy) = ((i % width) as i32, (i / width) as i32);
        let c = match *px {
            [r, g, b, a] => Color::rgba(r, g, b, a),
            [a] => Color::rgba(r, g, b, a),
            _ => continue,
        };
        blend(pixmap, mask, x + ox, y + oy, c);
    }
}

fn rect_of(r: Rect) -> Option<tiny_skia::Rect> {
    tiny_skia::Rect::from_xywh(r.x, r.y, r.width, r.height)
}

pub fn fill_rect(pixmap: &mut Pixmap, rect: Rect, color: Rgba) {
    let Some(rect) = rect_of(rect) else {
        return;
    };
    let mut paint = paint_of(color);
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
    draw(pixmap, fonts, cache, buffer.layout_runs(), (x, y));
}

fn draw<'a>(
    pixmap: &mut Pixmap,
    fonts: &mut FontSystem,
    cache: &mut SwashCache,
    runs: impl Iterator<Item = LayoutRun<'a>>,
    (x, y): (f32, f32),
) {
    let height = pixmap.height() as f32;
    let mut renderer = TextRenderer {
        pixmap,
        fonts,
        cache,
        offset: (x.round() as i32, y.round() as i32),
    };
    for run in runs {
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
                blend(self.pixmap, None, px, py, color);
            }
        }
    }

    fn glyph(&mut self, glyph: PhysicalGlyph, color: Color) {
        let pixmap = &mut *self.pixmap;
        self.cache
            .with_pixels(self.fonts, glyph.cache_key, color, |x, y, c| {
                blend(pixmap, None, glyph.x + x, glyph.y + y, c);
            });
    }
}

/// Source-over blend of one pixel (`color` is not premultiplied), through the clip `mask`.
fn blend(pixmap: &mut Pixmap, mask: Option<&Mask>, x: i32, y: i32, color: Color) {
    let (width, height) = (pixmap.width() as i32, pixmap.height() as i32);
    if x < 0 || y < 0 || x >= width || y >= height || color.a() == 0 {
        return;
    }
    let index = (y * width + x) as usize;
    let coverage = mask.map_or(255, |m| u32::from(m.data()[index]));
    let alpha = u32::from(color.a()) * coverage / 255;
    if alpha == 0 {
        return;
    }
    let pixel = &mut pixmap.pixels_mut()[index];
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

/// The element at page point (`x`, `y`): whose box or glyph is painted there last, inside
/// the clips in force. Hidden boxes and glyphs aren't painted, so aren't hit; `opacity: 0`
/// ones are, as in Chrome.
/// TODO(spec): boxes without a background or border are not hit.
pub fn hit_test(list: &DisplayList, x: f32, y: f32) -> Option<NodeId> {
    let inside = |r: Rect| x >= r.x && x < r.x + r.width && y >= r.y && y < r.y + r.height;
    // Per clip in force: is the point inside it?
    let mut clips: Vec<bool> = Vec::new();
    let mut hit = None;
    for item in &list.items {
        let clipped = clips.iter().any(|inside| !inside);
        match item {
            // TODO(spec): rounded corners are hit as square.
            Item::Clip { rect, .. } => clips.push(inside(*rect)),
            Item::EndClip => {
                clips.pop();
            }
            _ if clipped => {}
            Item::Rect { rect, node, .. }
            | Item::RoundRect { rect, node, .. }
            | Item::Ring { rect, node, .. } => {
                if inside(*rect) && node.is_some() {
                    hit = *node;
                }
            }
            Item::Text {
                paragraph: p,
                hidden,
                inert,
            } => {
                let (px, py) = (x - p.x, y - p.y);
                let glyph = p
                    .runs
                    .iter()
                    .map(layout::TextRun::as_layout_run)
                    .filter(|run| py >= run.line_top && py < run.line_top + run.line_height)
                    .flat_map(|run| run.glyphs.iter())
                    .filter(|g| px >= g.x && px < g.x + g.w)
                    .find(|g| !hidden.contains(&g.metadata) && !inert.contains(&g.metadata));
                if let Some(g) = glyph {
                    hit = Some(g.metadata);
                }
            }
            Item::Layer { .. } | Item::EndLayer => {}
        }
    }
    hit
}

/// The display list as text, one item per line, for snapshot tests.
pub fn dump(list: &DisplayList) -> String {
    let n = |v: f32| (v * 100.0).round() / 100.0;
    let r = |r: &Rect| format!("{},{} {}x{}", n(r.x), n(r.y), n(r.width), n(r.height));
    let radii = |radii: &Radii| {
        let corner = |&(h, v): &(f32, f32)| match h == v {
            true => format!("{}", n(h)),
            false => format!("{}/{}", n(h), n(v)),
        };
        radii.iter().map(corner).collect::<Vec<_>>().join(" ")
    };
    let mut out = format!("canvas {}\n", list.canvas);
    for item in &list.items {
        let _ = match item {
            Item::Rect { rect, color, .. } => writeln!(out, "rect {} {color}", r(rect)),
            Item::RoundRect {
                rect,
                radii: rr,
                color,
                ..
            } => writeln!(out, "rrect {} r={} {color}", r(rect), radii(rr)),
            Item::Ring {
                rect,
                radii: rr,
                widths,
                color,
                ..
            } => writeln!(out, "ring {} r={} w={widths:?} {color}", r(rect), radii(rr)),
            Item::Text {
                paragraph: p,
                hidden,
                ..
            } => {
                let first = &p.first_text;
                let lines = p.runs.len();
                let note = if hidden.is_empty() {
                    ""
                } else {
                    " (part hidden)"
                };
                let (x, y) = (n(p.x), n(p.y));
                writeln!(out, "text {x},{y} {lines} line(s) {first:?}{note}")
            }
            Item::Clip { rect, radii: rr } => writeln!(out, "clip {} r={}", r(rect), radii(rr)),
            Item::EndClip => writeln!(out, "endclip"),
            Item::Layer { opacity } => writeln!(out, "layer {opacity}"),
            Item::EndLayer => writeln!(out, "endlayer"),
        };
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lay_out(html: &str) -> (dom::Document, Vec<Option<ComputedStyle>>, Fragment) {
        let doc = dom::parse(html);
        let styles = style::compute(&doc, &[], &style::Device::default());
        let ahem = include_bytes!("../../../tests/fonts/Ahem.ttf").to_vec();
        let mut fonts = layout::fonts_from_data(vec![ahem]);
        let root = layout::layout(&doc, &styles, &mut fonts, (800.0, 600.0)).unwrap();
        (doc, styles, root)
    }

    /// The display list dump for `html`, laid out in 800x600.
    fn paint(html: &str) -> String {
        let (doc, styles, root) = lay_out(html);
        dump(&build(&doc, &styles, &root))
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

    #[test]
    fn stacking_order() {
        let p = paint(
            "<body style='margin: 0'>\
             <div style='position: relative; height: 10px; background: rgb(1, 1, 1)'>\
               <div style='position: absolute; z-index: -1; height: 5px; width: 5px; background: rgb(2, 2, 2)'></div>\
               <div style='position: absolute; z-index: 5; height: 5px; width: 5px; background: rgb(5, 5, 5)'></div>\
             </div>\
             <div style='position: relative; z-index: 2; height: 10px; background: rgb(3, 3, 3)'></div>\
             <div style='height: 10px; margin-top: -5px; background: rgb(4, 4, 4)'></div>",
        );
        let order: Vec<&str> = p
            .lines()
            .skip(1)
            .filter_map(|l| l.split(' ').nth(3))
            .collect();
        // The z -1 child goes under its z-auto parent's background, and the in-flow box under
        // both positioned ones; the z 5 child, lifted out of its parent, comes last.
        assert_eq!(order.join(" "), "rgb(2, rgb(4, rgb(1, rgb(3, rgb(5,", "{p}");
    }

    #[test]
    fn atomic_inline_paints_between_inline_background_and_text() {
        let (doc, styles, root) = lay_out(
            "<body style='margin:0;font-size:10px;line-height:10px'>\
             <span style='background:red'><span style='display:inline-block;background:blue'>\
             <span style='display:block;background:green'>x</span></span>y</span>",
        );
        let list = build(&doc, &styles, &root);
        let order: Vec<_> = list
            .items
            .iter()
            .map(|item| match item {
                Item::Rect { color, .. } => color.to_string(),
                Item::Text { paragraph, .. } => paragraph.first_text.clone(),
                _ => panic!("unexpected paint item"),
            })
            .collect();
        assert_eq!(
            order,
            [
                "rgb(255, 0, 0)",
                "rgb(0, 0, 255)",
                "rgb(0, 128, 0)",
                "x",
                "y"
            ]
        );
    }

    #[test]
    fn link_inside_atomic_inline_hit_tests_at_its_position() {
        let (doc, styles, root) = lay_out(
            "<body style='margin:0;font-size:10px;line-height:10px'>\
             aa <span style='display:inline-block;width:30px;height:20px;padding:5px;box-sizing:border-box'>\
             <a href=x>b</a></span> cc",
        );
        let list = build(&doc, &styles, &root);
        let link = doc
            .descendants(dom::DOCUMENT)
            .find(|&n| doc.tag(n) == Some("a"));
        assert!(link.is_some());
        assert_eq!(hit_test(&list, 37.0, 7.0), link);
        assert_eq!(hit_test(&list, 55.0, 7.0), None);
    }

    #[test]
    fn hits_follow_paint_order_and_skip_hidden() {
        let (doc, styles, root) = lay_out(
            "<body style='margin: 0; font-size: 10px'>\
             <p style='margin: 0'>aa <a href=x>bb</a></p>\
             <div style='position: fixed; inset: 0; visibility: hidden; background: red'>\
               <a href=y>cc</a></div>\
             <div style='position: absolute; top: 100px; width: 50px; height: 50px; opacity: 0; background: red'></div>\
             <div style='position: absolute; top: 0; width: 20px; height: 10px; pointer-events: none; background: red'>zz</div>",
        );
        let list = build(&doc, &styles, &root);
        let find = |tag| {
            doc.descendants(dom::DOCUMENT)
                .find(|&n| doc.tag(n) == Some(tag))
        };
        let opacity_div = doc
            .descendants(dom::DOCUMENT)
            .filter(|&n| doc.tag(n) == Some("div"))
            .nth(1);
        // The hidden overlay covers everything but takes no clicks. Ahem glyphs are 10px
        // squares: "aa " covers x 0..30 and "bb" 30..50.
        assert_eq!(hit_test(&list, 35.0, 5.0), find("a"));
        // Under a `pointer-events: none` box and its text.
        assert_eq!(hit_test(&list, 5.0, 5.0), find("p"));
        assert_eq!(hit_test(&list, 55.0, 5.0), None);
        // Transparent, but there: it takes clicks.
        assert_eq!(hit_test(&list, 5.0, 105.0), opacity_div);
    }
}
