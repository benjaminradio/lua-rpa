-- clear() and fill() replacing existing text.  Usage: lua tests/fill.lua [cpath-pattern]
if arg[1] then package.cpath = arg[1] .. ";" .. package.cpath end
local rpa = require("rpa")

local passed = 0
local function eq(got, want, msg)
  if got ~= want then
    error(("%s: expected %q, got %q"):format(msg or "assertion", tostring(want), tostring(got)), 2)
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

local browser = rpa.launch{ headless = true }
local page = browser:new_page()
page:set_default_timeout(4000)
page:go("data:text/html;charset=utf-8," .. [[
<input id=name value="old text" oninput="window.n=(window.n||0)+1">
<textarea id=area>line one
line two</textarea>
<div id=rich contenteditable=true>some <b>rich</b> text</div>
<input id=ro value=fixed readonly>
<input id=off value=off disabled>
<input id=num type=number value=42>
<iframe name=f srcdoc="<input id=fi value='in frame'>"></iframe>]])

local function value(sel) return page:evaluate("document.querySelector('" .. sel .. "').value") end

-- clear
page:locator("#name"):clear()
eq(value("#name"), "", "clear input")
eq(page:evaluate("window.n"), 1, "clear fires an input event")
page:locator("#area"):clear()
eq(value("#area"), "", "clear textarea")
page:locator("#rich"):clear()
eq(page:evaluate("document.getElementById('rich').textContent"), "", "clear contenteditable")
page:locator("#num"):clear()
eq(value("#num"), "", "clear number input")
page:clear("#name")                                         -- page shortcut, already empty
eq(value("#name"), "", "clear is idempotent")

-- fill replaces whatever is there, never appends
page:locator("#name"):fill("first")
page:locator("#name"):fill("second")
eq(value("#name"), "second", "fill replaces")
page:locator("#area"):fill("a\nb")
eq(value("#area"), "a\nb", "fill textarea with newline")
page:locator("#rich"):fill("typed")
eq(page:evaluate("document.getElementById('rich').textContent"), "typed", "fill contenteditable")
page:locator("#name"):clear()
page:locator("#name"):fill("after clear")
eq(value("#name"), "after clear", "clear then fill")

-- not editable
fails(function() page:locator("#ro"):clear{ timeout = 500 } end, "element is not editable", "readonly")
fails(function() page:locator("#off"):clear{ timeout = 500 } end, "element is not enabled", "disabled")

-- inside an iframe
local fi = page:frame_locator("iframe[name=f]"):locator("#fi")
fi:clear()
eq(fi:input_value(), "", "clear in an iframe")
fi:fill("hello")
eq(fi:input_value(), "hello", "fill in an iframe")

browser:close()
print(("ok: %d assertions passed"):format(passed))
