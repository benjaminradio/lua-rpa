//! A page (tab): navigation, evaluation, and Playwright-style auto-waiting
//! actions built on Playwright's own injected script.
//!
//! The hard-won part of Playwright lives page-side (selector engines,
//! visibility/stability/enabled checks, hit-target detection) and is vendored
//! verbatim in `assets/injected.js`. This file is the orchestration that
//! Playwright keeps in `server/dom.ts` and `server/frames.ts`: resolve, check,
//! scroll, compute a click point, verify the hit target, dispatch input, and
//! retry with backoff until the deadline.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::browser::{Shared, CALL_TIMEOUT};
use crate::cdp::Event;
use crate::error::{Error, Kind, Result};

const INJECTED: &str = include_str!("../assets/injected.js");
const WORLD: &str = "rpa_utility";
/// Playwright's retry schedule (ms); the last entry repeats.
const BACKOFF_MS: [u64; 5] = [0, 20, 100, 100, 500];
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

fn quote(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into())
}

/// Condense a CDP exception into the first line of its message.
fn js_error(details: &Value) -> Error {
    let ex = &details["exception"];
    let raw = ex["description"]
        .as_str()
        .or_else(|| ex["value"].as_str())
        .or_else(|| details["text"].as_str())
        .unwrap_or("JavaScript error");
    let mut lines = Vec::new();
    for l in raw.lines() {
        if l.trim_start().starts_with("at ") {
            break;
        }
        lines.push(l);
    }
    let msg = lines.join("\n");
    let msg = msg.strip_prefix("Error: ").unwrap_or(&msg).to_string();
    Error::new(Kind::Js, msg)
}

pub enum Step<T> {
    Done(T),
    Retry(String),
}

/// Raw events kept for `wait_event`.
const MAX_USER_EVENTS: usize = 1000;

#[derive(Default)]
struct State {
    /// Recent raw CDP events (for `wait_event`), oldest first, with a sequence number.
    events: VecDeque<(u64, Event)>,
    event_seq: u64,
    /// Execution context of our isolated world in the main frame (injected script lives here).
    ctx: Option<i64>,
    /// Lifecycle events seen per loader id (main frame only).
    lifecycle: HashMap<String, HashSet<String>>,
    timeout: Option<Duration>,
    /// Navigations requested by the page (e.g. a clicked link) / committed so far.
    nav_requested: u64,
    nav_committed: u64,
}

pub struct Page {
    browser: Shared,
    session: String,
    target_id: String,
    main_frame: String,
    st: RefCell<State>,
}

pub struct ClickOpts {
    pub button: String,
    pub count: u32,
    pub hover_only: bool,
}

impl Default for ClickOpts {
    fn default() -> Self {
        ClickOpts {
            button: "left".into(),
            count: 1,
            hover_only: false,
        }
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        if let Ok(mut b) = self.browser.try_borrow_mut() {
            let _ = b.call(
                "Target.detachFromTarget",
                json!({ "sessionId": self.session }),
            );
        }
    }
}

impl Page {
    pub fn attach(browser: Shared, target_id: &str) -> Result<Rc<Page>> {
        let r = browser.borrow_mut().call(
            "Target.attachToTarget",
            json!({ "targetId": target_id, "flatten": true }),
        )?;
        let session = r["sessionId"]
            .as_str()
            .ok_or_else(|| Error::other("attachToTarget returned no sessionId"))?
            .to_string();
        let call = |m: &str, p: Value| {
            browser
                .borrow_mut()
                .conn
                .call(Some(&session), m, p, CALL_TIMEOUT)
        };
        call("Page.enable", json!({}))?;
        call("Runtime.enable", json!({}))?;
        call("Page.setLifecycleEventsEnabled", json!({ "enabled": true }))?;
        // Background tabs otherwise throttle requestAnimationFrame, which the
        // stability check depends on (Playwright does the same).
        let _ = call(
            "Emulation.setFocusEmulationEnabled",
            json!({ "enabled": true }),
        );
        let tree = call("Page.getFrameTree", json!({}))?;
        let main_frame = tree["frameTree"]["frame"]["id"]
            .as_str()
            .ok_or_else(|| Error::other("no main frame"))?
            .to_string();
        Ok(Rc::new(Page {
            browser: browser.clone(),
            session,
            target_id: target_id.to_string(),
            main_frame,
            st: RefCell::new(State::default()),
        }))
    }

