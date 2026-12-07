# rustBrowser plan

Rebuild Chromium's architecture in Rust, one pipeline stage at a time. Every phase ends runnable.
Static pages first; no JavaScript until rendering is right.

**Status:** phases 0-4 and 4b done (milestone 1). 4b: `ERR_*` error pages, certificate interstitial with Proceed (per host, per session), `--dump-net`, redirects followed by `net` (relative links resolve against the final URL). Languages: font fallback for any script installed (cosmic-text), Arabic/Hebrew shaping and bidi, `direction` + `dir=ltr|rtl`, `text-align: start|end` by direction. `net` + `dom` (`--dump-dom`), `style` (`--dump-style`), `layout` (`--dump-layout`), `paint` (`--dump-paint`, `--screenshot`). The window opens a URL from the command line or the URL bar (Ctrl+L) and supports scrolling, clicking links, back (Alt+Left) and reload. Snapshots per stage in `tests/pages/*.{dom,style,layout,paint,png}`, rendered with the Ahem test font. Next: phase 5, layout breadth (4c items as needed).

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
