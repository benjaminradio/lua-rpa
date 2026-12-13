-- Usage: lua tests/test.lua [cpath-pattern]
--   e.g. lua tests/test.lua "./target/release/lib?.so"
-- Env:   RPA_CHROME      path to Chrome (otherwise auto-detected)
--        RPA_NO_SANDBOX  set to 1 when running as root / in containers
--        RPA_ENDPOINT    attach to a running Chrome instead of launching one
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
local function url(name) return "file://" .. dir .. "/fixtures/" .. name end

local endpoint = os.getenv("RPA_ENDPOINT")
local browser
if endpoint and endpoint ~= "" then
  browser = rpa.connect(endpoint)
else
  browser = rpa.launch{ headless = true }
end
print("browser:", browser:version(), endpoint and "(attached)" or "(launched)")

local page = browser:new_page()
page:go(url("form.html"))
eq(page:title(), "Rpa fixture", "title")
eq(page:evaluate("1 + 2"), 3, "evaluate number")
eq(page:evaluate("({a: [1, 2], b: 'x'})").b, "x", "evaluate object")
eq(page:evaluate("undefined"), nil, "evaluate undefined")
fails(function() page:evaluate("nope.boom") end, "nope is not defined", "evaluate error")

-- basic actions -----------------------------------------------------------------
local count = page:locator("#count")
page:locator("#inc"):click()
page:click("#inc")
eq(count:inner_text(), "2", "two clicks")

local name = page:get_by_label("Name")
name:fill("Ada")
eq(name:input_value(), "Ada", "fill via label")
eq(page:get_by_placeholder("your name"):input_value(), "Ada", "placeholder (case-insensitive)")
name:fill("")
eq(name:input_value(), "", "fill empty")
name:fill("x")
name:press("y")
eq(name:input_value(), "xy", "press types a character")
page:get_by_role("textbox", { name = "Password" }):fill("s3cret")
eq(page:locator("#pw"):input_value(), "s3cret", "role + accessible name")

-- locators ----------------------------------------------------------------------
local items = page:locator("#list li")
eq(items:count(), 3, "count")
eq(items:first():inner_text(), "one", "first")
eq(items:last():inner_text(), "three", "last")
eq(items:nth(1):inner_text(), "two", "nth")
eq(page:locator("#list"):locator("li"):count(), 3, "chaining")
fails(function() items:inner_text{ timeout = 500 } end, "strict mode violation", "strict mode")
eq(page:locator("#hidden"):is_visible(), false, "is_visible false")
eq(page:locator("#inc"):is_visible(), true, "is_visible true")
eq(page:locator("#nothing"):count(), 0, "count zero")
eq(page:locator("#inc"):get_attribute("id"), "inc", "get_attribute")
eq(page:get_by_text("Second page"):count(), 0, "get_by_text miss")
eq(page:get_by_text("increment"):count(), 1, "get_by_text (case-insensitive substring)")
eq(page:get_by_text("increment", { exact = true }):count(), 0, "get_by_text exact")
eq(tostring(page:locator("a")), "Locator(a)", "tostring")

-- auto-waiting: the things that make automation flaky without it -----------------------
-- 1. element that doesn't exist yet
page:locator("#late"):click()
eq(page:locator("#out"):inner_text(), "late clicked", "waits for element to appear")

-- 2. element covered by an overlay that goes away after ~500ms (a fresh load restarts the timers)
page:go(url("form.html"))
page:locator("#covered"):click()
eq(page:locator("#out"):inner_text(), "covered clicked", "waits out an overlay; click lands on the button")

-- 3. disabled until later
page:go(url("form.html"))
page:locator("#late-enable"):click()
eq(page:locator("#out"):inner_text(), "enabled clicked", "waits for enabled")

-- 4. moving element: must wait for it to stop
page:go(url("form.html"))
page:locator("#moving"):click()
eq(page:locator("#out"):inner_text(), "moving clicked", "waits for animation to settle")

-- 5. off-screen element is scrolled into view
page:locator("#far"):click()
eq(page:locator("#out"):inner_text(), "far clicked", "scrolls into view")

-- 6. shadow DOM is pierced by default
page:locator("#shadow-btn"):click()
eq(page:locator("#out"):inner_text(), "shadow clicked", "pierces shadow DOM")

-- 7. dialogs don't wedge the page
page:locator("#alerter"):click()
eq(page:locator("#out"):inner_text(), "after alert", "alert auto-dismissed")

-- timeouts are explicit, informative, and bounded
fails(function() page:locator("#hidden"):click{ timeout = 600 } end, "Timeout 600ms exceeded while clicking #hidden", "timeout message")
fails(function() page:locator("#hidden"):click{ timeout = 600 } end, "element is not visible", "timeout reason")
fails(function() page:locator("#missing"):click{ timeout = 300 } end, "waiting for #missing", "missing element reason")

-- wait_for ----------------------------------------------------------------------
page:go(url("form.html"))
page:locator("#late"):wait_for{ state = "attached" }
page:locator("#overlay"):wait_for{ state = "detached" }
page:locator("#hidden"):wait_for{ state = "hidden", timeout = 500 }
fails(function() page:locator("#hidden"):wait_for{ state = "visible", timeout = 300 } end, "Timeout 300ms", "wait_for visible")

-- navigation ----------------------------------------------------------------------
page:click("#next")
local t0 = page:title()
if t0 ~= "Page Two" then page:locator("h1"):wait_for{} end
eq(page:title(), "Page Two", "click navigates")
page:go(url("page2.html"), { wait_until = "domcontentloaded" })
eq(page:locator("h1"):inner_text(), "Second page", "locator works after navigation (new context)")
fails(function() page:go("http://127.0.0.1:1/") end, "ERR_", "failed navigation reports the error")

-- screenshot ----------------------------------------------------------------------
local png = page:screenshot()
eq(png:sub(2, 4), "PNG", "screenshot returns PNG bytes")
local out = os.tmpname()
page:screenshot{ path = out, full_page = true }
local f = assert(io.open(out, "rb")); local data = f:read("a"); f:close(); os.remove(out)
eq(data:sub(2, 4), "PNG", "screenshot written to path")

-- pages ---------------------------------------------------------------------------
page:go(url("page2.html"))  -- leave the error page
local second = browser:new_page()
second:go(url("form.html"))
eq(second:title(), "Rpa fixture", "second tab")
eq(page:title(), "Page Two", "first tab unaffected")
second:close()

page:close()  -- an attached browser keeps running, so tidy up the tabs we opened
browser:close()
fails(function() browser:new_page() end, "closed", "closed browser")
print(("ok: %d assertions passed"):format(passed))