    pub fn default_timeout(&self) -> Duration {
        self.st.borrow().timeout.unwrap_or(DEFAULT_TIMEOUT)
    }
    pub fn set_default_timeout(&self, d: Duration) {
        self.st.borrow_mut().timeout = Some(d);
    }

    // ---- raw CDP (spyweb-style escape hatch) ---------------------------

    /// Send any CDP command on this page's session.
    pub fn raw_call(&self, method: &str, params: Value, timeout: Duration) -> Result<Value> {
        self.call_t(method, params, timeout)
    }

    /// Cooperative sleep (events keep flowing).
    pub fn sleep(&self, d: Duration) -> Result<()> {
        self.pump(d)
    }

    pub fn clear_events(&self, name: Option<&str>) {
        self.sync();
        let mut st = self.st.borrow_mut();
        match name {
            Some(n) => st.events.retain(|(_, e)| e.method != n),
            None => st.events.clear(),
        }
    }

    /// Wait for the next buffered-or-future event called `name` for which
    /// `accept(params)` holds. Only the returned event is consumed.
    pub fn wait_event(
        &self,
        name: &str,
        timeout: Duration,
        accept: &mut dyn FnMut(&Value) -> Result<bool>,
    ) -> Result<Event> {
        let deadline = Instant::now() + timeout;
        let mut seen = 0u64;
        loop {
            self.sync();
            let cands: Vec<(u64, Event)> = self
                .st
                .borrow()
                .events
                .iter()
                .filter(|(seq, e)| *seq > seen && e.method == name)
                .cloned()
                .collect();
            if let Some((last, _)) = cands.last() {
                seen = *last;
            }
            // Everything up to the newest event we have looked at is either
            // rejected or taken; later events are examined on the next pass.
            for (seq, ev) in cands {
                if accept(&ev.params)? {
                    self.st.borrow_mut().events.retain(|(s, _)| *s != seq);
                    return Ok(ev);
                }
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(Error::timeout(format!(
                    "Timeout {}ms exceeded waiting for event {name}",
                    timeout.as_millis()
                )));
            }
            self.pump(left.min(Duration::from_millis(20)))?;
        }
    }

    // ---- plumbing -------------------------------------------------------

    fn call_t(&self, method: &str, params: Value, timeout: Duration) -> Result<Value> {
        self.browser.borrow_mut().conn.call(
            Some(&self.session),
            method,
            params,
            timeout.max(Duration::from_millis(50)),
        )
    }
    fn call(&self, method: &str, params: Value) -> Result<Value> {
        self.call_t(method, params, CALL_TIMEOUT)
    }

    /// Cooperative sleep that keeps the event stream flowing.
    fn pump(&self, d: Duration) -> Result<()> {
        self.browser.borrow_mut().conn.pump(d)?;
        self.sync();
        Ok(())
    }

