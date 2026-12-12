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
page:locator(sel)  :get_by_text/_label/_role/_placeholder/_test_id
page:click(sel) :fill(sel, text) :wait_for_selector(sel, {state=}) :press(key) :set_default_timeout(ms)
locator: :locator :first :last :nth :get_by_*  :click :dblclick :hover :fill :focus :press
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
* Not yet ported: `ws://`-only (no `wss://`, so remote CDP services such as
  Cloudflare Browser Rendering don't work yet), no custom headers on `connect`,
  `browser:attach_session` / `wait_session_event`, `browser:wait_event`.

## Gotchas

* `goto` is reserved in Lua 5.2+: use `page:go(url)`.
* Since Chrome 136 `--remote-debugging-port` is ignored for the *default*
  profile; start Chrome with a separate `--user-data-dir`.
* Running as root / in a container needs `no_sandbox = true` (or `RPA_NO_SANDBOX=1`).
* Env: `RPA_CHROME` / `CHROME` / `CHROME_PATH` choose the browser.

## Build and test

```sh
cargo build --release                                        # Lua 5.4 (default)
cargo build --release --no-default-features --features lua53 # lua51 … lua55
RPA_NO_SANDBOX=1 lua5.4 tests/test.lua "./target/release/lib?.so"   # Playwright-style layer
RPA_NO_SANDBOX=1 lua5.4 tests/cdp.lua  "./target/release/lib?.so"   # raw CDP + helpers
```

Release binaries are built per Lua version for Linux x64 and Windows x64/x86 by
pushing a `v*` tag (same workflow as lua-xlsx).

## Roadmap

Carried over from the webauto spike: iframes (biggest gap), `page:on(...)` events,
downloads/popups, real keyboard and `select_option`/`check`, network interception,
trace mode. From spyweb: `wss://` + headers, session-level calls, `Fetch.fulfillRequest`
helpers. Toolkit: share conventions with lua-xlsx (options tables, error style,
release layout) and add recipes combining the two.

## Credits and licences

MIT (see `LICENSE`). Incorporates code from **webauto** (this author's lua-ruby
spike), **spyweb** (MIT OR Apache-2.0) and Playwright's injected script
(Apache-2.0, see `third_party/playwright`).
