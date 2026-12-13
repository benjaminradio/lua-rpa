-- Page helpers written in Lua, loaded into `rpa.Page` when the module is
-- required. Pages fall back to this table for any method they do not define
-- natively, so you can add your own:
--
--     function rpa.Page:my_helper() return self:evaluate("document.title") end
--
-- Ported from spyweb's cdp.lua (MIT OR Apache-2.0, https://github.com/spyweb-app/spyweb),
-- re-based on this module's native page layer. Convention: helpers in this file
-- report failure spyweb-style, as `nil, message` (or `false, message`), instead
-- of raising; the native Playwright-style actions (click, fill, go,
-- wait_for_selector, ...) raise an error.

local rpa = __rpa_module
local Page = rpa.Page

local function json_str(s)
  -- JS string literal for use inside generated expressions.
  return '"' .. tostring(s):gsub('[%c"\\]', function(c)
    return string.format("\\u%04x", c:byte())
  end) .. '"'
end

local function caught(fn, ...)
  local ok, err = pcall(fn, ...)
  if ok then return true end
  return nil, (tostring(err):gsub("^[^\n]-:%d+: ", ""))
end

-- Navigate. `wait_until` is spyweb-style: a raw CDP event name (default
-- "Page.loadEventFired"), or false to return as soon as navigation commits.
-- Also accepts Playwright names ("load", "domcontentloaded", "networkidle", "commit").
local PLAYWRIGHT = { load = true, domcontentloaded = true, networkidle = true, commit = true }
function Page:open(url, wait_until, timeout_ms)
  if wait_until == nil then wait_until = "load" end
  if wait_until == "Page.loadEventFired" then wait_until = "load" end
  if wait_until == "Page.domContentEventFired" then wait_until = "domcontentloaded" end
  timeout_ms = timeout_ms or 30000
  if wait_until == false or PLAYWRIGHT[wait_until] then
    return caught(self.go, self, url, { wait_until = wait_until or "commit", timeout = timeout_ms })
  end
  -- Any other CDP event name: navigate, then wait for that event.
  self:clear_events(wait_until)
  local ok, err = caught(self.go, self, url, { wait_until = "commit", timeout = timeout_ms })
  if not ok then return nil, err end
  return caught(self.wait_event, self, wait_until, timeout_ms)
end

-- Wait until location.href contains `pattern` (a Lua pattern). Returns the URL.
function Page:wait_for_url(pattern, timeout_ms)
  timeout_ms = timeout_ms or 10000
  local start, url = rpa.now(), nil
  while true do
    url = self:evaluate("location.href")
    if url and string.find(url, pattern) then return url end
    if rpa.now() - start > timeout_ms then
      return nil, "Timeout waiting for URL pattern: " .. pattern .. " (current=" .. tostring(url) .. ")"
    end
    self:sleep(100)
  end
end

-- Wait for Network.responseReceived. `predicate(params)` picks the response.
-- Network events are only delivered after Network.enable, so call this
-- BEFORE the action that triggers the request (or use page:on_responses()).
function Page:wait_for_response(predicate, timeout_ms)
  timeout_ms = timeout_ms or 30000
  self:call("Network.enable", {})
  local ok, ev = pcall(self.wait_event, self, "Network.responseReceived", timeout_ms, predicate)
  if ok then return ev end
  if tostring(ev):find("Timeout", 1, true) then
    return nil, "Timeout waiting for response after " .. tostring(timeout_ms) .. "ms"
  end
  error(ev, 0)
end

-- Wait until the document is complete and no resource finished loading in the
-- last `quiet_ms` (default 500).
function Page:wait_for_idle(timeout_ms, quiet_ms)
  timeout_ms = timeout_ms or 10000
  quiet_ms = quiet_ms or 500
  local start = rpa.now()
  local last_busy = start
  while true do
    local state = self:evaluate([[(function() {
      const entries = performance.getEntriesByType("resource");
      const recent = entries.filter((e) => e.responseEnd === 0 || performance.now() - e.responseEnd < 250);
      return { readyState: document.readyState, recent: recent.length };
    })()]])
    local now = rpa.now()
    if not state or state.readyState ~= "complete" or state.recent > 0 then last_busy = now end
    if now - last_busy >= quiet_ms then return true end
    if now - start > timeout_ms then return nil, "Timeout waiting for page idle" end
    self:sleep(100)
  end
