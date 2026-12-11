//! Positioned layout (CSS 2.1 §9.3, §10.3.7, §10.6.4; Blink: `core/layout/absolute_utils.cc`,
//! `out_of_flow_layout_part.cc`): relative offsets, and absolutely positioned and fixed boxes
//! laid out against their containing block once it is.

use style::{BoxSizing, Length, Position, Sizing};

use crate::box_tree::BlockBox;
use crate::{Cx, Fragment, Rect, Used};

impl Cx<'_> {
    pub(crate) fn position(&self, b: &BlockBox) -> Position {
        self.box_style(b).map_or(Position::Static, |s| s.position)
    }

    /// After `b` is laid out as `fragment` (in a containing block `cb_width` x `cb_height`):
    /// lay out the absolutely positioned boxes it is the containing block of, then apply its
    /// relative offset to the whole subtree.
    pub(crate) fn finish(
        &mut self,
        b: &BlockBox,
        fragment: &mut Fragment,
        cb_width: f32,
        cb_height: Option<f32>,
    ) {
        let position = self.position(b);
        if position != Position::Static {
            let mut claimed = Vec::new();
            self.claim(b, true, false, &mut claimed);
            let cb = self.padding_box(b, fragment.rect);
            for oof in claimed {
                let f = self.out_of_flow(oof, cb);
                fragment.children.push(f);
            }
        }
        if matches!(position, Position::Relative | Position::Sticky) {
            // TODO(spec): sticky positioning sticks while scrolling; here it is relative.
            let style = self.style(b.node.expect("positioned boxes are elements"));
            let [top, right, bottom, left] = style.inset;
            let dx = left
                .px(Some(cb_width))
                .or(right.px(Some(cb_width)).map(|r| -r));
            let dy = top.px(cb_height).or(bottom.px(cb_height).map(|b| -b));
            translate(fragment, dx.unwrap_or(0.0), dy.unwrap_or(0.0));
        }
    }

    /// Lay out what the viewport is the containing block of: fixed boxes, and absolutely
    /// positioned ones without a positioned ancestor.
    /// TODO(spec): fixed boxes should stay put while the page scrolls.
    pub(crate) fn finish_root(&mut self, root: &BlockBox, fragment: &mut Fragment, viewport: Rect) {
        let mut claimed = Vec::new();
        let absolute = self.position(root) == Position::Static;
        self.claim(root, absolute, true, &mut claimed);
        for oof in claimed {
            let f = self.out_of_flow(oof, viewport);
            fragment.children.push(f);
        }
    }

    /// Out-of-flow boxes in `b`'s subtree whose containing block is `b` (`absolute`) or
    /// the viewport (`fixed`). An absolute box under another positioned box is that box's.
    fn claim<'t>(&self, b: &'t BlockBox, absolute: bool, fixed: bool, out: &mut Vec<&'t BlockBox>) {
        for (_, oof) in &b.out_of_flow {
            let is_fixed = self.position(oof) == Position::Fixed;
            if (is_fixed && fixed) || (!is_fixed && absolute) {
                out.push(oof);
            }
            if fixed {
                self.claim(oof, false, true, out);
            }
        }
        for child in b.children() {
            let positioned = self.position(child) != Position::Static;
            self.claim(child, absolute && !positioned, fixed, out);
        }
    }

    /// The padding box of `b`'s border box `rect`: what absolute boxes are positioned in.
    fn padding_box(&self, b: &BlockBox, rect: Rect) -> Rect {
        let [t, r, bottom, l] = self.box_style(b).map_or([0.0; 4], |s| s.border_width);
        Rect {
            x: rect.x + l,
            y: rect.y + t,
            width: (rect.width - l - r).max(0.0),
            height: (rect.height - t - bottom).max(0.0),
        }
    }

    /// Lay out absolutely positioned or fixed `b` in containing block `cb` (a padding box).
    fn out_of_flow(&mut self, b: &BlockBox, cb: Rect) -> Fragment {
        let node = b.node.expect("out-of-flow boxes are elements");
        let style = self.style(node);
        let (sx, sy) = self.statics.get(&node).copied().unwrap_or((cb.x, cb.y));
        let horizontal = |l: Length| l.px(Some(cb.width));
        let vertical = |l: Length| l.px(Some(cb.height));
        let [top, right, bottom, left] = [
            vertical(style.inset[0]),
            horizontal(style.inset[1]),
            vertical(style.inset[2]),
            horizontal(style.inset[3]),
        ];
        // Margins and padding are percentages of the width, on every side.
        let margin = style.margin.map(horizontal);
        let padding = style.padding.map(|p| horizontal(p).unwrap_or(0.0));
        let border = style.border_width;
        let h_edges = border[1] + border[3] + padding[1] + padding[3];
        let v_edges = border[0] + border[2] + padding[0] + padding[2];
        let border_box = style.box_sizing == BoxSizing::BorderBox;
        let content = |v: f32, edges: f32| if border_box { (v - edges).max(0.0) } else { v };

        // Width (§10.3.7): given, stretched between both insets, or shrink-to-fit.
        let (ml, mr) = (margin[3], margin[1]);
        let available = cb.width
            - left.unwrap_or(0.0)
            - right.unwrap_or(0.0)
            - ml.unwrap_or(0.0)
            - mr.unwrap_or(0.0)
            - h_edges;
        let by_content = [Some(style.width), style.max_width, Some(style.min_width)]
            .iter()
            .any(|l| matches!(l, Some(Length::Content(_))));
        let intrinsic = by_content.then(|| self.intrinsic(b));
        let size = |l: Length| match (l, intrinsic) {
            (Length::Content(kind), Some((min, max))) => Some(match kind {
                Sizing::MinContent => min,
                Sizing::MaxContent => max,
                Sizing::FitContent => available.min(max).max(min),
            }),
            _ => horizontal(l).map(|v| content(v, h_edges)),
        };
        let specified = size(style.width);
        let mut width = match (specified, left, right) {
            (Some(w), ..) => w,
            (None, Some(_), Some(_)) => available.max(0.0),
            (None, ..) => {
                let (min, max) = self.intrinsic(b);
                available.min(max).max(min)
            }
        };
        if let Some(max) = style.max_width.and_then(size) {
            width = width.min(max);
        }
        if let Some(min) = size(style.min_width) {
            width = width.max(min);
        }
        // With both insets and the width fixed, auto margins share what is left.
        let (ml, mr) = match (left, right, specified.is_some()) {
            (Some(l), Some(r), true) => {
                let rest = cb.width - l - r - width - h_edges;
                match (ml, mr) {
                    (None, None) if rest >= 0.0 => (rest / 2.0, rest / 2.0),
                    (None, None) => (0.0, rest),
                    (None, Some(m)) => (rest - m, m),
                    (Some(m), _) => (m, rest - m),
                }
            }
            _ => (ml.unwrap_or(0.0), mr.unwrap_or(0.0)),
        };
        let outer_width = width + h_edges;
        let x = match (left, right) {
            (Some(l), _) => cb.x + l + ml,
            (None, Some(r)) => cb.x + cb.width - r - mr - outer_width,
            (None, None) => sx + ml,
        };

        // Height (§10.6.4): given, stretched between both insets, or the content's.
        let (mt, mb) = (margin[0], margin[2]);
        let specified = vertical(style.height).map(|v| content(v, v_edges));
        let height = match (specified, top, bottom) {
            (Some(h), ..) => Some(h),
            (None, Some(t), Some(b)) => {
                let rest = cb.height - t - b - mt.unwrap_or(0.0) - mb.unwrap_or(0.0) - v_edges;
                Some(rest.max(0.0))
            }
            _ => None,
        };
        let used = Used {
            margin: [0.0; 4],
            border,
            padding,
            width,
        };
        let height = height.map(|h| self.clamp_height(b, &used, h, Some(cb.height)));
        let (mt, mb) = match (top, bottom, specified.is_some()) {
            (Some(t), Some(b), true) => {
                let rest = cb.height - t - b - height.unwrap_or(0.0) - v_edges;
                match (mt, mb) {
                    (None, None) if rest >= 0.0 => (rest / 2.0, rest / 2.0),
                    (None, None) => (0.0, rest),
                    (None, Some(m)) => (rest - m, m),
                    (Some(m), _) => (m, rest - m),
                }
            }
            _ => (mt.unwrap_or(0.0), mb.unwrap_or(0.0)),
        };
        let y = match top {
            Some(t) => cb.y + t + mt,
            None => sy + mt,
        };
        let mut fragment = self.lay_out(b, &used, x, y, height, crate::UNBOUNDED, true);
        if height.is_none() {
            let content = fragment.rect.height - v_edges;
            fragment.rect.height = v_edges + self.clamp_height(b, &used, content, Some(cb.height));
        }
        if let (None, Some(bottom)) = (top, bottom) {
            let target = cb.y + cb.height - bottom - mb - fragment.rect.height;
            translate(&mut fragment, 0.0, target - y);
        }
        self.finish(b, &mut fragment, cb.width, Some(cb.height));
        fragment
    }
}

/// Move a fragment and everything in it.
pub(crate) fn translate(fragment: &mut Fragment, dx: f32, dy: f32) {
    if dx == 0.0 && dy == 0.0 {
        return;
    }
    fragment.rect.x += dx;
    fragment.rect.y += dy;
    if let Some(p) = &mut fragment.text {
        let p = std::sync::Arc::make_mut(p);
        p.x += dx;
        p.y += dy;
    }
    for child in &mut fragment.children {
        translate(child, dx, dy);
    }
}
