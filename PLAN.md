# rustBrowser plan

Rebuild Chromium's architecture in Rust, one pipeline stage at a time. Every phase ends runnable.
Static pages first; no JavaScript until rendering is right.

**Status:** phases 0-4, 4b and 5a-5d done (5e deferred until after phase 6) (milestone 1). 5a: `var()` with fallbacks/cycles/shorthands, `@media` (+ `<style|link media>`, restyle on resize), `calc()`/`min()`/`max()`/`clamp()`, `vw`/`vh` computed, `:not`/`:is`/`:where`/`:nth-*`; the real site keeps 500 of ~587 rules. 5b: flex and grid through taffy 0.16 (one tree per outermost container, leaves measured by our block/inline code), `gap`, alignment, `min-`/`max-` sizes, `min-content`/`max-content`/`fit-content` widths; two-argument `min()`/`max()` over percentages resolved in layout; headless `--size WxH`; 5c: `position` (relative/absolute/fixed; sticky as relative) with insets, static positions and §10.3.7 / §10.6.4 sizing; stacking contexts and z-order lists in paint (z-auto positioned boxes paint atomically, their positioned descendants lifted); `overflow` clips (rounded) and starts a BFC; `opacity` layers; `visibility`; `border-radius` (elliptical, scaled to fit); hit-testing in paint order, `pointer-events: none`; headless `--link-at <url> x y` probe. TODO: perf before phase 6 (hover rebuilds the display list; full-viewport masks/layers per clip/opacity even offscreen; cache the list per layout), `transform` (the site's scroll-progress thumb shows because of `scaleY(0)`), `box-shadow`, fixed boxes staying put while scrolling, per-axis clipping, absolute boxes escaping non-containing-block clips, `z-index` on flex items. TODO: `order`, `subgrid`, named lines/areas, baseline alignment (leaves report no baselines, so it acts as start), caching intrinsic sizes (text is reshaped per measure: site layout 0.4s -> 1.3s). 4b: `ERR_*` error pages, certificate interstitial with Proceed (per host, per session), `--dump-net`, redirects followed by `net` (relative links resolve against the final URL). Languages: font fallback for any script installed (cosmic-text), Arabic/Hebrew shaping and bidi, `direction` + `dir=ltr|rtl`, `text-align: start|end` by direction. `net` + `dom` (`--dump-dom`), `style` (`--dump-style`), `layout` (`--dump-layout`), `paint` (`--dump-paint`, `--screenshot`). The window opens a URL from the command line or the URL bar (Ctrl+L) and supports scrolling, clicking links, back (Alt+Left) and reload. Snapshots per stage in `tests/pages/*.{dom,style,layout,paint,png}`, rendered with the Ahem test font. Next: phase 5, layout breadth (4c items as needed).

Phase 4 limits: borders paint solid with square corners; decoration colour comes from the text, not from the decorating box; inline elements still make no boxes (no inline backgrounds); `#fragment` links don't scroll; no HiDPI scaling (this monitor's scale is 1). Languages: no `dir=auto` or `unicode-bidi`; `lang` doesn't pick CJK glyph variants; text added by JavaScript (example.com's translations come from `/s.js`) waits for phase 6.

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
| 3 | Layout (wk 3-4) | Box tree (skip `display:none`, anonymous blocks), block flow with margin collapsing (pulled forward from phase 5; not yet through empty blocks), inline flow with `cosmic-text` shaping and line breaking, `white-space`, `<br>`. Inline elements make no boxes yet (no inline backgrounds/borders); inline-block, lists, tables, flex laid out as plain blocks/inline | `core/layout/block_layout_algorithm.cc`, `core/layout/inline/` | `.layout` snapshots pass |
| 4 | Paint + shell (wk 5) | Display list (Rect, Border, Text) -> `tiny-skia` -> `softbuffer`. URL from CLI, then URL bar. Scroll, link hit-testing | `core/paint/`, `cc/paint/` | **Milestone 1:** example.com + fixtures render; PNG snapshots pass |
| 4b | Net errors + TLS (wk 6) | `net` follows redirects itself (final URL known; per-host decisions per hop) and returns 4xx/5xx bodies. Failures classified as Chrome's `ERR_*` codes (DNS, refused, timeout, `CERT_COMMON_NAME_INVALID`/`DATE_INVALID`/`AUTHORITY_INVALID`...), each with its own error page. Certificate interstitial: "Your connection is not private" + Proceed, remembered per host for the session. `--dump-net <url>`: DNS, TCP, TLS timings, IPs, protocol, certificate subject/SAN/issuer/dates, redirect chain (own `net-internals`). Tests against a local HTTPS server with generated certificates | `net/base/net_error_list.h`, `net/cert/`, `components/security_interstitials/` | Each error class has a test and a page; `--dump-net` explains a failure |
| 4c | Net, later | Security indicator in the URL bar (lock / Not secure, click for certificate). HSTS (store `Strict-Transport-Security`, upgrade http, no Proceed). Own DNS: `hickory-resolver`, host cache with TTL, optional DoH, Happy Eyeballs. Omnibox autocomplete from history. Revocation, Certificate Transparency, HTTP/2 | `net/dns/`, `net/http/transport_security_state.cc`, `components/omnibox/` | Pick items as needed |
| 5 | Real CSS (wk 6-12) | Flex/grid via `taffy`, images, margin collapsing, `position`, `overflow`, web fonts, history. Decide own style engine vs Stylo | `core/layout/flex/`, `core/layout/grid/` | Simple real sites look right |
| 5a | Cascade values | Custom properties + `var()` (fallbacks, cycles, shorthands), `@media` (ranges, prefers-*), `calc()`/`min()`/`max()`/`clamp()`, `vw`/`vh` at compute time, `:root`, `:not`/`:is`/`:where`, structural pseudo-classes | `core/css/css_variable_data.h`, `core/css/media_query_evaluator.cc` | Unit test per rule; `vars` snapshot; real site keeps its vars-based colours |
| 5b | Flex + grid | `taffy` for flex/grid containers, children measured by our block/inline code; `gap`, alignment, min/max sizes | `core/layout/flex/`, `core/layout/grid/` | Flex/grid snapshots; site nav and hero lay out in rows |
| 5c | Positioning + effects | `position` relative/absolute/fixed (sticky as relative), `inset`, `z-index` paint order, `overflow` clip, `border-radius`, `opacity` | `core/layout/layout_box.cc`, `core/paint/paint_layer.cc` | Snapshots for each |
| 5d | Inline boxes | Backgrounds, borders, padding on inline elements; atomic inlines (`inline-block`, `inline-flex`, `inline-grid`); `letter-spacing`, `text-transform` | `core/layout/inline/inline_box_state.cc` | Inline snapshots | Done: placeholder font (`crates/layout/fonts/placeholder.ttf`): U+FFFC for atomic inlines, U+2063 for inline-box edges, sized by letter-spacing in their own shaping runs; atomic inlines shrink-to-fit with §10.3.9 margins; per-line inline box rects. TODO: `vertical-align` (atomics are centred on the line), `box-decoration-break` (every line gets all borders), atomic inlines paint with blocks rather than in line order, abspos inside atomics.
| 5e | Images + web fonts | `<img>` (PNG/JPEG/WebP), intrinsic sizes, `@font-face` (WOFF2) | `core/html/html_image_element.cc`, `core/css/css_font_face.cc` | Image/font snapshots |
| 6 | JavaScript (next, before 5e) | V8 via the `v8` crate 158 (prebuilt static lib, cached in `~/.cargo/.rusty_v8`), behind a `script` crate interface so the engine can be swapped; bindings generated from WebIDL as they grow; WPT runner (testharness.js) as the conformance metric. `rusty_v8` isolate per page; bindings for console, getElementById, querySelector, textContent, addEventListener, setTimeout; spec event loop; dirty bits for re-style/re-layout | `bindings/`, `core/dom/events/`, `platform/scheduler/` | JS todo-app fixture works |
| 6a | Script crate | `crates/script`: V8 platform once (`OnceLock`, unprotected platform for multi-threaded tests), isolate per `Runtime`, `console.log`, every binding wrapped in `guard()` (panic becomes a JS exception, never an FFI abort), uncaught exceptions reported; CI caches `target` and V8 | `bindings/core/v8/`, `third_party/blink/renderer/bindings/` | `console.log(1+1)` captured; binding panic is catchable in JS |
| 6b | DOM mutation | `dom`: create element/text, append/insert/remove child (detached nodes stay in the arena), set/remove attribute, set text content, `getElementById`; `version` and `sheets_version` counters; inline boxes ordered by sequence, not NodeId | `core/dom/container_node.cc` | Unit test per mutation |
| 6c | Node bindings | `FunctionTemplate` per interface (Node, Element, HTMLElement, Document) with NodeId in internal field 0, identity map so `a === a`, `has_instance` checks; getElementById, querySelector(All), createElement, textContent, attributes | `bindings/core/v8/v8_node.cc` (generated) | `appendChild.call({})` throws TypeError; DOM dump after a script |
| 6d | Scripts + event loop | Parser pauses at `</script>` (html5ever `TokenizerResult::Script`), blocking classic scripts (inline and external via the host), `setTimeout`, explicit microtask checkpoints, `update_rendering` when the DOM version changes; renderer thread per tab owns `Page` + isolate (isolates are `!Send`); headless dumps after the loop drains | `core/script/`, `platform/scheduler/`, `core/frame/local_frame_view.cc` | Scripts see a partial DOM; `Promise.then` runs before `setTimeout` |
| 6e | Events | `addEventListener`, capture/target/bubble, `preventDefault` cancels link navigation, `classList`, `load`; shell click = hit-test then dispatch then default action; `--click x y` | `core/dom/events/event_dispatcher.cc` | Todo-app fixture: click changes layout and PNG snapshots |
| 6f | WPT | Pinned sparse checkout of `dom/nodes`, `dom/events`, `html/webappapis/timers`; own `testharnessreport.js` reporting to a native hook; expected results checked in | `third_party/blink/web_tests/` | Pass rate printed and tracked here |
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
- Own style engine vs Stylo: **decided in phase 5: keep our own.** `var()`, media queries and calc fit the existing cascade; Stylo is tied to Servo's DOM traits and would replace most of what's been built and tested.
- No JS before static pages render correctly.
- Chromium is BSD-3: porting actual code (not just ideas) keeps its notice in the file.