end

-- Scroll down in steps. opts: max_scrolls (20), step (px, default 80% of the
-- viewport), delay_ms (250), until_selector, until_bottom (default true).
function Page:scroll(opts)
  opts = opts or {}
  local until_bottom = opts.until_bottom
  if until_bottom == nil then until_bottom = true end
  for _ = 1, opts.max_scrolls or 20 do
    if opts.until_selector and self:evaluate(
        "document.querySelector(" .. json_str(opts.until_selector) .. ") !== null") then
      return true
    end
    local info = self:evaluate(string.format([[(function() {
      const step = %s || Math.max(250, Math.floor(window.innerHeight * 0.8));
      window.scrollBy(0, step);
      const maxY = Math.max(
        document.body ? document.body.scrollHeight : 0,
        document.documentElement ? document.documentElement.scrollHeight : 0
      ) - window.innerHeight;
      return { after: window.scrollY, maxY: maxY };
    })()]], opts.step and tostring(opts.step) or "null"))
    self:sleep(opts.delay_ms or 250)
    if until_bottom and info and info.after >= info.maxY then return true end
  end
  return false, "Scroll finished without reaching requested condition"
end

-- Type text. Default sets the value and fires input/change (Playwright's fill).
-- With { real = true }: click the element, then insert text like a keyboard would.
function Page:type(selector, text, opts)
  if opts and opts.real then
    local ok, err = caught(self.click, self, selector)
    if not ok then return nil, err end
    self:call("Input.insertText", { text = text })
    return true
  end
  return caught(self.fill, self, selector, text)
end

function Page:set_extra_headers(headers)
  self:call("Network.enable", {})
  self:call("Network.setExtraHTTPHeaders", { headers = headers or {} })
end

function Page:set_user_agent(user_agent, opts)
  opts = opts or {}
  self:call("Network.setUserAgentOverride", {
    userAgent = user_agent,
    acceptLanguage = opts.accept_language,
    platform = opts.platform,
  })
end

-- All cookies of the browser context, or those matching `urls` (array).
function Page:cookies(urls)
  self:call("Network.enable", {})
  if urls then return self:call("Network.getCookies", { urls = urls }).cookies end
  return self:call("Network.getAllCookies", {}).cookies
end

function Page:set_cookies(cookies)
  self:call("Network.enable", {})
  self:call("Network.setCookies", { cookies = cookies or {} })
end

local BY_TYPE = {
  image = { "*.png", "*.jpg", "*.jpeg", "*.gif", "*.webp", "*.avif", "*.svg", "*.ico" },
  font = { "*.woff", "*.woff2", "*.ttf", "*.otf", "*.eot" },
  media = { "*.mp4", "*.webm", "*.mp3", "*.wav", "*.ogg", "*.avi", "*.mov" },
  stylesheet = { "*.css" },
  script = { "*.js" },
}

-- Block requests by type ("image", "font", "media", "stylesheet", "script"),
-- glob ("*.css") or URL pattern. Returns the resolved pattern list.
function Page:block_resources(types_or_patterns)
  self:call("Network.enable", {})
  local patterns = {}
  for _, item in ipairs(types_or_patterns or {}) do
    if item:sub(1, 1) == "*" or item:find("://", 1, true) then
      patterns[#patterns + 1] = item
    elseif BY_TYPE[item] then
      for _, p in ipairs(BY_TYPE[item]) do patterns[#patterns + 1] = p end
    else
      patterns[#patterns + 1] = item
    end
  end
  if #patterns > 0 then self:call("Network.setBlockedURLs", { urls = patterns }) end
  return patterns
end
