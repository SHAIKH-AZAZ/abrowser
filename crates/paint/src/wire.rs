//! The display list as it crosses from a renderer to the browser, which rasters it.
//!
//! Chromium serializes paint ops (`cc::PaintOpBuffer`) for out-of-process raster, and text goes
//! through the remote glyph cache (`SkStrikeServer` in the renderer, `SkStrikeClient` where the
//! raster happens): the renderer rasterizes each glyph once and sends the image with the first
//! frame that uses it. The browser so needs neither the page's fonts (web fonts exist only in
//! the renderer) nor their process-local IDs. Everything in a [`Frame`] comes from a process
//! that may be compromised: [`Frame::check`] and [`GlyphStore::add`] bound it before raster.

use std::collections::HashMap;

use cosmic_text::{CacheKey, Color, FontSystem, PhysicalGlyph, Renderer, SwashCache, SwashContent};
use serde::{Deserialize, Serialize};
use style::Rgba;

use crate::{DisplayList, Item, Radii};

/// `[x, y, width, height]` in page pixels.
pub type Bounds = [f32; 4];

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Frame {
    /// The canvas colour, opaque.
    pub canvas: [u8; 4],
    pub ops: Vec<Op>,
    /// Images of the glyphs this frame is the first to use.
    pub glyphs: Vec<GlyphImage>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Op {
    Rect {
        rect: Bounds,
        color: [u8; 4],
    },
    RoundRect {
        rect: Bounds,
        radii: Radii,
        color: [u8; 4],
    },
    Ring {
        rect: Bounds,
        radii: Radii,
        widths: [f32; 4],
        color: [u8; 4],
    },
    /// One line of text, `top` to `bottom`: glyph images at whole pixels, then its underlines,
    /// overlines and line-throughs.
    Line {
        top: f32,
        bottom: f32,
        glyphs: Vec<Glyph>,
        decorations: Vec<Decoration>,
    },
    Clip {
        rect: Bounds,
        radii: Radii,
    },
    EndClip,
    Layer {
        opacity: f32,
    },
    EndLayer,
}

/// A glyph image placed with its origin at (`x`, `y`). Mask glyphs take `color`'s RGB.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct Glyph {
    pub id: u32,
    pub x: i32,
    pub y: i32,
    pub color: [u8; 4],
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct Decoration {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub color: [u8; 4],
}

/// A rasterized glyph: an alpha mask, or RGBA for colour glyphs (emoji), with its top-left
/// at (`left`, `-top`) from the glyph origin.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GlyphImage {
    pub id: u32,
    pub left: i32,
    pub top: i32,
    pub width: u32,
    pub height: u32,
    pub color: bool,
    pub data: Vec<u8>,
}

