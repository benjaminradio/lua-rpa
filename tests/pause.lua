-- rpa.pause: waits for a line on stdin; refuses to continue when stdin has nobody to ask.
-- Usage: lua tests/pause.lua [cpath-pattern]      (Unix: uses sh, printf and the same interpreter)
if arg[1] then package.cpath = arg[1] .. ";" .. package.cpath end
if arg[2] == "child" then
  local rpa = require("rpa")
  local ok, line = pcall(rpa.pause, "prompt> ")
  print(ok and ("got:" .. line) or ("error:" .. tostring(line)))
  return
end

local lua = arg[-1] or "lua"
local script = arg[0]
local cpath = arg[1] or ""
local passed = 0
local function run(feed)
  local p = assert(io.popen(("%s | %q %q %q child 2>&1"):format(feed, lua, script, cpath)))
  local out = p:read("a"); p:close(); return out
end
local function has(out, needle, msg)
  if not out:find(needle, 1, true) then error(("%s: %q not in %q"):format(msg, needle, out), 2) end
  passed = passed + 1
end

has(run("printf 'hello world\\n'"), "got:hello world", "returns the typed line")
has(run("printf 'hello world\\n'"), "prompt> ", "shows the prompt")
has(run("printf 'crlf\\r\\n'"), "got:crlf", "strips CRLF")
has(run("printf ''"), "rpa.pause: stdin is closed or not interactive", "closed stdin is an error, not a silent skip")
has(run("true"), "rpa.pause: stdin is closed", "empty stdin is an error")

print(("ok: %d assertions passed"):format(passed))
