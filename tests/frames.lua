-- iframe support: same-process (file://) and out-of-process (cross-site over HTTP).
-- Usage: lua tests/frames.lua [cpath-pattern]     Needs python3 for the local HTTP server.
if arg[1] then package.cpath = arg[1] .. ";" .. package.cpath end
local rpa = require("rpa")

local passed = 0
local function eq(got, want, msg)
  if got ~= want then
    error(("%s: expected %s, got %s"):format(msg or "assertion", tostring(want), tostring(got)), 2)
  end
  passed = passed + 1
end
local function fails(fn, pattern, msg)
  local ok, e = pcall(fn)
  if ok then error((msg or "expected an error") .. " but call succeeded", 2) end
  if pattern and not tostring(e):find(pattern, 1, true) then
    error(("%s: error %q does not contain %q"):format(msg or "error", tostring(e), pattern), 2)
  end
  passed = passed + 1
end

local cwd = os.getenv("PWD") or "."
local dir = (arg[0]:match("^(.*)/[^/]*$") or ".")
if dir:sub(1, 1) ~= "/" then dir = cwd .. "/" .. dir end
local fixtures = dir .. "/fixtures/frames"

local function suite(label, browser, outer_url)
  local page = browser:new_page()
  page:set_default_timeout(8000)
  page:go(outer_url)

  -- the main frame still works, and `role=` selectors are available
  eq(page:locator('role=link[name="Email"]'):count(), 1, label .. ": role= selector")
  eq(page:get_by_role("button", { name = "Top" }):count(), 1, label .. ": get_by_role")

  local filter = page:frame_locator('iframe[name="filter"]')
  -- Playwright's C#: FrameLocator("iframe[name=\"filter\"]").GetByRole(Button, { Name = "Clear" }).ClickAsync()
  filter:get_by_role("button", { name = "Clear" }):click()
  eq(filter:locator("#out"):inner_text(), "cleared", label .. ": click inside iframe")
  eq(filter:get_by_label("City"):input_value(), "", label .. ": click ran the iframe's handler")

  -- selector-string form, and wait/visible/count helpers
  eq(page:locator('iframe[name="filter"] >> internal:control=enter-frame >> role=button[name="Clear"]'):count(), 1,
    label .. ": enter-frame selector string")
  eq(filter:get_by_role("button", { name = "Nope" }):count(), 0, label .. ": count 0 in frame")
  eq(filter:locator("#clear"):is_visible(), true, label .. ": is_visible in frame")
  page:wait_for_selector('iframe[name="filter"] >> internal:control=enter-frame >> #city')

  -- fill and read
  filter:get_by_label("City"):fill("Oslo")
  eq(filter:locator("#city"):input_value(), "Oslo", label .. ": fill in frame")
  filter:locator("#city"):press("x")

  -- auto-wait: a button that appears 500ms after load; one below the fold
  filter:get_by_role("button", { name = "Late" }):click()
  eq(filter:locator("#out"):inner_text(), "late clicked", label .. ": auto-wait for late element")
  filter:get_by_role("button", { name = "Far away" }):click()
  eq(filter:locator("#out"):inner_text(), "far clicked", label .. ": scrolled into view inside frame")

  -- something in the PARENT page covers the iframe: the click must not "succeed" silently.
  -- It waits for the overlay to go away (then clicks), instead of reporting a click that never arrived.
  page:evaluate([[(() => { const o = document.createElement('div'); o.id = 'cover';
    o.style.cssText = 'position:fixed;inset:0;z-index:9999;background:rgba(0,0,0,0.01)';
    document.body.append(o); setTimeout(() => o.remove(), 900); })()]])
  filter:locator("#city"):fill("Rome")
  local t_cover = rpa.now()
  filter:get_by_role("button", { name = "Clear" }):click()
  eq(rpa.now() - t_cover > 600, true, label .. ": waited for the covering overlay to go away")
  eq(filter:locator("#out"):inner_text(), "cleared", label .. ": click landed once the overlay was gone")
  eq(filter:locator("#city"):input_value(), "", label .. ": and its handler ran")
  fails(function()
    page:evaluate([[(() => { const o = document.createElement('div'); o.id = 'cover2';
      o.style.cssText = 'position:fixed;inset:0;z-index:9999'; document.body.append(o); })()]])
    filter:get_by_role("button", { name = "Clear" }):click{ timeout = 1200 }
  end, "pointer events did not reach", label .. ": a permanent overlay is reported, not ignored")
  page:evaluate("document.getElementById('cover2').remove()")

  -- the main page is unaffected, even after acting in the frame
  page:get_by_role("button", { name = "Top" }):click()
  eq(page:title(), "top clicked", label .. ": main-frame click after frame actions")

  -- navigating inside the frame
  filter:get_by_role("link", { name = "Next page" }):click()
  filter:get_by_role("heading", { name = "Second page" }):wait_for()
  eq(filter:locator("h2"):inner_text(), "Second page", label .. ": frame navigated")
  filter:get_by_role("button", { name = "Back" }):click()
  eq(page:title(), "top clicked", label .. ": still same top page")

  -- nested iframes
  local deep = page:frame_locator("iframe[name=nested]"):frame_locator("iframe[name=deep]")
  deep:get_by_role("button", { name = "Deep" }):click()
  eq(deep:locator("#out"):inner_text(), "deep clicked", label .. ": nested frame click")
  eq(page:frame_locator("iframe[name=nested]"):locator("p"):inner_text(), "nest", label .. ": parent of nested")

  -- errors
  fails(function() page:frame_locator("iframe"):locator("#city"):click{ timeout = 800 } end,
    "strict mode violation", label .. ": ambiguous iframe selector is strict")
  eq(page:frame_locator("iframe"):first():locator("h2"):count(), 1, label .. ": :first() picks one")
  fails(function() page:frame_locator("iframe[name=missing]"):locator("b"):click{ timeout = 600 } end,
    "Timeout", label .. ": missing frame times out")
  fails(function() page:frame_locator("#top"):locator("b"):click{ timeout = 600 } end,
    "not an iframe", label .. ": non-iframe owner")
  eq(filter:owner():get_attribute("name"), "filter", label .. ": owner()")
  page:close()
end

-- 1. same-process iframes (file://) ---------------------------------------------------
local browser = rpa.launch{ headless = true }
suite("same-process", browser, "file://" .. fixtures .. "/outer.html")
browser:close()

-- 2. out-of-process iframes: the outer page is on 127.0.0.1, the iframes on
--    localhost (a different site), and site isolation is forced on.
local port = 18700 + (os.time() % 200)
local pidfile = os.tmpname()
os.execute(("cd %q && python3 -m http.server %d --bind 0.0.0.0 >/dev/null 2>&1 & echo $! > %q")
  :format(fixtures, port, pidfile))
local pid = io.open(pidfile):read("*l"); os.remove(pidfile)
local function stop() os.execute("kill " .. pid .. " 2>/dev/null") end
local ok, err = pcall(function()
  local up = false
  for _ = 1, 50 do
    if os.execute(("curl -sf http://127.0.0.1:%d/outer.html >/dev/null"):format(port)) then up = true break end
    os.execute("sleep 0.1")
  end
  assert(up, "test HTTP server did not start")
  local b = rpa.launch{ headless = true, args = { "--site-per-process" } }
  local ok2, e2 = pcall(function()
    local url = ("http://127.0.0.1:%d/outer.html?inner=%s"):format(port,
      ("http://localhost:%d/"):format(port))
    suite("out-of-process", b, url)
    -- prove the iframes really were cross-process
    local p = b:new_page(); p:go(url)
    p:frame_locator("iframe[name=filter]"):locator("#clear"):wait_for()
    local n = 0
    for _, t in ipairs(b:call("Target.getTargets").targetInfos) do if t.type == "iframe" then n = n + 1 end end
    eq(n >= 1, true, "iframes are separate targets (OOPIF)")
    p:close()
  end)
  b:close()
  assert(ok2, e2)
end)
stop()
if not ok then error(err, 0) end

print(("ok: %d assertions passed"):format(passed))
