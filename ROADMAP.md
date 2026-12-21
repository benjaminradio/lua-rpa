# lua-rpa: status and next steps

## What is verified

Tested in CI-style runs on **Linux x64, Chrome 158, Lua 5.4** (launch mode). 254 assertions:

| Suite | Covers |
|---|---|
| `tests/errors.lua` (54) | Lua errors propagate to `pcall` (no browser needed; Windows regression, see below) |
| `tests/test.lua` (44) | Playwright-style actions, auto-wait, locators, dialogs, shadow DOM, tabs |
| `tests/cdp.lua` (39) | raw `call`/`wait_event`, spyweb helpers, cookies, contexts |
| `tests/roles.lua` (18) | `get_by_role` options, `role=` selectors |
| `tests/frames.lua` (49) | iframes: same-process and cross-site (OOPIF), nested, navigating, late |
| `tests/downloads.lua` (19) | `expect_download`, `save_as`, slow/iframe/navigation/blob downloads |
| `tests/select.lua` (24) | `select_option`: label/value/index/string, multi, clear, late options, disabled, iframe |
| `tests/interrupt.py` (15) | Ctrl+C ends sleeps, auto-waits and `rpa.pause`, survives `pcall`, closes Chrome (Unix) |
| `tests/fill.lua` (14) | `clear`, `fill` replacing content, events |
| `tests/pause.lua` (5), `tests/pause_tty.py` | `rpa.pause` blocking, stale input ignored, closed-stdin error (Unix) |
| `tests/popups.lua` (15) | `expect_popup` (window.open, `_blank`, noopener, waiter form), `wait_for_load_state`, downloads in a popup |

## Not verified yet (please watch for these in live use)

* **Real sites.** Everything above runs against local fixtures. Live apps bring heavy
  JavaScript, anti-automation, cookies/SSO, slow networks.
* **Windows.** A first Windows run hit an abort on every raised Lua error (fixed by removing
  `panic = "abort"`; the fix is not yet confirmed on Windows, and CI now runs `tests/errors.lua` there).
* **Windows and macOS.** Chrome discovery, process shutdown and temp-dir cleanup are written
  for them but have not been run. The release workflow (Windows x64/x86, Lua 5.1-5.5) has
  not been run either; CI covers only Linux with Lua 5.3/5.4.
* **Attach mode against your everyday Chrome** (`rpa.connect`). Tested only against a
  throwaway headless Chrome. Remember Chrome 136+ ignores `--remote-debugging-port` on the
  default profile; use a dedicated `--user-data-dir`.
* **Edge, Brave, other Chromium builds.** Expected to work; untested.
* **Iframe edge cases:** iframes that are scrolled, clipped or CSS-transformed; cross-site
  iframes nested inside cross-site iframes; iframes inside shadow DOM; `srcdoc` iframes.
  Click coordinates for these come from the browser's box model and are the most likely
  place for a "clicked the wrong spot" report.

## Priority 1: likely needed by a real workflow

1. **Debug / trace mode.** An `RPA_DEBUG=1` log of every CDP command and each retry step, and
   optional screenshot-on-failure. This is the first thing to add for diagnosing live failures.
2. **Dialogs.** `alert/confirm/prompt` are auto-dismissed (`beforeunload` accepted). Needs
   `page:on_dialog(fn)` / `expect_dialog` to accept, dismiss, or answer a prompt.
3. **Navigation.** `reload`, `go_back`, `go_forward`, `wait_for_url` as a native auto-waiting
   call, `expect_navigation`. (`wait_for_load_state` is done.)
4. **Input.** `check`/`uncheck`, `set_input_files` (uploads), full keyboard
   (modifiers, `Control+A`, F-keys, `type` with delay), `drag_and_drop`, mouse wheel.
5. **Session reuse.** Save/load storage state (cookies + localStorage) so a login can be
   reused; documented persistent profile via `user_data_dir`.
6. **Locator completeness.** `locator:evaluate(js)`, `locator:all()`, `filter{has_text, has}`,
   `and`/`or`, `text_content`-style reads for lists, `page:frame(name|url)` and frame-level
   `evaluate`, `scroll_into_view`, `bounding_box`, `element screenshots`.
7. **Tabs beyond popups.** `context:on("page")`-style discovery of tabs opened by something other
   than this page, `page:opener()`, bringing a tab to the front. (`expect_popup` is done; there are
   no callback handlers like C#'s `page.Popup +=` because calls are blocking.)
8. **Event subscription.** `page:on("request"|"response"|"console"|"pageerror"|"download")`,
   and native `wait_for_response` / `wait_for_request` with URL/predicate matchers.

## Priority 2: broader coverage

* Network: `route` (intercept, fulfill, abort, modify), extra headers per context, HTTP auth,
  proxy; the spyweb `Fetch.fulfillRequest` helpers.
* Contexts: options on `new_context` (viewport, locale, timezone, user agent, geolocation,
  permissions); `page:set_viewport_size`; device emulation.
* `page:pdf()`, full-page and element screenshots, video/trace output.
* `expect`-style retrying assertions (`expect(locator):to_be_visible()` etc.).
* Timeouts for `evaluate` and a way to cancel a stuck call (the client is blocking and
  single-threaded; a hung page script blocks until the 30 s CDP call timeout).
* spyweb leftovers: `browser:attach_session` / `wait_session_event`, browser-level
  `wait_event`, custom headers on `connect`. (`wss://` is intentionally out of scope.)

## Priority 3: packaging and toolkit

* LuaRocks rockspec (prebuilt binaries per Lua version), versioning and a first tagged release.
* `examples/` with recipes (login + export, iframe form, download then process); a recipe
  combining lua-xlsx (read workbook -> fill a form; download -> `xlsx.open(dl:path())`).
* Shared conventions with lua-xlsx: options tables, error style, release layout (already
  mirrored); lua-xlsx stays a separate, independent module.
* CI: Windows/macOS test runs, a Chrome-version matrix, a navigation-race stress suite, and
  running `frames`/`downloads` in attach mode.
* Type stubs (`rpa.d.lua` / LuaLS annotations) for editor completion.
* Licence housekeeping: spyweb's licences are in `third_party/spyweb/`; the vendored
  Playwright script is Apache-2.0 (`third_party/playwright/`), re-vendor via `tools/vendor_injected.py`.

## Known behavioural notes

* Native Playwright-style actions **raise** errors; spyweb-style helpers (`open`,
  `wait_for_url`, `scroll`, ...) return `nil, message`.
* Timeout errors list what was being waited for (for example "element is not visible",
  "<div> intercepts pointer events"). Include that text in reports.
* A frame locator that matches several iframes is a strict-mode error until narrowed.
* Calling `expect_download` makes the browser keep downloads in a temporary directory;
  `dl:save_as(path)` is how you keep the file.

## Reporting a problem from live testing

Please include: the **error text in full**; the **selector or locator chain**; OS, Chrome
version (`browser:version()`), Lua version; whether the browser was **launched or attached**;
and, for iframe/click problems, whether the iframe is **same-site or cross-site** with the
page. A saved `page:content()` or screenshot of the state at failure helps a lot.
Until debug mode (P1 item 1) exists, `page:call("Page.captureScreenshot", {})` via
`page:screenshot("fail.png")` at the failing step is the best evidence.