/// Why a frame was refused.
#[derive(Debug, PartialEq, Eq)]
pub struct BadFrame(pub &'static str);

/// Limits for what one renderer may send.
const MAX_OPS: usize = 1 << 20;
const MAX_GLYPHS_PER_LINE: usize = 1 << 16;
const MAX_GLYPH_SIDE: u32 = 2048;
/// Glyph image bytes kept per renderer.
const MAX_GLYPH_BYTES: usize = 256 << 20;

impl Frame {
    /// Is it well formed: finite numbers, balanced clips and layers, bounded sizes?
    pub fn check(&self) -> Result<(), BadFrame> {
        if self.ops.len() > MAX_OPS {
            return Err(BadFrame("too many ops"));
        }
        let finite = |values: &[f32]| values.iter().all(|v| v.is_finite());
        let radii_ok = |radii: &Radii| radii.iter().all(|&(h, v)| finite(&[h, v]));
        let (mut clips, mut layers) = (0usize, 0usize);
        for op in &self.ops {
            let ok = match op {
                Op::Rect { rect, .. } => finite(rect),
                Op::RoundRect { rect, radii, .. } => finite(rect) && radii_ok(radii),
                Op::Ring {
                    rect,
                    radii,
                    widths,
                    ..
                } => finite(rect) && radii_ok(radii) && finite(widths),
                Op::Line {
                    top,
                    bottom,
                    glyphs,
                    decorations,
                } => {
                    finite(&[*top, *bottom])
                        && glyphs.len() <= MAX_GLYPHS_PER_LINE
                        && decorations.len() <= MAX_GLYPHS_PER_LINE
                }
                Op::Clip { rect, radii } => {
                    clips += 1;
                    finite(rect) && radii_ok(radii)
                }
                Op::EndClip => clips.checked_sub(1).map(|c| clips = c).is_some(),
                Op::Layer { opacity } => {
                    layers += 1;
                    (0.0..=1.0).contains(opacity)
                }
                Op::EndLayer => layers.checked_sub(1).map(|l| layers = l).is_some(),
            };
            if !ok {
                return Err(BadFrame("malformed op"));
            }
        }
        if clips != 0 || layers != 0 {
            return Err(BadFrame("unbalanced clip or layer"));
        }
        Ok(())
    }
}

/// The browser's copy of one renderer's glyph images.
/// Memory a stored glyph image takes, counting the map entry: empty images aren't free.
fn cost(glyph: &GlyphImage) -> usize {
    glyph.data.len() + 64
}

#[derive(Default)]
pub struct GlyphStore {
    images: HashMap<u32, GlyphImage>,
    bytes: usize,
}

impl GlyphStore {
    /// Keep a frame's new glyph images, refusing malformed or oversized ones.
    pub fn add(&mut self, glyphs: Vec<GlyphImage>) -> Result<(), BadFrame> {
        for glyph in glyphs {
            let channels = if glyph.color { 4 } else { 1 };
            let expected = (glyph.width as usize)
                .checked_mul(glyph.height as usize)
                .and_then(|n| n.checked_mul(channels));
            if glyph.width > MAX_GLYPH_SIDE
                || glyph.height > MAX_GLYPH_SIDE
                || expected != Some(glyph.data.len())
            {
                return Err(BadFrame("malformed glyph image"));
            }
            self.bytes += cost(&glyph);
            if self.bytes > MAX_GLYPH_BYTES {
                return Err(BadFrame("too many glyph bytes"));
            }
            if let Some(old) = self.images.insert(glyph.id, glyph) {
                self.bytes -= cost(&old);
            }
        }
        Ok(())
    }

    pub fn contains(&self, id: u32) -> bool {
        self.images.contains_key(&id)
    }

    pub(crate) fn get(&self, id: u32) -> Option<&GlyphImage> {
        self.images.get(&id)
    }
}

/// A renderer's side of the glyph cache: which glyphs it has sent, under which ids.
#[derive(Default)]
pub struct GlyphAtlas {
    /// `None` for glyphs with no image (spaces, and kinds we can't draw).
    ids: HashMap<CacheKey, Option<u32>>,
    cache: Option<SwashCache>,
}

impl GlyphAtlas {
    /// Turn `list` into a frame, rasterizing glyphs not sent before.
    pub fn encode(&mut self, list: &DisplayList, fonts: &mut FontSystem) -> Frame {
        let mut frame = Frame {
            canvas: rgba(list.canvas),
            ops: Vec::with_capacity(list.items.len()),
            glyphs: Vec::new(),
        };
        for item in &list.items {
            match item {
                Item::Rect { rect, color, .. } => frame.ops.push(Op::Rect {
                    rect: bounds(rect),
                    color: rgba(*color),
                }),
                Item::RoundRect {
                    rect, radii, color, ..
                } => frame.ops.push(Op::RoundRect {
                    rect: bounds(rect),
                    radii: *radii,
                    color: rgba(*color),
                }),
                Item::Ring {
                    rect,
                    radii,
                    widths,
                    color,
                    ..
                } => frame.ops.push(Op::Ring {
                    rect: bounds(rect),
                    radii: *radii,
                    widths: *widths,
                    color: rgba(*color),
                }),
                Item::Text {
                    paragraph: p,
                    hidden,
                    ..
                } => {
                    for run in p.runs.iter().map(layout::TextRun::as_layout_run) {
                        let mut glyphs = Vec::new();
                        for glyph in run.glyphs.iter().filter(|g| !hidden.contains(&g.metadata)) {
                            let color = glyph.color_opt.unwrap_or(Color::rgb(0, 0, 0));
                            if color.a() == 0 {
                                continue;
                            }
                            let physical = glyph.physical((p.x, p.y + run.line_y), 1.0);
                            if let Some(id) = self.id(physical.cache_key, fonts, &mut frame.glyphs)
                            {
                                glyphs.push(Glyph {
                                    id,
                                    x: physical.x,
                                    y: physical.y,
                                    color: [color.r(), color.g(), color.b(), color.a()],
                                });
                            }
                        }
                        // TODO(spec): decorations of hidden text are drawn.
                        let mut recorder = Decorations {
                            offset: (p.x.round() as i32, p.y.round() as i32),
                            out: Vec::new(),
                        };
                        cosmic_text::render_decoration(&mut recorder, &run, Color::rgb(0, 0, 0));
                        let top = p.y + run.line_top;
                        frame.ops.push(Op::Line {
                            top,
                            bottom: top + run.line_height,
                            glyphs,
                            decorations: recorder.out,
                        });
                    }
                }
                Item::Clip { rect, radii } => frame.ops.push(Op::Clip {
                    rect: bounds(rect),
                    radii: *radii,
                }),
                Item::EndClip => frame.ops.push(Op::EndClip),
                Item::Layer { opacity } => frame.ops.push(Op::Layer {
                    opacity: opacity.clamp(0.0, 1.0),
                }),
                Item::EndLayer => frame.ops.push(Op::EndLayer),
            }
        }
        frame
    }

    /// The id of the image of the glyph `key`, rasterizing it into `new` the first time.
    fn id(
        &mut self,
        key: CacheKey,
        fonts: &mut FontSystem,
        new: &mut Vec<GlyphImage>,
    ) -> Option<u32> {
        if let Some(&id) = self.ids.get(&key) {
            return id;
        }
        let cache = self.cache.get_or_insert_with(SwashCache::new);
        let image = cache
            .get_image_uncached(fonts, key)
            .filter(|i| i.content != SwashContent::SubpixelMask && !i.data.is_empty());
        let id = image.map(|image| {
            let id = u32::try_from(self.ids.len()).expect("fewer than 2^32 glyphs");
            new.push(GlyphImage {
                id,
                left: image.placement.left,
                top: image.placement.top,
                width: image.placement.width,
                height: image.placement.height,
                color: image.content == SwashContent::Color,
                data: image.data,
            });
            id
        });
        self.ids.insert(key, id);
        id
    }
}

/// Records the rectangles cosmic-text draws for decorations.
struct Decorations {
    offset: (i32, i32),
    out: Vec<Decoration>,
}

impl Renderer for Decorations {
    fn rectangle(&mut self, x: i32, y: i32, width: u32, height: u32, color: Color) {
        self.out.push(Decoration {
            x: x + self.offset.0,
            y: y + self.offset.1,
            width,
            height,
            color: [color.r(), color.g(), color.b(), color.a()],
        });
    }

    fn glyph(&mut self, _: PhysicalGlyph, _: Color) {}
}

fn rgba(Rgba { r, g, b, a }: Rgba) -> [u8; 4] {
    [r, g, b, a]
}

fn bounds(r: &layout::Rect) -> Bounds {
    [r.x, r.y, r.width, r.height]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(ops: Vec<Op>) -> Frame {
        Frame {
            canvas: [255; 4],
            ops,
            glyphs: Vec::new(),
        }
    }

    fn image(width: u32, height: u32, color: bool, len: usize) -> GlyphImage {
        GlyphImage {
            id: 0,
            left: 0,
            top: 0,
            width,
            height,
            color,
            data: vec![0; len],
        }
    }

    #[test]
    fn malformed_frames_are_refused() {
        let rect = Op::Rect {
            rect: [0.0, 0.0, 1.0, 1.0],
            color: [0; 4],
        };
        assert!(
            frame(vec![rect.clone(), Op::Layer { opacity: 0.5 }, Op::EndLayer])
                .check()
                .is_ok()
        );
        let nan = Op::Rect {
            rect: [f32::NAN, 0.0, 1.0, 1.0],
            color: [0; 4],
        };
        let infinite_line = Op::Line {
            top: 0.0,
            bottom: f32::INFINITY,
            glyphs: Vec::new(),
            decorations: Vec::new(),
        };
        for ops in [
            vec![nan],
            vec![infinite_line],
            vec![Op::EndClip],
            vec![Op::EndLayer, Op::Layer { opacity: 1.0 }],
            vec![Op::Layer { opacity: 1.0 }],
            vec![Op::Layer { opacity: 2.0 }, Op::EndLayer],
            vec![Op::Layer { opacity: f32::NAN }, Op::EndLayer],
        ] {
            assert!(frame(ops.clone()).check().is_err(), "{ops:?}");
        }
    }

    #[test]
    fn glyph_images_must_match_their_size() {
        let mut store = GlyphStore::default();
        assert!(
            store
                .add(vec![image(2, 3, false, 6), image(2, 2, true, 16)])
                .is_ok()
        );
        for bad in [
            image(2, 3, false, 5),
            image(2, 2, true, 4),
            image(u32::MAX, u32::MAX, true, 0),
            image(MAX_GLYPH_SIDE + 1, 1, false, MAX_GLYPH_SIDE as usize + 1),
        ] {
            assert!(GlyphStore::default().add(vec![bad]).is_err());
        }
    }

    #[test]
    fn glyph_bytes_are_bounded_and_replacements_counted_once() {
        let mut store = GlyphStore::default();
        let big = |id| GlyphImage {
            id,
            ..image(
                MAX_GLYPH_SIDE,
                MAX_GLYPH_SIDE,
                true,
                (MAX_GLYPH_SIDE * MAX_GLYPH_SIDE * 4) as usize,
            )
        };
        // 16 MiB each: re-sending one id doesn't add up, sixteen ids do.
        for _ in 0..32 {
            store.add(vec![big(0)]).unwrap();
        }
        assert!((1..15).all(|id| store.add(vec![big(id)]).is_ok()));
        assert_eq!(
            store.add(vec![big(15)]),
            Err(BadFrame("too many glyph bytes"))
        );
    }
}
