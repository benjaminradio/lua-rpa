-- select_option.  Usage: lua tests/select.lua [cpath-pattern]
if arg[1] then package.cpath = arg[1] .. ";" .. package.cpath end
local rpa = require("rpa")

local passed = 0
local function eq(got, want, msg)
  if got ~= want then
    error(("%s: expected %s, got %s"):format(msg or "assertion", tostring(want), tostring(got)), 2)
  end
  passed = passed + 1
end
local function list(t) return table.concat(t, ",") end
local function fails(fn, pattern, msg)
  local ok, e = pcall(fn)
  if ok then error((msg or "expected an error") .. " but call succeeded", 2) end
  if pattern and not tostring(e):find(pattern, 1, true) then
    error(("%s: error %q does not contain %q"):format(msg or "error", tostring(e), pattern), 2)
  end
  passed = passed + 1
end

local browser = rpa.launch{ headless = true }
local page = browser:new_page()
page:set_default_timeout(5000)

local frame_src = [[<select id=fs><option value=f1>First</option><option value=f2>Second</option></select>]]
page:go("data:text/html;charset=utf-8," .. [[
<select id=one onchange="window.changes=(window.changes||0)+1">
  <option value="">-- choose --</option>
  <option value="a">Option A</option>
  <option value="b">Option   B</option>
  <option value="c" disabled>Option C</option>
</select>
<select id=multi multiple><option value=x>X</option><option value=y>Y</option><option value=z>Z</option></select>
<select id=off disabled><option value=q>Q</option></select>
<select id=late></select>
<div id=notselect>hi</div>
<iframe name=f srcdoc="]] .. frame_src:gsub('"', "&quot;") .. [["></iframe>
<script>setTimeout(()=>{ const s=document.getElementById('late');
  s.innerHTML='<option value=L1>Loaded 1</option><option value=L2>Loaded 2</option>'; }, 500)</script>]])

local function val(sel) return page:evaluate("document.querySelector('" .. sel .. "').value") end

-- C#: SelectOptionAsync(new[] { new SelectOptionValue() { Label = "option" } })
local one = page:locator("#one")
eq(list(one:select_option({ label = "Option A" })), "a", "by label (returns the value)")
eq(val("#one"), "a", "selection applied")
eq(page:evaluate("window.changes"), 1, "change event fired")
eq(list(one:select_option({ value = "b" })), "b", "by value")
eq(list(one:select_option({ index = 0 })), "", "by index (0-based)")
eq(list(one:select_option("Option A")), "a", "plain string matches a label")
eq(list(one:select_option("b")), "b", "plain string matches a value")
eq(list(one:select_option({ label = "Option B" })), "b", "label whitespace is normalised")
eq(list(page:select_option("#one", { label = "Option A" })), "a", "page shortcut")
eq(list(one:select_option({ { label = "Option A" } })), "a", "array of option tables")

-- multiple
local multi = page:locator("#multi")
eq(list(multi:select_option({ "x", "z" })), "x,z", "multiple by strings")
eq(page:evaluate("[...document.getElementById('multi').selectedOptions].map(o=>o.value).join()"), "x,z", "multi applied")
eq(list(multi:select_option({ { value = "y" }, { label = "Z" } })), "y,z", "multiple, mixed specs; replaces the selection")

-- an empty list clears a multi-select, as in Playwright
eq(list(multi:select_option({})), "", "empty list returns nothing")
eq(page:evaluate("document.getElementById('multi').selectedOptions.length"), 0, "empty list clears the selection")

-- options that appear later (dependent dropdown): auto-waits
eq(list(page:locator("#late"):select_option({ label = "Loaded 2" })), "L2", "waits for options to appear")

-- failures
fails(function() one:select_option({ label = "Nope" }, { timeout = 500 }) end,
  "did not find some options", "missing option")
fails(function() one:select_option({ label = "Option C" }, { timeout = 500 }) end,
  "option being selected is not enabled", "disabled option")
fails(function() page:locator("#off"):select_option("q", { timeout = 500 }) end,
  "element is not enabled", "disabled select")
fails(function() page:locator("#notselect"):select_option("q", { timeout = 500 }) end,
  "not a <select> element", "not a select")
fails(function() one:select_option({ lable = "Option A" }) end, "unknown option key", "typo in option key does not clear the selection")
eq(val("#one"), "a", "selection untouched after the typo")

-- inside an iframe
local f = page:frame_locator("iframe[name=f]")
eq(list(f:locator("#fs"):select_option({ label = "Second" })), "f2", "select inside an iframe")
eq(f:locator("#fs"):input_value(), "f2", "iframe select applied")

browser:close()
print(("ok: %d assertions passed"):format(passed))
