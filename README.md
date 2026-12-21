# lua-rpa

Web automation for Lua, and the home of a small toolkit for scripting
workflows from Lua. One native module (Rust, [mlua](https://github.com/mlua-rs/mlua),
Chrome DevTools Protocol): no Node, no V8, no browser download. It **attaches to
a Chrome that is already running** or launches one, and drives it over a single
WebSocket.

It sits next to [lua-xlsx](https://github.com/benjaminradio/lua-xlsx) (read
Excel workbooks): scrape or drive a web app, then write the rows out; or read a
workbook and fill a form.

```lua
local rpa = require("rpa")

local browser = rpa.launch{ headless = true }      -- or rpa.connect("http://127.0.0.1:9222")
local page = browser:new_page()
page:go("https://example.com")
print(page:title())

page:get_by_role("link", { name = "More information" }):click()   -- Playwright-style, auto-waiting
page:screenshot("out.png")                                         -- spyweb-style also works
browser:close()
```

## Two layers, one page object

**1. Playwright-style actions** (native, from the `webauto` spike): every action
resolves the element, waits until it is visible/enabled/stable, scrolls, checks the
hit target, dispatches real input and retries with Playwright's backoff. Selector
engines are vendored from Playwright (`assets/injected.js`, Apache-2.0).
These **raise** an error on failure.

```
rpa.connect(endpoint)   rpa.launch{ executable=, headless=true, no_sandbox=false, user_data_dir=, args={}, timeout= }
rpa.find_chrome()

browser:new_page()  :pages()  :page()  :version()  :new_context()  :call(method, params)  :sleep(ms)  :close()
context:new_page()  context:close()  context.id            -- isolated cookies/storage

page:go(url, {wait_until="load"|"domcontentloaded"|"networkidle"|"commit", timeout=})
page:url() :title() :content() :evaluate(js) :screenshot{path=,full_page=,format=,quality=} :close()
page:locator(sel)  :get_by_text/_label/_role/_placeholder/_test_id   :frame_locator(sel)
page:click(sel) :fill(sel, text) :wait_for_selector(sel, {state=}) :press(key) :set_default_timeout(ms)
frame_locator: :locator :get_by_* :frame_locator :first :last :nth :owner     -- see Iframes
locator: :locator :frame_locator :first :last :nth :get_by_*  :click :dblclick :hover :fill :focus :press
         :inner_text :text_content :inner_html :input_value :get_attribute :count :is_visible :wait_for
```

**2. spyweb-style raw CDP and helpers** (ported from
[spyweb](https://github.com/spyweb-app/spyweb)'s `cdp` API, so spyweb scripts move
over with few changes). The raw calls are native; the helpers are Lua
(`lua/page.lua`) and **report failure as `nil, message`** like spyweb does.

```
page:call(method, params)                 raw CDP command  -> result table
page:call_save(method, params, path)      saves the base64 `data` field to a file
page:wait_event(name [, ms] [, predicate])   or (name, { timeout_ms=, predicate= }); recent events are buffered
page:clear_events([name])   page:sleep(ms)   rpa.now()   rpa.sleep(ms)

page:open(url, [wait_until], [timeout_ms])   true | nil, err   (accepts "Page.loadEventFired" or "load" ...)
page:wait_for_url(pattern, [ms])   page:wait_for_response([predicate], [ms])   page:wait_for_idle([ms], [quiet_ms])
page:scroll{ max_scrolls=, step=, delay_ms=, until_selector=, until_bottom= }
page:type(sel, text, {real=})   page:set_user_agent(ua, {accept_language=,platform=})   page:set_extra_headers(t)
page:cookies([urls])   page:set_cookies(list)   page:block_resources({"image","font","*.css"})
```

Add your own helpers by extending the Lua table pages fall back to:

```lua
function rpa.Page:title_upper() return self:title():upper() end
```

### Differences from spyweb worth knowing

* **Blocking, single-threaded** (spyweb is async). Calls block; CDP events are
  processed whenever the module is waiting (`page:sleep`, any auto-wait).
* `page:wait_for_selector` is the native Playwright one: it returns a locator and
  **raises** on timeout (spyweb returned `true, info` / `nil, err`).
* spyweb's `os.clock()`-based polling loops measured CPU time, not wall time;
  helpers here use `rpa.now()` (monotonic ms).
* Not ported: `wss://` and custom headers on `connect` (local automation only),
  `browser:attach_session` / `wait_session_event`, `browser:wait_event`.

## Roles

`get_by_role(role, opts)` and the `role=` selector use Playwright's own role engine
(ARIA roles, implicit roles, accessible names). Options: `name`, `exact`, `checked`,
`disabled`, `expanded`, `include_hidden`, `level`, `pressed`, `selected`.

```lua
page:get_by_role("link", { name = "Email" }):click()      -- C#: GetByRole(AriaRole.Link, new() { Name = "Email" })
page:locator('role=link[name="Email"]'):click()            -- same, selector form
```

Matching follows Playwright exactly: `get_by_role` names are case-insensitive
substrings unless `exact = true`; in the `role=` selector a bare `name="Email"` is an
exact, case-sensitive match, `name="email"i` ignores case, and `name=/regex/i` is a regex.

## Iframes

Cross-origin and same-origin iframes, nested iframes, and iframes that navigate or appear
late all work, with Playwright's auto-waiting inside the frame. Out-of-process (cross-site)
iframes are attached automatically.

```lua
-- C#: await page2.FrameLocator("iframe[name=\"filter\"]").GetByRole(AriaRole.Button, new() { Name = "Clear" }).ClickAsync();
page2:frame_locator('iframe[name="filter"]'):get_by_role("button", { name = "Clear" }):click()

-- nested, and chained from a locator
page:frame_locator("iframe#outer"):frame_locator("iframe#inner"):locator("#ok"):click()
page:locator("#panel"):frame_locator("iframe"):first():get_by_label("City"):fill("Oslo")
```

A click inside an iframe is only reported as done once the frame actually received the mouse
event; if something in the parent page covers the iframe, it waits (and times out with
"pointer events did not reach the element's frame") instead of clicking the cover.

A frame locator is strict like a Playwright one: if its selector matches several iframes,
actions fail until you narrow it with `:first()`, `:last()` or `:nth(i)`. The selector
string form `iframe >> internal:control=enter-frame >> <selector>` works anywhere a selector does.

## Clearing fields

```lua
page:locator("#name"):clear()          -- same as fill("")
page:clear("#name")                    -- selector shortcut
page:locator("#name"):clear():fill("Ada") -- clear, then fill; fill replaces the whole value anyway
```

`clear` waits for the field to be visible, enabled and editable like `fill`, and fires `input`/`change`.
`fill` itself selects and replaces the existing content, so `clear` is mainly for the field you want empty.

## Waiting for a person

`io.input()` only *returns* the current input file; it never reads. Use `io.read()` or:

```lua
rpa.pause("Log in in the browser window, then press Enter... ")
```

`rpa.pause` prints the prompt, discards anything typed or buffered earlier (so a stale Enter cannot skip it),
and blocks until a new line arrives. If stdin is closed or not interactive it raises an error instead of
silently continuing. Returns the line typed.

## Ctrl+C

Every rpa call blocks until it is done (there are no background threads), so a script runs strictly
top to bottom. Pressing Ctrl+C stops the automation: any wait (`sleep`, auto-waits, page loads,
`rpa.pause`) ends within about 100 ms with the error `interrupted (Ctrl+C): the automation was stopped`,
and a browser that rpa launched is closed. The interruption is sticky, so every later rpa call fails the
same way and a `pcall` around the automation cannot carry on. A second Ctrl+C ends the process at once.

If you start the automation from another script (`os.execute("lua automation.lua")`), Ctrl+C reaches
both Lua processes. Check `os.execute`'s results (`ok, how, code`) before continuing in the outer script.

## Lua version mismatch

The module is built per Lua version. Loading a build into a different Lua (for example the Lua 5.4 build in
Lua 5.5) used to crash with no message because the C ABIs differ; it now raises a normal, catchable error
saying which version the build is for. Use the `rpa-lua5.X-*` asset that matches your interpreter.

## Select options

```lua
-- C#: await page.Locator("#country").SelectOptionAsync(new[] { new SelectOptionValue() { Label = "Norway" } });
page:locator("#country"):select_option({ label = "Norway" })
page:locator("#country"):select_option({ value = "NO" })       -- or { index = 0 } (0-based, as in Playwright)
page:locator("#country"):select_option("Norway")                -- a string matches a value or a label
page:locator("#tags"):select_option({ "a", "b" })               -- <select multiple>: replaces the selection
page:locator("#tags"):select_option({})                         -- clears a multi-select
page:select_option("#country", { label = "Norway" })            -- selector shortcut
```

It returns the selected values, fires `input`/`change`, and auto-waits until the select is visible and
enabled and the option exists (so dependent dropdowns that fill in later work). A misspelled option key is an
error rather than a silent "select nothing". Works inside iframes.

## Load state and popups

```lua
page:wait_for_load_state()                  -- "load" (default) | "domcontentloaded" | "networkidle"
page:wait_for_load_state("networkidle", { timeout = 60000 })
```

It waits for the page's *current* document and returns immediately if it already got that far
(a `click` that navigates the tab waits for the new document to commit first).

Playwright's `page.Popup += handler` becomes `expect_popup(action)`: Lua calls block, so a handler
cannot run in the background. Your function runs, and the popup it opened comes back as a normal page:

```lua
-- C#: page.Popup += async (_, popup) => { await popup.WaitForLoadStateAsync(); page2 = popup; };
local page2 = page:expect_popup(function() page:get_by_role("link", { name = "Open report" }):click() end)
page2:wait_for_load_state()
page2:frame_locator('iframe[name="filter"]'):get_by_role("button", { name = "Clear" }):click()
page2:close()
```

Works for `window.open`, `target=_blank` links and `rel=noopener`. Or arm first and wait after:
`local w = page:expect_popup(); page:click("#open"); local page2 = w:wait()`. A popup opened with a URL
is returned once that URL has committed; `window.open("")` returns the blank page at once.
`{ timeout = ms }` works on both. A popup is a full page, so `page2:expect_download(...)` captures
downloads started in it.

## Downloads

Playwright's `WaitForDownloadAsync(action)` becomes `page:expect_download(action)`. Lua calls
block, so it can't start waiting in the background; instead the listener is armed, your
function runs, and the download it started is returned.

```lua
-- C#: var download = await page.RunAndWaitForDownloadAsync(async () => await page.GetByText("Export").ClickAsync());
--     await download.SaveAsAsync(Path.Combine(dir, download.SuggestedFilename));
local dl = page:expect_download(function()
  page:get_by_role("link", { name = "Export" }):click()
end)
print(dl.suggested_filename, dl.url)
dl:save_as("/data/reports/" .. dl.suggested_filename)   -- waits until finished; creates folders
```

Or arm first and wait after: `local w = page:expect_download(); page:click("#go"); local dl = w:wait()`.
`{ timeout = ms }` (default: the page timeout) works on `expect_download`, `wait`, and the Download methods.

| Download | |
|---|---|
| `dl.url`, `dl.suggested_filename` | |
| `dl:save_as(path)` | waits for completion, copies to `path` (parent folders are created), returns `path` |
| `dl:path()` | temporary file, once finished; deleted when the browser closes, e.g. `xlsx.open(dl:path())` |
| `dl:failure()` | `nil` if it completed, else `"canceled"` |
| `dl:cancel()`, `dl:delete()` | |

Clicking a download link does not wait for a navigation, and `page:go(url)` to a URL that
answers with an attachment starts the download instead of raising. Only downloads started
by this page's frames (iframes included) are matched; call `expect_download` on the popup
for downloads that start in a popup. Calling it makes the browser keep downloads in a
temporary directory (`allowAndName`), which also applies if you attached to your own Chrome.

## Gotchas

* `goto` is reserved in Lua 5.2+: use `page:go(url)`.
* Since Chrome 136 `--remote-debugging-port` is ignored for the *default*
  profile; start Chrome with a separate `--user-data-dir`.
* Running as root / in a container needs `no_sandbox = true` (or `RPA_NO_SANDBOX=1`).
* Env: `RPA_CHROME` / `CHROME` / `CHROME_PATH` choose the browser.

See [ROADMAP.md](ROADMAP.md) for what is verified, what isn't, and what's next.

## Build and test

```sh
cargo build --release                                        # Lua 5.4 (default)
cargo build --release --no-default-features --features lua53 # lua51 … lua55
RPA_NO_SANDBOX=1 lua5.4 tests/test.lua "./target/release/lib?.so"   # Playwright-style layer
RPA_NO_SANDBOX=1 lua5.4 tests/cdp.lua  "./target/release/lib?.so"   # raw CDP + helpers
RPA_NO_SANDBOX=1 lua5.4 tests/roles.lua  "./target/release/lib?.so"  # role engine
RPA_NO_SANDBOX=1 lua5.4 tests/frames.lua "./target/release/lib?.so"  # iframes (needs python3 + curl)
RPA_NO_SANDBOX=1 lua5.4 tests/downloads.lua "./target/release/lib?.so" # downloads (needs python3 + curl)
RPA_NO_SANDBOX=1 lua5.4 tests/popups.lua "./target/release/lib?.so"    # popups + load state (needs python3 + curl)
RPA_NO_SANDBOX=1 lua5.4 tests/select.lua "./target/release/lib?.so"    # select_option
RPA_NO_SANDBOX=1 lua5.4 tests/fill.lua "./target/release/lib?.so"      # clear/fill
RPA_NO_SANDBOX=1 lua5.4 tests/pause.lua "./target/release/lib?.so"     # rpa.pause (Unix)
python3 tests/interrupt.py lua5.4 "./target/release/lib?.so"            # Ctrl+C (Unix)
python3 tests/pause_tty.py lua5.4 "./target/release/lib?.so"            # rpa.pause on a pty
```

Release binaries are built per Lua version for Linux x64 and Windows x64/x86 by
pushing a `v*` tag (same workflow as lua-xlsx).

## Roadmap (summary; details in ROADMAP.md)

Carried over from the webauto spike: `page:on(...)` events, `reload`/`go_back`/`go_forward`, frame-level `evaluate`,
real keyboard and `select_option`/`check`, network interception,
trace mode. From spyweb: session-level calls, `Fetch.fulfillRequest` helpers. lua-xlsx stays a separate, independent module; lua-rpa shares its conventions
(options tables, error style, release layout).

## Credits and licences

MIT (see `LICENSE`). Incorporates code from **webauto** (this author's lua-ruby
spike), **spyweb** (MIT OR Apache-2.0) and Playwright's injected script
(Apache-2.0, see `third_party/playwright`).