    /// Fold queued CDP events into page state.
    fn sync(&self) {
        let events = self.browser.borrow_mut().conn.drain(&self.session);
        let mut st = self.st.borrow_mut();
        for ev in events {
            st.event_seq += 1;
            let seq = st.event_seq;
            if st.events.len() >= MAX_USER_EVENTS {
                st.events.pop_front();
            }
            st.events.push_back((seq, ev.clone()));
            match ev.method.as_str() {
                "Page.lifecycleEvent" if ev.params["frameId"] == self.main_frame.as_str() => {
                    let loader = ev.params["loaderId"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string();
                    let name = ev.params["name"].as_str().unwrap_or_default().to_string();
                    st.lifecycle.entry(loader).or_default().insert(name);
                }
                "Runtime.executionContextDestroyed" => {
                    if ev.params["executionContextId"].as_i64() == st.ctx {
                        st.ctx = None;
                    }
                }
                "Runtime.executionContextsCleared" => st.ctx = None,
                "Page.frameRequestedNavigation" | "Page.frameStartedNavigating"
                    if ev.params["frameId"] == self.main_frame.as_str() =>
                {
                    st.nav_requested += 1;
                }
                "Page.frameNavigated" if ev.params["frame"]["id"] == self.main_frame.as_str() => {
                    st.nav_committed += 1;
                }
                "Page.navigatedWithinDocument"
                    if ev.params["frameId"] == self.main_frame.as_str() =>
                {
                    st.nav_committed += 1;
                }
                _ => {}
            }
        }
        if st.lifecycle.len() > 64 {
            st.lifecycle.clear(); // old loaders are irrelevant; keep memory bounded
        }
    }

    fn evaluate_raw(
        &self,
        ctx: Option<i64>,
        expr: &str,
        by_value: bool,
        await_promise: bool,
        timeout: Duration,
    ) -> Result<Value> {
        let mut p = json!({
            "expression": expr,
            "returnByValue": by_value,
            "awaitPromise": await_promise,
        });
        if let Some(c) = ctx {
            p["contextId"] = json!(c);
        }
        let r = self.call_t("Runtime.evaluate", p, timeout)?;
        if let Some(d) = r.get("exceptionDetails") {
            return Err(js_error(d));
        }
        Ok(r["result"].clone())
    }

    /// The isolated-world context holding Playwright's InjectedScript.
    fn utility_ctx(&self) -> Result<i64> {
        self.sync();
        if let Some(c) = self.st.borrow().ctx {
            return Ok(c);
        }
        let r = self.call(
            "Page.createIsolatedWorld",
            json!({ "frameId": self.main_frame, "worldName": WORLD, "grantUniveralAccess": true }),
        )?;
        let id = r["executionContextId"]
            .as_i64()
            .ok_or_else(|| Error::other("createIsolatedWorld returned no context"))?;
        let opts = json!({
            "isUnderTest": false, "sdkLanguage": "javascript", "frameSeq": 0,
            "testIdAttributeName": "data-testid", "stableRafCount": 1,
            "browserName": "chromium", "shouldPrependErrorPrefix": false,
            "isUtilityWorld": true, "customEngines": []
        });
        let expr = format!(
            "globalThis.__rpa = (() => {{ const module = {{}};\n{INJECTED}\n; return new (module.exports.InjectedScript())(globalThis, {opts}); }})(); true"
        );
        self.evaluate_raw(Some(id), &expr, true, false, CALL_TIMEOUT)?;
        self.st.borrow_mut().ctx = Some(id);
        Ok(id)
    }

    /// Run `f` with a live utility context, re-creating it if a navigation
    /// destroyed it underneath us.
    fn with_ctx<T>(&self, mut f: impl FnMut(i64) -> Result<T>) -> Result<T> {
        let mut last = Error::other("execution context unavailable");
        for _ in 0..3 {
            let ctx = self.utility_ctx()?;
            match f(ctx) {
                Err(e) if e.is_context_lost() => {
                    self.st.borrow_mut().ctx = None;
                    last = e;
                }
                r => return r,
            }
        }
        Err(last)
    }

    /// Retry `step` with Playwright's backoff until it is done or `timeout` passes.
    pub fn retry<T>(
        &self,
        timeout: Duration,
        what: &str,
        mut step: impl FnMut(Duration) -> Result<Step<T>>,
    ) -> Result<T> {
        let deadline = Instant::now() + timeout;
        let mut attempt = 0usize;
        let mut log: Vec<String> = Vec::new();
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let outcome = match step(left) {
                Ok(s) => s,
                // Stale nodes, destroyed contexts, detached frames: transient.
                Err(e) if e.kind == Kind::Protocol => Step::Retry(e.msg),
                Err(e) => return Err(e),
            };
            match outcome {
                Step::Done(v) => return Ok(v),
                Step::Retry(reason) => {
                    if log.last() != Some(&reason) {
                        log.push(reason);
                    }
                }
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                let detail: String = log.iter().map(|l| format!("\n  - {l}")).collect();
                return Err(Error::timeout(format!(
                    "Timeout {}ms exceeded while {what}.{detail}",
                    timeout.as_millis()
                )));
            }
            let delay = Duration::from_millis(BACKOFF_MS[attempt.min(BACKOFF_MS.len() - 1)]);
            attempt += 1;
            self.pump(delay.min(left))?;
        }
    }

    // ---- element plumbing ----------------------------------------------

