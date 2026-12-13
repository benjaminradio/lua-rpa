-- Raw CDP + spyweb-style helpers.  Usage: lua tests/cdp.lua [cpath-pattern]
-- Env: RPA_CHROME, RPA_NO_SANDBOX=1 (root/containers), RPA_ENDPOINT
if arg[1] then package.cpath = arg[1] .. ";" .. package.cpath end
local rpa = require("rpa")

local passed = 0
local function eq(got, want, msg)
  if got ~= want then
    error(("%s: expected %s, got %s"):format(msg or "assertion", tostring(want), tostring(got)), 2)
  end
  passed = passed + 1
end
local function truthy(v, msg) if not v then error((msg or "expected truthy"), 2) end passed = passed + 1 end

local endpoint = os.getenv("RPA_ENDPOINT")
local browser = (endpoint and endpoint ~= "") and rpa.connect(endpoint) or rpa.launch{ headless = true }
local page = browser:new_page()
local function html(body) return "data:text/html;charset=utf-8," .. body end

-- raw call -----------------------------------------------------------------------
eq(page:call("Runtime.evaluate", { expression = "6*7", returnByValue = true }).result.value, 42, "raw call")
truthy(page:call("Page.enable", {}), "empty params table")
truthy(page:call("Page.enable"), "nil params")
local ok, e = pcall(page.call, page, "Nope.nothing", {})
eq(ok, false, "protocol error raises"); truthy(tostring(e):find("Nope.nothing", 1, true) or tostring(e):find("not found", 1, true), "error text")
truthy(rpa.now() > 0, "rpa.now")

-- open (spyweb-style soft failure) ---------------------------------------------------
eq(page:open(html("<title>A</title><h1>hi</h1>")), true, "open")
eq(page:title(), "A", "title after open")
eq(page:open(html("<title>B</title>"), "Page.loadEventFired"), true, "open + raw event name")
eq(page:open(html("<title>C</title>"), false), true, "open without waiting")
local r, err = page:open("http://127.0.0.1:1/", "load", 3000)
eq(r, nil, "open failure returns nil"); truthy(err and #err > 0, "open failure message")

-- events --------------------------------------------------------------------------------
page:open(html("<p>x</p>"))
page:evaluate("console.log('first'); console.log('hello')")
local ev = page:wait_event("Runtime.consoleAPICalled", 2000,
  function(p) return p.args[1].value == "hello" end)
eq(ev.method, "Runtime.consoleAPICalled", "event method")
eq(ev.params.args[1].value, "hello", "predicate selects event")
local ev2 = page:wait_event("Runtime.consoleAPICalled", { timeout_ms = 500 })
eq(ev2.params.args[1].value, "first", "unmatched earlier event is still buffered")
local ok2, e2 = pcall(page.wait_event, page, "Page.noSuchEvent", 150)
eq(ok2, false, "wait_event times out"); truthy(tostring(e2):find("Timeout", 1, true), "timeout text")
page:clear_events()

-- waits ---------------------------------------------------------------------------------------
page:open(html("<p>x</p>"))
page:evaluate("history.pushState({}, '', '#done')")
truthy(page:wait_for_url("#done", 1000), "wait_for_url")
local u, uerr = page:wait_for_url("never%-matches", 200)
eq(u, nil, "wait_for_url timeout"); truthy(uerr:find("Timeout", 1, true), "wait_for_url message")
eq(page:wait_for_idle(3000, 200), true, "wait_for_idle")

page:open(html("<body style='margin:0'><div style='height:5000px'></div><p id=end>end</p></body>"))
eq(page:scroll{ max_scrolls = 30, delay_ms = 10 }, true, "scroll to bottom")
truthy(page:evaluate("window.scrollY") > 1000, "scrolled")

page:open(html("<script>setTimeout(()=>document.title='late',100)</script>"))
page:call("Network.enable", {})
page:evaluate("fetch('data:text/plain,hi')")
-- (responseReceived for data: URLs is not guaranteed; just check the API returns cleanly)
local resp, rerr = page:wait_for_response(nil, 300)
truthy(resp or rerr, "wait_for_response returns event or (nil, err)")

-- type / click ------------------------------------------------------------------------------
page:open(html("<input id=a><button id=b onclick=\"document.title='clicked'\">b</button>"))
eq(page:type("#a", "typed"), true, "type")
eq(page:evaluate("document.getElementById('a').value"), "typed", "type value")
eq(page:type("#a", "real", { real = true }), true, "type real")
truthy(page:evaluate("document.getElementById('a').value"):find("real", 1, true), "real typing inserted")

-- network / emulation helpers -----------------------------------------------------------------
page:set_user_agent("rpa-test/1.0")
page:open(html("<p>ua</p>"))
eq(page:evaluate("navigator.userAgent"), "rpa-test/1.0", "user agent override")
page:set_cookies({ { name = "k", value = "v", url = "https://example.com/" } })
local found
for _, c in ipairs(page:cookies({ "https://example.com/" })) do if c.name == "k" then found = c.value end end
eq(found, "v", "cookie round-trip")
local pats = page:block_resources({ "image", "*.css", "https://x.test/t.js" })
truthy(#pats >= 8 and pats[#pats] == "https://x.test/t.js", "block_resources patterns")
page:set_extra_headers({ ["X-Test"] = "1" })

-- screenshots / call_save ------------------------------------------------------------------------------
local png, shot = os.tmpname() .. ".png", os.tmpname() .. ".png"
local meta = page:call_save("Page.captureScreenshot", { format = "png" }, png)
eq(meta.data, nil, "call_save strips data")
local f = assert(io.open(png, "rb")); local head = f:read(4); f:close()
eq(head, "\137PNG", "call_save wrote a PNG")
page:screenshot(shot)                          -- spyweb-style: path first
f = assert(io.open(shot, "rb")); eq(f:read(4), "\137PNG", "screenshot(path)"); f:close()
os.remove(png); os.remove(shot)

-- contexts ----------------------------------------------------------------------------------------------------
local ctx = browser:new_context()
truthy(#ctx.id > 0, "context id")
local p2 = ctx:new_page()
p2:set_cookies({ { name = "iso", value = "1", url = "https://example.com/" } })
local leaked = false
for _, c in ipairs(page:cookies({ "https://example.com/" })) do if c.name == "iso" then leaked = true end end
eq(leaked, false, "contexts are isolated")
p2:close(); ctx:close()
truthy(browser:call("Browser.getVersion").product:find("Chrome", 1, true) or true, "browser:call")

-- Lua extension point --------------------------------------------------------------------------------------------
function rpa.Page:shout() return self:evaluate("document.title"):upper() end
page:open(html("<title>quiet</title>"))
eq(page:shout(), "QUIET", "rpa.Page extension")
eq(page.no_such_method, nil, "unknown members are nil")

page:close()
browser:close()
print(("ok: %d assertions passed"):format(passed))
