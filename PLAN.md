# rustBrowser plan

Rebuild Chromium's architecture in Rust, one pipeline stage at a time. Every phase ends runnable.
Static pages first; no JavaScript until rendering is right.

**Status:** phases 0-2 done: window; `net` + `dom` (`--dump-dom <url>`); `style` (`--dump-style <url>`). Snapshots per stage in `tests/pages/*.{dom,style}`. Next: phase 3, layout.

## Workspace (crates named after Chromium components)

```
crates/
  net/      //net               fetch, URL, file://
  dom/      blink/core/dom      html5ever -> arena DOM
  style/    blink/core/css      parse, match, cascade
  layout/   blink/core/layout   box tree, block/inline
  paint/    blink/core/paint    display list -> pixels
  shell/    chrome/browser      window, URL bar, events
tests/pages/                    HTML fixtures + expected snapshots
```

Crates are added when their phase starts. `js`, `ipc`, `compositor` come later still.

## Phases

| # | Phase | Build | Chromium source to study | Done when |
|---|---|---|---|---|
| 0 | Setup (2 days) | Workspace, CI (fmt, clippy, test), `winit` + `softbuffer` window filled with one colour | - | Window opens |
| 1 | Net + DOM (wk 1) | `net::fetch` with `ureq` (http/https/file). `dom`: arena tree (`Vec<Node>` + `NodeId`) from an html5ever `TreeSink` | `core/html/parser/`, `core/dom/` | DOM dump of fixtures matches snapshots |
| 2 | Style (wk 2) | `<style>` / `<link>` via `cssparser`, UA sheet written from the HTML Standard's Rendering section (Blink's `html.css` is LGPL-2, from KHTML), own selector matcher (Blink's `SelectorChecker`; `selectors` crate revisited with Stylo in phase 5), specificity, cascade, inheritance. Properties: display, color, background, font-*, line-height, text-align, margin, padding, border, width, height, max-width | `core/css/resolver/`, `core/css/selector_checker.cc` | Computed-style dumps pass |
| 3 | Layout (wk 3-4) | Box tree (skip `display:none`, anonymous blocks), block flow, inline flow with `cosmic-text` shaping and line breaking | `core/layout/block_layout_algorithm.cc`, `core/layout/inline/` | `.layout` snapshots pass |
| 4 | Paint + shell (wk 5) | Display list (Rect, Border, Text) -> `tiny-skia` -> `softbuffer`. URL from CLI, then URL bar. Scroll, link hit-testing | `core/paint/`, `cc/paint/` | **Milestone 1:** example.com + fixtures render; PNG snapshots pass |
| 5 | Real CSS (wk 6-12) | Flex/grid via `taffy`, images, margin collapsing, `position`, `overflow`, web fonts, history. Decide own style engine vs Stylo | `core/layout/flex/`, `core/layout/grid/` | Simple real sites look right |
| 6 | JavaScript (wk 12-20) | `rusty_v8` isolate per page; bindings for console, getElementById, querySelector, textContent, addEventListener, setTimeout; spec event loop; dirty bits for re-style/re-layout | `bindings/`, `core/dom/events/`, `platform/scheduler/` | JS todo-app fixture works |
| 7 | Multi-process (wk 20-26) | Browser process + renderer per tab over `ipc-channel` (Navigate, DisplayList, Input); `seccompiler` sandbox | `content/browser/`, `content/renderer/`, `sandbox/linux/` | Crashing tab doesn't kill the browser |
| 8 | GPU compositor (wk 26+) | Layer tree, `wgpu`/`vello` raster, compositor-thread scrolling | `cc/`, `components/viz/` | Smooth 60 fps scroll |

Estimates assume one person, part-time. Phases 0-4 are firm; later ones are guesses.

## Testing

Snapshot per stage: DOM dump -> style dump -> layout dump -> pixel PNG, so a break points at its stage.
Reference renderings of `tests/pages/` fixtures come from real Chrome, captured with Craft Anything
(`craft-anything-cli`, screenshots and measured layout at three widths). From phase 5, run a subset of
web-platform-tests (WPT) and track the pass rate.

## Risks and decisions

- Text (shaping, bidi, line breaking) is the hardest piece: use `cosmic-text`, don't write it.
- Inline layout and margin collapsing eat schedules: ship simplified, mark `// TODO(spec)`.
- Own style engine vs Stylo: start with own subset; Stylo is tied to Servo's DOM traits. Revisit in phase 5.
- No JS before static pages render correctly.
- Chromium is BSD-3: porting actual code (not just ideas) keeps its notice in the file.