    /// Resolve a Playwright selector to an element handle (RemoteObject id).
    fn resolve(&self, selector: &str, strict: bool) -> Result<Option<String>> {
        self.with_ctx(|ctx| {
            let expr = format!(
                "(() => {{ const i = globalThis.__rpa; return i.querySelector(i.parseSelector({}), document, {strict}); }})()",
                quote(selector)
            );
            let r = self.evaluate_raw(Some(ctx), &expr, false, false, CALL_TIMEOUT)?;
            Ok(r["objectId"].as_str().map(String::from))
        })
    }

    fn release(&self, object_id: &str) {
        let _ = self.call("Runtime.releaseObject", json!({ "objectId": object_id }));
    }

    /// Call `decl` with `this` = the element; returns the by-value result.
    fn call_on(
        &self,
        object_id: &str,
        decl: &str,
        args: &[Value],
        await_promise: bool,
        timeout: Duration,
    ) -> Result<Value> {
        let arguments: Vec<Value> = args.iter().map(|a| json!({ "value": a })).collect();
        let r = self.call_t(
            "Runtime.callFunctionOn",
            json!({
                "objectId": object_id, "functionDeclaration": decl, "arguments": arguments,
                "returnByValue": true, "awaitPromise": await_promise
            }),
            timeout,
        )?;
        if let Some(d) = r.get("exceptionDetails") {
            return Err(js_error(d));
        }
        Ok(r["result"]["value"].clone())
    }

    /// `Some(reason)` if the element is not (yet) in all `states`.
    fn missing_state(&self, obj: &str, states: &[&str], left: Duration) -> Result<Option<String>> {
        if states.is_empty() {
            return Ok(None);
        }
        let r = self.call_on(
            obj,
            "async function(s) { return await globalThis.__rpa.checkElementStates(this, s, true); }",
            &[json!(states)],
            true,
            left,
        )?;
        Ok(match &r {
            Value::String(s) if s == "error:notconnected" => {
                Some("element is not attached to the DOM".into())
            }
            Value::Object(o) => Some(format!(
                "element is not {}",
                o["missingState"].as_str().unwrap_or("ready")
            )),
            _ => None,
        })
    }

    /// Wait for `selector` to resolve and satisfy `states`, then run `act` on it.
    fn with_element<T>(
        &self,
        selector: &str,
        timeout: Duration,
        what: &str,
        states: &[&str],
        mut act: impl FnMut(&str, Duration) -> Result<Step<T>>,
    ) -> Result<T> {
        self.retry(timeout, &format!("{what} {selector}"), |left| {
            let Some(obj) = self.resolve(selector, true)? else {
                return Ok(Step::Retry(format!("waiting for {selector}")));
            };
            let out = (|| {
                if let Some(reason) = self.missing_state(&obj, states, left)? {
                    return Ok(Step::Retry(reason));
                }
                act(&obj, left)
            })();
            self.release(&obj);
            out
        })
    }

    /// A point in the element's first non-degenerate quad, in viewport CSS pixels.
    fn clickable_point(&self, obj: &str) -> Result<Option<(f64, f64)>> {
        let quads = self.call("DOM.getContentQuads", json!({ "objectId": obj }))?;
        let m = self.call("Page.getLayoutMetrics", json!({}))?;
        let vw = m["cssLayoutViewport"]["clientWidth"]
            .as_f64()
            .unwrap_or(0.0);
        let vh = m["cssLayoutViewport"]["clientHeight"]
            .as_f64()
            .unwrap_or(0.0);
        for q in quads["quads"].as_array().cloned().unwrap_or_default() {
            let n: Vec<f64> = q
                .as_array()
                .map(|a| a.iter().filter_map(Value::as_f64).collect())
                .unwrap_or_default();
            if n.len() != 8 {
                continue;
            }
            let pts: Vec<(f64, f64)> = n
                .chunks(2)
                .map(|c| (c[0].clamp(0.0, vw), c[1].clamp(0.0, vh)))
                .collect();
            let mut area = 0.0;
            for i in 0..4 {
                let (a, b) = (pts[i], pts[(i + 1) % 4]);
                area += a.0 * b.1 - b.0 * a.1;
            }
            if (area / 2.0).abs() > 0.99 {
                let (sx, sy) = pts.iter().fold((0.0, 0.0), |s, p| (s.0 + p.0, s.1 + p.1));
                return Ok(Some((sx / 4.0, sy / 4.0)));
            }
        }
        Ok(None)
    }

