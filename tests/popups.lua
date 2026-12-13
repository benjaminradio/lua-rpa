-- Popups and wait_for_load_state.  Usage: lua tests/popups.lua [cpath-pattern]
-- Needs python3 and curl for the local server.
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
local port = 19200 + (os.time() % 200)
local pidfile = os.tmpname()
os.execute(("python3 %q %d >/dev/null 2>&1 & echo $! > %q"):format(dir .. "/fixtures/popups_server.py", port, pidfile))
local pid = io.open(pidfile):read("*l"); os.remove(pidfile)
local base = "http://127.0.0.1:" .. port

local ok, err = pcall(function()
  for _ = 1, 50 do
    if os.execute(("curl -sf %s/main.html >/dev/null"):format(base)) then break end
    os.execute("sleep 0.1")
  end
  local browser = rpa.launch{ headless = true }
  local page = browser:new_page()
  page:set_default_timeout(8000)
  page:go(base .. "/main.html")

  -- C#: page.Popup += async (_, popup) => { await popup.WaitForLoadStateAsync(); page2 = popup; };
  local popup = page:expect_popup(function() page:locator("#open"):click() end)
  popup:wait_for_load_state()
  eq(popup:title(), "child loaded", "load state waited for the slow script")
  eq(popup:url(), base .. "/child.html", "popup url")
  eq(page:url(), base .. "/main.html", "opener unchanged")

  -- the popup is a full page
  popup:locator("#ping"):click()
  eq(popup:title(), "pinged", "act in the popup")
  popup:close()
  page:locator("#none"):click()                       -- opener still works

  -- target=_blank links, with and without noopener
  local p2 = page:expect_popup(function() page:locator("#blank"):click() end)
  p2:wait_for_load_state("load")
  eq(p2:title(), "child loaded", "target=_blank popup")
  p2:close()
  local p3 = page:expect_popup(function() page:locator("#noopener"):click() end)
  p3:wait_for_load_state()
  eq(p3:title(), "child loaded", "rel=noopener popup")

  -- load states
  local t0 = rpa.now()
  p3:wait_for_load_state("domcontentloaded")
  p3:wait_for_load_state("load")
  eq(rpa.now() - t0 < 500, true, "already-reached states return immediately")
  p3:wait_for_load_state("networkidle")
  p3:wait_for_load_state{ timeout = 1000 }            -- options table only: defaults to "load"
  fails(function() p3:wait_for_load_state("sometime") end, "unknown load state", "bad state")
  p3:close()

  -- arm first, act, wait afterwards
  local waiter = page:expect_popup()
  page:locator("#open"):click()
  local p4 = waiter:wait()
  p4:wait_for_load_state()
  eq(p4:title(), "child loaded", "waiter form")

  -- downloads started in the popup are captured by the popup
  local dl = p4:expect_download(function() p4:locator("#csv"):click() end)
  eq(dl.suggested_filename, "p.csv", "download inside a popup")
  p4:close()

  -- window.open('') gives a blank popup
  local p5 = page:expect_popup(function() page:locator("#empty"):click() end)
  eq(p5:url(), "about:blank", "blank popup")
  p5:close()

  -- own-page load waiting: navigation, then a document that never finishes loading
  page:go(base .. "/hang.html", { wait_until = "commit" })
  fails(function() page:wait_for_load_state("load", { timeout = 400 }) end,
    'waiting for load state "load"', "load never reached")
  page:go(base .. "/main.html")
  page:wait_for_load_state()

  -- a click that navigates this tab, then wait for the new document
  page:locator("#same"):click()
  page:wait_for_load_state()
  eq(page:title(), "child loaded", "load state after a same-tab click navigation")
  page:go(base .. "/main.html")

  -- no popup: times out with a clear message
  fails(function() page:expect_popup(function() end, { timeout = 400 }) end,
    "waiting for a popup", "no popup")

  -- popups are listed as pages of the browser
  eq(#browser:pages() >= 1, true, "browser:pages")
  browser:close()
end)
os.execute("kill " .. pid .. " 2>/dev/null")
if not ok then error(err, 0) end
print(("ok: %d assertions passed"):format(passed))
