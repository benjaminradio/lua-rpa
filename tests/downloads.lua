-- Downloads: expect_download / Download.  Usage: lua tests/downloads.lua [cpath-pattern]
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
local function read(path) local f = assert(io.open(path, "rb")); local d = f:read("a"); f:close(); return d end

local cwd = os.getenv("PWD") or "."
local dir = (arg[0]:match("^(.*)/[^/]*$") or ".")
if dir:sub(1, 1) ~= "/" then dir = cwd .. "/" .. dir end

local port = 18900 + (os.time() % 200)
local pidfile = os.tmpname()
os.execute(("python3 %q %d >/dev/null 2>&1 & echo $! > %q"):format(dir .. "/fixtures/downloads_server.py", port, pidfile))
local pid = io.open(pidfile):read("*l"); os.remove(pidfile)
local base = "http://127.0.0.1:" .. port

local outdir = os.tmpname(); os.remove(outdir)   -- a path that does not exist yet

local ok, err = pcall(function()
  for _ = 1, 50 do
    if os.execute(("curl -sf %s/page.html >/dev/null"):format(base)) then break end
    os.execute("sleep 0.1")
  end
  local browser = rpa.launch{ headless = true }
  local page = browser:new_page()
  page:set_default_timeout(8000)
  page:go(base .. "/page.html")

  -- 1. click a link that serves an attachment (WaitForDownloadAsync + click)
  local dl = page:expect_download(function() page:get_by_role("link", { name = "Export CSV" }):click() end)
  eq(dl.suggested_filename, "report 1.csv", "suggested filename")
  eq(dl.url, base .. "/report.csv", "url")
  local dest = outdir .. "/nested/dir/" .. dl.suggested_filename
  eq(dl:save_as(dest), dest, "save_as returns the path")
  eq(read(dest), "a,b\n1,2\n", "saved content, in a directory that did not exist")
  eq(dl:failure(), nil, "no failure")
  eq(read(dl:path()), "a,b\n1,2\n", "path() readable")

  -- 2. the same page can download again; each call gets its own download
  local dl2 = page:expect_download(function() page:locator("#csv"):click() end)
  eq(dl2:save_as(outdir .. "/second.csv"), outdir .. "/second.csv", "second download")

  -- 3. a slow download: save_as waits until it is complete
  local t_click = rpa.now()
  local slow = page:expect_download(function() page:locator("#slow"):click() end)
  eq(rpa.now() - t_click < 3000, true, 'a download click does not wait for a navigation')
  eq(slow.suggested_filename, "slow.bin", "slow filename")
  local t0 = rpa.now()
  slow:save_as(outdir .. "/slow.bin")
  eq(rpa.now() - t0 > 400, true, "save_as waited for completion")
  eq(#read(outdir .. "/slow.bin"), 10000, "slow file complete")

  -- 4. a download started from inside an iframe
  local d3 = page:expect_download(function()
    page:frame_locator("iframe[name=inner]"):get_by_role("link", { name = "Inner export" }):click()
  end)
  eq(d3.suggested_filename, "report 1.csv", "download from an iframe")

  -- 5. navigation to an attachment URL is a download, not a navigation error
  local d4 = page:expect_download(function() page:go(base .. "/report.csv") end)
  eq(d4.suggested_filename, "report 1.csv", "page:go to an attachment")
  eq(page:title(), "dl", "page was not navigated away")

  -- 6. arm first, act, wait afterwards
  local waiter = page:expect_download()
  page:locator("#csv"):click()
  local d5 = waiter:wait()
  eq(d5.suggested_filename, "report 1.csv", "waiter form")

  -- 7. blob link created by JavaScript (no server involved)
  local d6 = page:expect_download(function()
    page:evaluate([[(() => { const a = document.createElement('a');
      a.href = URL.createObjectURL(new Blob(['x,y\n'], {type: 'text/csv'}));
      a.download = 'blob.csv'; document.body.append(a); a.click(); })()]])
  end)
  eq(d6.suggested_filename, "blob.csv", "blob download")
  eq(read(d6:path()), "x,y\n", "blob content")
  d6:delete()

  -- 8. nothing downloads: times out with a clear message
  fails(function() page:expect_download(function() end, { timeout = 400 }) end,
    "waiting for a download to start", "timeout")

  local tmp = dl:path()
  browser:close()
  local f = io.open(tmp, "rb")
  eq(f, nil, "temporary download files are removed on close")
end)
os.execute("kill " .. pid .. " 2>/dev/null")
os.execute(("rm -rf %q"):format(outdir))
if not ok then error(err, 0) end
print(("ok: %d assertions passed"):format(passed))