    fn nav_marks(&self) -> (u64, u64) {
        self.sync();
        let st = self.st.borrow();
        (st.nav_requested, st.nav_committed)
    }

    /// If an action started a navigation, wait (briefly) for it to commit, as
    /// Playwright does for actions that trigger navigations.
    fn settle_navigation(&self, since: (u64, u64), limit: Duration) -> Result<()> {
        let deadline = Instant::now() + limit.min(Duration::from_secs(5));
        loop {
            let (req, com) = self.nav_marks();
            if req <= since.0 || com > since.1 {
                return Ok(());
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(());
            }
            self.pump(left.min(Duration::from_millis(10)))?;
        }
    }

    // ---- public actions --------------------------------------------------

    pub fn goto(&self, url: &str, wait_until: &str, timeout: Duration) -> Result<()> {
        let want = match wait_until {
            "load" => "load",
            "domcontentloaded" => "DOMContentLoaded",
            "networkidle" => "networkIdle",
            "commit" => "",
            other => {
                return Err(Error::other(format!(
                    "unknown wait_until '{other}' (load, domcontentloaded, networkidle, commit)"
                )))
            }
        };
        let res = self.call_t(
            "Page.navigate",
            json!({ "url": url, "frameId": self.main_frame }),
            timeout,
        )?;
        if let Some(e) = res["errorText"].as_str() {
            return Err(Error::other(format!("navigation to {url} failed: {e}")));
        }
        let Some(loader) = res["loaderId"].as_str() else {
            return Ok(()); // same-document navigation: nothing to wait for
        };
        if want.is_empty() {
            return Ok(());
        }
        let deadline = Instant::now() + timeout;
        loop {
            self.sync();
            if self
                .st
                .borrow()
                .lifecycle
                .get(loader)
                .is_some_and(|s| s.contains(want))
            {
                return Ok(());
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(Error::timeout(format!(
                    "Timeout {}ms exceeded while navigating to {url}, waiting until \"{wait_until}\"",
                    timeout.as_millis()
                )));
            }
            self.pump(left.min(Duration::from_millis(20)))?;
        }
    }

    /// Evaluate JS in the page's main world and return the JSON-serialisable result.
    pub fn evaluate(&self, expr: &str) -> Result<Value> {
        let r = self.evaluate_raw(None, expr, true, true, self.default_timeout())?;
        if let Some(u) = r["unserializableValue"].as_str() {
            return Ok(json!(u));
        }
        Ok(r["value"].clone())
    }

    pub fn click(&self, selector: &str, timeout: Duration, o: &ClickOpts) -> Result<()> {
        let what = if o.hover_only { "hovering" } else { "clicking" };
        self.with_element(selector, timeout, what, &["visible", "enabled", "stable"], |obj, left| {
            // Stale/invalid-layout errors here are Protocol errors => retried.
            self.call("DOM.scrollIntoViewIfNeeded", json!({ "objectId": obj }))?;
            let Some((x, y)) = self.clickable_point(obj)? else {
                return Ok(Step::Retry("element has no clickable area in the viewport".into()));
            };
            // Ensure the element is what's under the pointer, and keep it
            // that way for the duration of the click (blocks events that
            // would hit something else if the page shifts underneath us).
            let setup = self.call_on(
                obj,
                "function(x, y) { const i = globalThis.__rpa; const r = i.setupHitTargetInterceptor(this, 'mouse', { x, y }, false); if (typeof r === 'string') return r; globalThis.__rpa_hit = r; return 'ok'; }",
                &[json!(x), json!(y)],
                false,
                left,
            )?;
            match setup.as_str() {
                Some("ok") => {}
                Some("error:notconnected") => return Ok(Step::Retry("element is not attached to the DOM".into())),
                Some(desc) => return Ok(Step::Retry(format!("{desc} intercepts pointer events"))),
                None => return Ok(Step::Retry("hit target check failed".into())),
            }
            let marks = self.nav_marks();
            let mouse = |t: &str, button: &str, buttons: u32, count: u32| {
                self.call(
                    "Input.dispatchMouseEvent",
                    json!({ "type": t, "x": x, "y": y, "button": button, "buttons": buttons, "clickCount": count }),
                )
            };
            let sent = (|| -> Result<()> {
                mouse("mouseMoved", "none", 0, 0)?;
                if !o.hover_only {
                    let bit = match o.button.as_str() { "right" => 2, "middle" => 4, _ => 1 };
                    for n in 1..=o.count {
                        mouse("mousePressed", &o.button, bit, n)?;
                        mouse("mouseReleased", &o.button, 0, n)?;
                    }
                }
                Ok(())
            })();
            let stop = self.call_on(
                obj,
                "function() { const h = globalThis.__rpa_hit; globalThis.__rpa_hit = undefined; return h ? h.stop() : 'done'; }",
                &[],
                false,
                left,
            );
            sent?;
            match stop {
                Ok(Value::Object(o)) => Ok(Step::Retry(format!(
                    "{} intercepted pointer events",
                    o["hitTargetDescription"].as_str().unwrap_or("another element")
                ))),
                // "done", or the call failed because the click navigated away
                // and destroyed the context: the click landed (Playwright
                // treats a failed stop() the same way).
                _ => {
                    self.settle_navigation(marks, left)?;
                    Ok(Step::Done(()))
                }
            }
        })
    }

