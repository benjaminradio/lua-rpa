-- Role engine: get_by_role options and the `role=` selector syntax.
-- Usage: lua tests/roles.lua [cpath-pattern]
if arg[1] then package.cpath = arg[1] .. ";" .. package.cpath end
local rpa = require("rpa")

local passed = 0
local function count(loc, want, msg)
  local got = loc:count()
  if got ~= want then error(("%s: expected %d match(es), got %d"):format(msg, want, got), 2) end
  passed = passed + 1
end

local browser = rpa.launch{ headless = true }
local page = browser:new_page()
page:go([[data:text/html,<h1>Top</h1><h2>Sub</h2>
<input type=checkbox checked aria-label=Agree><input type=checkbox aria-label=Other>
<button disabled>Off</button><button>On</button><button aria-pressed=true>Tog</button>
<div style="display:none"><button>Hidden</button></div>
<a href=x>Email me</a><a href=x>Email</a><div role=tab aria-selected=true>T1</div>
<button aria-expanded=true>Menu</button><nav aria-label=Main>n</nav>]])

count(page:get_by_role("checkbox", { checked = true }), 1, "checked")
count(page:get_by_role("checkbox", { checked = false }), 1, "unchecked")
count(page:get_by_role("button", { disabled = true }), 1, "disabled")
count(page:get_by_role("heading", { level = 2 }), 1, "heading level")
count(page:get_by_role("button", { pressed = true }), 1, "pressed")
count(page:get_by_role("tab", { selected = true }), 1, "selected")
count(page:get_by_role("button", { expanded = true }), 1, "expanded")
count(page:get_by_role("button", { name = "Hidden" }), 0, "hidden elements excluded")
count(page:get_by_role("button", { name = "Hidden", include_hidden = true }), 1, "include_hidden")
count(page:get_by_role("navigation", { name = "main" }), 1, "aria-label name, case-insensitive")

-- get_by_role names are case-insensitive substrings unless exact
count(page:get_by_role("link", { name = "email" }), 2, "name substring, case-insensitive")
count(page:get_by_role("link", { name = "Email", exact = true }), 1, "name exact")

-- the `role=` selector (as in Playwright: a bare quoted name is an exact match)
count(page:locator('role=link[name="Email"]'), 1, 'role=link[name="Email"]')
count(page:locator('role=link[name="email"i]'), 1, "role= i flag: case-insensitive, whole string")
count(page:locator('role=link[name="email"]'), 0, "role= bare name is case-sensitive")
count(page:locator("role=link[name=/^email/i]"), 2, "role= with regex")
count(page:locator("role=button"), 4, "role= bare role (visible buttons only)")
count(page:locator('role=link[name="Email"] >> nth=0'), 1, "role= chained with nth")
page:locator('role=link[name="Email"]'):click()

browser:close()
print(("ok: %d assertions passed"):format(passed))
