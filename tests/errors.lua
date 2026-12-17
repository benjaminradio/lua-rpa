-- Errors raised by the module must reach Lua as ordinary, catchable errors.
-- Regression test for a Windows abort ("panic in a function that cannot unwind") when
-- the module was built with panic = "abort". Needs no browser.
-- Usage: lua tests/errors.lua [cpath-pattern]
if arg[1] then package.cpath = arg[1] .. ";" .. package.cpath end
local rpa = require("rpa")

local passed = 0
local function raises(fn, pattern, msg)
  local ok, e = pcall(fn)
  if ok then error((msg or "expected an error") .. " but the call succeeded", 2) end
  if pattern and not tostring(e):find(pattern, 1, true) then
    error(("%s: error %q does not contain %q"):format(msg or "error", tostring(e), pattern), 2)
  end
  passed = passed + 1
end

raises(function() rpa.connect("127.0.0.1:1") end, "cannot connect", "connect to nothing")
raises(function() rpa.connect({}) end, "endpoint must be", "wrong argument type")
raises(function() rpa.launch{ executable = "/definitely/not/a/browser" } end, nil, "missing browser")
for _ = 1, 50 do                                  -- repeated, as a long script would
  raises(function() rpa.connect("127.0.0.1:1") end, "cannot connect", "repeated errors")
end

-- an error thrown from deep inside a method call (xpcall with a traceback handler too)
local ok, e = xpcall(function() rpa.connect("ws://127.0.0.1:1/devtools/browser/x") end, debug.traceback)
assert(not ok and tostring(e):find("cannot connect", 1, true), tostring(e))
passed = passed + 1

print(("ok: %d assertions passed"):format(passed))