    pub fn fill(&self, selector: &str, text: &str, timeout: Duration) -> Result<()> {
        self.with_element(
            selector,
            timeout,
            "filling",
            &["visible", "enabled", "editable"],
            |obj, left| {
                let r = self.call_on(
                    obj,
                    "function(v) { return globalThis.__rpa.fill(this, v); }",
                    &[json!(text)],
                    false,
                    left,
                )?;
                match r.as_str() {
                    Some("done") => Ok(Step::Done(())),
                    Some("needsinput") => {
                        if text.is_empty() {
                            self.press_key("Delete")?;
                        } else {
                            self.call("Input.insertText", json!({ "text": text }))?;
                        }
                        Ok(Step::Done(()))
                    }
                    _ => Ok(Step::Retry("element is not attached to the DOM".into())),
                }
            },
        )
    }

    pub fn focus(&self, selector: &str, timeout: Duration) -> Result<()> {
        self.with_element(selector, timeout, "focusing", &[], |obj, left| {
            let r = self.call_on(
                obj,
                "function() { return globalThis.__rpa.focusNode(this, true); }",
                &[],
                false,
                left,
            )?;
            Ok(if r == "done" {
                Step::Done(())
            } else {
                Step::Retry("element is not attached to the DOM".into())
            })
        })
    }

    /// Read something off an element once it is attached.
    pub fn read(
        &self,
        selector: &str,
        decl: &str,
        args: &[Value],
        timeout: Duration,
    ) -> Result<Value> {
        self.with_element(selector, timeout, "reading", &[], |obj, left| {
            Ok(Step::Done(self.call_on(obj, decl, args, false, left)?))
        })
    }

    pub fn count(&self, selector: &str) -> Result<i64> {
        self.with_ctx(|ctx| {
            let expr = format!(
                "(() => {{ const i = globalThis.__rpa; return i.querySelectorAll(i.parseSelector({}), document).length; }})()",
                quote(selector)
            );
            let r = self.evaluate_raw(Some(ctx), &expr, true, false, CALL_TIMEOUT)?;
            Ok(r["value"].as_i64().unwrap_or(0))
        })
    }

    pub fn is_visible(&self, selector: &str) -> Result<bool> {
        let Some(obj) = self.resolve(selector, true)? else {
            return Ok(false);
        };
        let r = self.call_on(
            &obj,
            "function() { return globalThis.__rpa.elementState(this, 'visible', true).matches; }",
            &[],
            false,
            CALL_TIMEOUT,
        );
        self.release(&obj);
        Ok(r? == true)
    }

    /// state: attached | detached | visible | hidden
    pub fn wait_for(&self, selector: &str, state: &str, timeout: Duration) -> Result<()> {
        if !matches!(state, "attached" | "detached" | "visible" | "hidden") {
            return Err(Error::other(format!(
                "unknown state '{state}' (attached, detached, visible, hidden)"
            )));
        }
        self.retry(timeout, &format!("waiting for {selector} to be {state}"), |_| {
            let obj = self.resolve(selector, true)?;
            let ok = match (state, &obj) {
                ("attached", Some(_)) | ("detached", None) | ("hidden", None) => true,
                ("visible", Some(o)) | ("hidden", Some(o)) => {
                    let vis = self.call_on(o, "function() { return globalThis.__rpa.elementState(this, 'visible', true).matches; }", &[], false, CALL_TIMEOUT)? == true;
                    vis == (state == "visible")
                }
                _ => false,
            };
            if let Some(o) = &obj {
                self.release(o);
            }
            Ok(if ok { Step::Done(()) } else { Step::Retry(format!("{selector} is not {state} yet")) })
        })
    }

    pub fn press_key(&self, key: &str) -> Result<()> {
        // (key, code, windowsVirtualKeyCode, text)
        let (k, code, vk, text): (String, String, i64, Option<String>) = match key {
            "Enter" => ("Enter".into(), "Enter".into(), 13, Some("\r".into())),
            "Tab" => ("Tab".into(), "Tab".into(), 9, None),
            "Escape" => ("Escape".into(), "Escape".into(), 27, None),
            "Backspace" => ("Backspace".into(), "Backspace".into(), 8, None),
            "Delete" => ("Delete".into(), "Delete".into(), 46, None),
            "ArrowLeft" => ("ArrowLeft".into(), "ArrowLeft".into(), 37, None),
            "ArrowUp" => ("ArrowUp".into(), "ArrowUp".into(), 38, None),
            "ArrowRight" => ("ArrowRight".into(), "ArrowRight".into(), 39, None),
            "ArrowDown" => ("ArrowDown".into(), "ArrowDown".into(), 40, None),
            "Home" => ("Home".into(), "Home".into(), 36, None),
            "End" => ("End".into(), "End".into(), 35, None),
            s if s.chars().count() == 1 => {
                let c = s.chars().next().unwrap();
                let code = if c.is_ascii_alphabetic() {
                    format!("Key{}", c.to_ascii_uppercase())
                } else if c.is_ascii_digit() {
                    format!("Digit{c}")
                } else if c == ' ' {
                    "Space".into()
                } else {
                    String::new()
                };
                (
                    s.to_string(),
                    code,
                    c.to_ascii_uppercase() as i64,
                    Some(s.to_string()),
                )
            }
            other => return Err(Error::other(format!("unsupported key '{other}'"))),
        };
        let mut down = json!({
            "type": if text.is_some() { "keyDown" } else { "rawKeyDown" },
            "key": k, "code": code, "windowsVirtualKeyCode": vk, "nativeVirtualKeyCode": vk,
        });
        if let Some(t) = &text {
            down["text"] = json!(t);
            down["unmodifiedText"] = json!(t);
        }
        self.call("Input.dispatchKeyEvent", down)?;
        self.call(
            "Input.dispatchKeyEvent",
            json!({ "type": "keyUp", "key": k, "code": code, "windowsVirtualKeyCode": vk, "nativeVirtualKeyCode": vk }),
        )?;
        Ok(())
    }

    pub fn screenshot(
        &self,
        format: &str,
        quality: Option<i64>,
        full_page: bool,
        timeout: Duration,
    ) -> Result<Vec<u8>> {
        use base64::Engine;
        let mut p = json!({ "format": format });
        if let (Some(q), "jpeg") = (quality, format) {
            p["quality"] = json!(q);
        }
        // Retried: right after a navigation the browser can briefly answer
        // "Not attached to an active page" while it swaps the render frame.
        let r = self.retry(timeout, "taking screenshot", |left| {
            let mut p = p.clone();
            if full_page {
                let m = self.call_t("Page.getLayoutMetrics", json!({}), left)?;
                let (w, h) = (
                    m["cssContentSize"]["width"].as_f64().unwrap_or(0.0),
                    m["cssContentSize"]["height"].as_f64().unwrap_or(0.0),
                );
                p["captureBeyondViewport"] = json!(true);
                p["clip"] = json!({ "x": 0, "y": 0, "width": w, "height": h, "scale": 1 });
            }
            Ok(Step::Done(self.call_t(
                "Page.captureScreenshot",
                p,
                left,
            )?))
        })?;
        base64::engine::general_purpose::STANDARD
            .decode(r["data"].as_str().unwrap_or_default())
            .map_err(|e| Error::other(format!("bad screenshot data: {e}")))
    }

    pub fn close(&self) -> Result<()> {
        self.browser
            .borrow_mut()
            .call("Target.closeTarget", json!({ "targetId": self.target_id }))
            .map(|_| ())
    }
}
