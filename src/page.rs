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

#[derive(Clone)]
struct FrameInfo {
    parent: Option<String>,
    /// The CDP session that serves this frame (the page's, or an OOPIF's).
    session: String,
}

/// (main-viewport point, frame-local point)
type ClickPoints = ((f64, f64), (f64, f64));

/// An element in some frame. Object ids are only valid on the session that made them.
#[derive(Clone)]
pub struct Handle {
    obj: String,
    session: String,
    frame: String,
}

/// Selector part that Playwright uses to step into the iframe the previous part matched.
const ENTER_FRAME: &str = "internal:control=enter-frame";

/// Split `a >> internal:control=enter-frame >> b` into `["a", "b"]`.
fn frame_segments(selector: &str) -> Vec<String> {
    selector
        .split(ENTER_FRAME)
        .map(|part| {
            let t = part.trim();
            let t = t.strip_suffix(">>").unwrap_or(t).trim();
            let t = t.strip_prefix(">>").unwrap_or(t).trim();
            t.to_string()
        })
        .collect()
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
    /// Utility-world execution context per frame id: (owning session, context id).
    /// The injected script lives there.
    ctxs: HashMap<String, (String, i64)>,
    /// Every frame we know of, main frame included.
    frames: HashMap<String, FrameInfo>,
    /// Sessions of out-of-process iframes (cross-site iframes get their own target).
    child_sessions: HashMap<String, String>, // session id -> root frame id
    /// Lifecycle events seen per loader id (main frame only).
    lifecycle: HashMap<String, HashSet<String>>,
    /// Loader id of the main frame's current document (its lifecycle events say how far it got).
    cur_loader: Option<String>,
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
        let page = Rc::new(Page {
            browser: browser.clone(),
            session: session.clone(),
            target_id: target_id.to_string(),
            main_frame,
            st: RefCell::new(State::default()),
        });
        page.register_tree(&session, &tree["frameTree"], None);
        // Cross-site iframes live in their own process and arrive as child targets.
        let _ = call(
            "Target.setAutoAttach",
            json!({ "autoAttach": true, "waitForDebuggerOnStart": false, "flatten": true }),
        );
        Ok(page)
    }

    pub fn default_timeout(&self) -> Duration {
        self.st.borrow().timeout.unwrap_or(DEFAULT_TIMEOUT)
    }
    pub fn set_default_timeout(&self, d: Duration) {
        self.st.borrow_mut().timeout = Some(d);
    }

    // ---- load state --------------------------------------------------------

    /// Wait until the main frame's current document reached `state`
    /// ("load", "domcontentloaded" or "networkidle"); returns at once if it already has.
    pub fn wait_load_state(&self, state: &str, timeout: Duration) -> Result<()> {
        let want = match state {
            "load" => "load",
            "domcontentloaded" => "DOMContentLoaded",
            "networkidle" => "networkIdle",
            other => {
                return Err(Error::other(format!(
                    "unknown load state '{other}' (load, domcontentloaded, networkidle)"
                )))
            }
        };
        let deadline = Instant::now() + timeout;
        loop {
            self.sync();
            let (reached, known) = {
                let st = self.st.borrow();
                match st.cur_loader.as_ref().and_then(|l| st.lifecycle.get(l)) {
                    Some(ev) => (ev.contains(want), true),
                    None => (false, false),
                }
            };
            if reached {
                return Ok(());
            }
            // No lifecycle record for this document (e.g. we attached after it
            // finished): fall back to what the page itself says.
            if !known && want != "networkIdle" {
                let rs = self.evaluate_raw(
                    None,
                    "document.readyState",
                    true,
                    false,
                    Duration::from_secs(2),
                );
                if let Ok(r) = rs {
                    let rs = r["value"].as_str().unwrap_or_default();
                    if rs == "complete" || (want == "DOMContentLoaded" && rs == "interactive") {
                        return Ok(());
                    }
                }
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(Error::timeout(format!(
                    "Timeout {}ms exceeded while waiting for load state \"{state}\"",
                    timeout.as_millis()
                )));
            }
            self.pump(left.min(Duration::from_millis(20)))?;
        }
    }

    // ---- popups ------------------------------------------------------------

    /// Start watching for new tabs; returns a marker for `await_popup`.
    pub fn popup_mark(&self) -> Result<u64> {
        let mut b = self.browser.borrow_mut();
        b.enable_target_events()?;
        b.process_events();
        Ok(b.targets.seq)
    }

    /// Wait for a tab opened by this page after `mark`, attach to it, and wait
    /// for its first real navigation to commit (a popup starts as about:blank).
    pub fn await_popup(&self, mark: u64, timeout: Duration) -> Result<Rc<Page>> {
        let deadline = Instant::now() + timeout;
        let rec = loop {
            self.sync();
            let found = self
                .browser
                .borrow()
                .targets
                .created
                .iter()
                .find(|t| t.seq > mark && t.opener_id == self.target_id)
                .cloned();
            if let Some(t) = found {
                break t;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(Error::timeout(format!(
                    "Timeout {}ms exceeded while waiting for a popup",
                    timeout.as_millis()
                )));
            }
            self.pump(left.min(Duration::from_millis(20)))?;
        };
        let popup = crate::browser::page_for_target(&self.browser, &rec.target_id)?;
        let blank = |u: &str| u.is_empty() || u == "about:blank";
        if !blank(&rec.url) {
            // Opened with a URL: its document starts as the initial about:blank.
            loop {
                let url = popup
                    .call("Page.getFrameTree", json!({}))
                    .ok()
                    .and_then(|t| t["frameTree"]["frame"]["url"].as_str().map(String::from))
                    .unwrap_or_default();
                if !blank(&url) || Instant::now() >= deadline {
                    break;
                }
                popup.pump(Duration::from_millis(20))?;
            }
        }
        popup.sync();
        Ok(popup)
    }

    // ---- downloads ---------------------------------------------------------

    pub fn browser(&self) -> Shared {
        self.browser.clone()
    }

    /// Start recording downloads for this page's browser context; returns a
    /// marker to pass to `await_download`.
    pub fn download_mark(&self) -> Result<u64> {
        let info = self.browser.borrow_mut().call(
            "Target.getTargetInfo",
            json!({ "targetId": self.target_id }),
        )?;
        let ctx = info["targetInfo"]["browserContextId"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        let mut b = self.browser.borrow_mut();
        b.enable_downloads(&ctx)?;
        b.process_events();
        Ok(b.downloads.seq)
    }

    /// Wait for a download that began after `mark`. With `any_page` false it
    /// must come from one of this page's frames.
    pub fn await_download(
        &self,
        mark: u64,
        timeout: Duration,
        any_page: bool,
    ) -> Result<crate::browser::DownloadRec> {
        let deadline = Instant::now() + timeout;
        loop {
            self.sync();
            let found = {
                let b = self.browser.borrow();
                let st = self.st.borrow();
                b.downloads
                    .recs
                    .iter()
                    .find(|r| r.seq > mark && (any_page || st.frames.contains_key(&r.frame_id)))
                    .cloned()
            };
            if let Some(r) = found {
                return Ok(r);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(Error::timeout(format!(
                    "Timeout {}ms exceeded while waiting for a download to start",
                    timeout.as_millis()
                )));
            }
            self.pump(left.min(Duration::from_millis(20)))?;
        }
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

    /// Record frames from a `Page.getFrameTree` result.
    fn register_tree(&self, session: &str, node: &Value, parent: Option<&str>) {
        let Some(id) = node["frame"]["id"].as_str() else {
            return;
        };
        {
            let mut st = self.st.borrow_mut();
            let e = st
                .frames
                .entry(id.to_string())
                .or_insert_with(|| FrameInfo {
                    parent: parent.map(String::from),
                    session: session.to_string(),
                });
            if e.parent.is_none() {
                e.parent = parent.map(String::from);
            }
        }
        for c in node["childFrames"].as_array().into_iter().flatten() {
            self.register_tree(session, c, Some(id));
        }
    }

    /// Start driving an out-of-process iframe's session.
    fn setup_child(&self, session: &str, target_id: &str) {
        let call = |m: &str, p: Value| {
            self.browser
                .borrow_mut()
                .conn
                .call(Some(session), m, p, CALL_TIMEOUT)
        };
        for (m, p) in [
            ("Page.enable", json!({})),
            ("Runtime.enable", json!({})),
            ("Page.setLifecycleEventsEnabled", json!({ "enabled": true })),
            (
                "Emulation.setFocusEmulationEnabled",
                json!({ "enabled": true }),
            ),
            (
                "Target.setAutoAttach",
                json!({ "autoAttach": true, "waitForDebuggerOnStart": false, "flatten": true }),
            ),
        ] {
            let _ = call(m, p);
        }
        if let Ok(tree) = call("Page.getFrameTree", json!({})) {
            // The child's root frame id is its target id; its parent is whatever
            // the embedding page already told us.
            let parent = self
                .st
                .borrow()
                .frames
                .get(target_id)
                .and_then(|f| f.parent.clone());
            self.register_tree(session, &tree["frameTree"], parent.as_deref());
            if let Some(f) = self.st.borrow_mut().frames.get_mut(target_id) {
                f.session = session.to_string();
            }
        }
    }

    /// Fold queued CDP events into page state.
    fn sync(&self) {
        self.browser.borrow_mut().process_events();
        let mut attach: Vec<(String, String)> = Vec::new();
        let mut detach: Vec<String> = Vec::new();
        let mut sessions = vec![self.session.clone()];
        sessions.extend(self.st.borrow().child_sessions.keys().cloned());
        for sess in sessions {
            let events = self.browser.borrow_mut().conn.drain(&sess);
            let is_page = sess == self.session;
            let mut st = self.st.borrow_mut();
            for ev in events {
                if is_page {
                    st.event_seq += 1;
                    let seq = st.event_seq;
                    if st.events.len() >= MAX_USER_EVENTS {
                        st.events.pop_front();
                    }
                    st.events.push_back((seq, ev.clone()));
                }
                let pr = &ev.params;
                match ev.method.as_str() {
                    "Page.lifecycleEvent" if pr["frameId"] == self.main_frame.as_str() => {
                        let loader = pr["loaderId"].as_str().unwrap_or_default().to_string();
                        let name = pr["name"].as_str().unwrap_or_default().to_string();
                        if name == "init" || st.cur_loader.is_none() {
                            st.cur_loader = Some(loader.clone());
                        }
                        st.lifecycle.entry(loader).or_default().insert(name);
                    }
                    "Runtime.executionContextDestroyed" => {
                        let id = pr["executionContextId"].as_i64();
                        st.ctxs.retain(|_, (s, c)| !(*s == sess && Some(*c) == id));
                    }
                    "Runtime.executionContextsCleared" => st.ctxs.retain(|_, (s, _)| *s != sess),
                    "Page.frameAttached" => {
                        if let Some(id) = pr["frameId"].as_str() {
                            let parent = pr["parentFrameId"].as_str().map(String::from);
                            let e = st
                                .frames
                                .entry(id.to_string())
                                .or_insert_with(|| FrameInfo {
                                    parent: parent.clone(),
                                    session: sess.clone(),
                                });
                            if e.parent.is_none() {
                                e.parent = parent;
                            }
                        }
                    }
                    "Page.frameDetached" if pr["reason"] != "swap" => {
                        if let Some(id) = pr["frameId"].as_str() {
                            st.frames.remove(id);
                            st.ctxs.remove(id);
                        }
                    }
                    "Page.frameRequestedNavigation" | "Page.frameStartedNavigating"
                        if pr["frameId"] == self.main_frame.as_str() =>
                    {
                        st.nav_requested += 1;
                    }
                    "Page.frameNavigated" => {
                        if let Some(id) = pr["frame"]["id"].as_str() {
                            let parent = pr["frame"]["parentId"].as_str().map(String::from);
                            let e = st
                                .frames
                                .entry(id.to_string())
                                .or_insert_with(|| FrameInfo {
                                    parent: parent.clone(),
                                    session: sess.clone(),
                                });
                            if e.parent.is_none() {
                                e.parent = parent;
                            }
                            if id == self.main_frame {
                                st.nav_committed += 1;
                                if let Some(l) = pr["frame"]["loaderId"].as_str() {
                                    st.cur_loader = Some(l.to_string());
                                }
                            }
                        }
                    }
                    "Page.navigatedWithinDocument" if pr["frameId"] == self.main_frame.as_str() => {
                        st.nav_committed += 1;
                    }
                    "Target.attachedToTarget" => {
                        let sid = pr["sessionId"].as_str().unwrap_or_default().to_string();
                        let tid = pr["targetInfo"]["targetId"].as_str().unwrap_or_default();
                        if pr["targetInfo"]["type"] == "iframe" {
                            st.child_sessions.insert(sid.clone(), tid.to_string());
                            let e = st
                                .frames
                                .entry(tid.to_string())
                                .or_insert_with(|| FrameInfo {
                                    parent: None,
                                    session: sid.clone(),
                                });
                            e.session = sid.clone();
                            attach.push((sid, tid.to_string()));
                        } else {
                            detach.push(sid); // workers etc.: not ours to drive
                        }
                    }
                    "Target.detachedFromTarget" => {
                        if let Some(sid) = pr["sessionId"].as_str() {
                            st.child_sessions.remove(sid);
                            st.frames.retain(|_, f| f.session != sid);
                            st.ctxs.retain(|_, (s, _)| s != sid);
                        }
                    }
                    _ => {}
                }
            }
            if st.lifecycle.len() > 64 {
                // old loaders are irrelevant; keep memory bounded (but not the current one)
                let keep = st.cur_loader.clone();
                let kept = keep.and_then(|k| st.lifecycle.get(&k).cloned().map(|v| (k, v)));
                st.lifecycle.clear();
                if let Some((k, v)) = kept {
                    st.lifecycle.insert(k, v);
                }
            }
        }
        // Calls below may queue more events; the next sync picks them up.
        for sid in detach {
            let _ = self
                .browser
                .borrow_mut()
                .call("Target.detachFromTarget", json!({ "sessionId": sid }));
        }
        for (sid, tid) in attach {
            self.setup_child(&sid, &tid);
        }
    }

    fn call_s(
        &self,
        session: &str,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value> {
        self.browser.borrow_mut().conn.call(
            Some(session),
            method,
            params,
            timeout.max(Duration::from_millis(50)),
        )
    }

    /// `Runtime.evaluate` on a session, optionally in a given context.
    fn evaluate_in(
        &self,
        session: &str,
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
        let r = self.call_s(session, "Runtime.evaluate", p, timeout)?;
        if let Some(d) = r.get("exceptionDetails") {
            return Err(js_error(d));
        }
        Ok(r["result"].clone())
    }

    fn evaluate_raw(
        &self,
        ctx: Option<i64>,
        expr: &str,
        by_value: bool,
        await_promise: bool,
        timeout: Duration,
    ) -> Result<Value> {
        self.evaluate_in(&self.session, ctx, expr, by_value, await_promise, timeout)
    }

    fn frame_session(&self, frame: &str) -> Result<String> {
        self.sync();
        self.st
            .borrow()
            .frames
            .get(frame)
            .map(|f| f.session.clone())
            .ok_or_else(|| Error::new(Kind::Protocol, "frame is not available (yet)"))
    }

    /// The isolated-world context holding Playwright's InjectedScript for `frame`.
    fn utility_ctx(&self, frame: &str) -> Result<(String, i64)> {
        let session = self.frame_session(frame)?;
        if let Some((s, c)) = self.st.borrow().ctxs.get(frame) {
            if *s == session {
                return Ok((s.clone(), *c));
            }
        }
        let r = self.call_s(
            &session,
            "Page.createIsolatedWorld",
            json!({ "frameId": frame, "worldName": WORLD, "grantUniveralAccess": true }),
            CALL_TIMEOUT,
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
        self.evaluate_in(&session, Some(id), &expr, true, false, CALL_TIMEOUT)?;
        self.st
            .borrow_mut()
            .ctxs
            .insert(frame.to_string(), (session.clone(), id));
        Ok((session, id))
    }

    /// Run `f` with a live utility context for `frame`, re-creating it if a
    /// navigation destroyed it underneath us.
    fn with_ctx<T>(&self, frame: &str, mut f: impl FnMut(&str, i64) -> Result<T>) -> Result<T> {
        let mut last = Error::other("execution context unavailable");
        for _ in 0..3 {
            let (session, ctx) = self.utility_ctx(frame)?;
            match f(&session, ctx) {
                Err(e) if e.is_context_lost() => {
                    self.st.borrow_mut().ctxs.remove(frame);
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

    /// Evaluate one selector part in `frame`; `None` if nothing matches.
    fn query_in(&self, frame: &str, selector: &str, strict: bool) -> Result<Option<Handle>> {
        self.with_ctx(frame, |session, ctx| {
            let expr = format!(
                "(() => {{ const i = globalThis.__rpa; return i.querySelector(i.parseSelector({}), document, {strict}); }})()",
                quote(selector)
            );
            let r = self.evaluate_in(session, Some(ctx), &expr, false, false, CALL_TIMEOUT)?;
            Ok(r["objectId"].as_str().map(|o| Handle {
                obj: o.to_string(),
                session: session.to_string(),
                frame: frame.to_string(),
            }))
        })
    }

    /// The frame an `<iframe>`/`<frame>` element hosts.
    fn content_frame(&self, h: &Handle) -> Result<Option<String>> {
        let d = self.call_s(
            &h.session,
            "DOM.describeNode",
            json!({ "objectId": h.obj }),
            CALL_TIMEOUT,
        )?;
        let name = d["node"]["nodeName"].as_str().unwrap_or_default();
        if !name.eq_ignore_ascii_case("iframe") && !name.eq_ignore_ascii_case("frame") {
            return Err(Error::other(format!(
                "selector resolved to <{}>, not an iframe, but the next part steps into a frame",
                name.to_ascii_lowercase()
            )));
        }
        Ok(d["node"]["frameId"].as_str().map(String::from))
    }

    /// Walk the `>> internal:control=enter-frame >>` chain and return the frame
    /// the final selector part runs in (and that part). `None`: a frame on the
    /// way does not exist (yet).
    fn locate(&self, selector: &str) -> Result<Option<(String, String)>> {
        let segs = frame_segments(selector);
        let mut frame = self.main_frame.clone();
        for seg in &segs[..segs.len() - 1] {
            let Some(h) = self.query_in(&frame, seg, true)? else {
                return Ok(None);
            };
            let child = self.content_frame(&h);
            self.release(&h);
            match child? {
                Some(f) => {
                    self.sync();
                    if !self.st.borrow().frames.contains_key(&f) {
                        return Ok(None);
                    }
                    frame = f;
                }
                None => return Ok(None),
            }
        }
        Ok(Some((frame, segs[segs.len() - 1].clone())))
    }

    /// Resolve a Playwright selector (possibly crossing iframes) to an element handle.
    fn resolve(&self, selector: &str, strict: bool) -> Result<Option<Handle>> {
        match self.locate(selector)? {
            Some((frame, part)) => self.query_in(&frame, &part, strict),
            None => Ok(None),
        }
    }

    fn release(&self, h: &Handle) {
        let _ = self.call_s(
            &h.session,
            "Runtime.releaseObject",
            json!({ "objectId": h.obj }),
            CALL_TIMEOUT,
        );
    }

    /// Call `decl` with `this` = the element; returns the by-value result.
    fn call_on(
        &self,
        h: &Handle,
        decl: &str,
        args: &[Value],
        await_promise: bool,
        timeout: Duration,
    ) -> Result<Value> {
        let arguments: Vec<Value> = args.iter().map(|a| json!({ "value": a })).collect();
        let r = self.call_s(
            &h.session,
            "Runtime.callFunctionOn",
            json!({
                "objectId": h.obj, "functionDeclaration": decl, "arguments": arguments,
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
    fn missing_state(&self, h: &Handle, states: &[&str], left: Duration) -> Result<Option<String>> {
        if states.is_empty() {
            return Ok(None);
        }
        let r = self.call_on(
            h,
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
        mut act: impl FnMut(&Handle, Duration) -> Result<Step<T>>,
    ) -> Result<T> {
        self.retry(timeout, &format!("{what} {selector}"), |left| {
            let Some(h) = self.resolve(selector, true)? else {
                return Ok(Step::Retry(format!("waiting for {selector}")));
            };
            let out = (|| {
                if let Some(reason) = self.missing_state(&h, states, left)? {
                    return Ok(Step::Retry(reason));
                }
                act(&h, left)
            })();
            self.release(&h);
            out
        })
    }

    /// Where a session's coordinate space starts, in main-viewport CSS pixels.
    /// The page's own session is the main viewport; an out-of-process iframe
    /// reports coordinates relative to itself.
    fn space_origin(&self, session: &str) -> Result<(f64, f64)> {
        if session == self.session {
            return Ok((0.0, 0.0));
        }
        let root = self.st.borrow().child_sessions.get(session).cloned();
        match root {
            Some(id) => self.frame_origin(&id),
            None => Ok((0.0, 0.0)),
        }
    }

    /// Top-left of a frame's viewport, in main-viewport CSS pixels.
    fn frame_origin(&self, frame: &str) -> Result<(f64, f64)> {
        let info = self.st.borrow().frames.get(frame).cloned();
        let Some(parent) = info.and_then(|i| i.parent) else {
            return Ok((0.0, 0.0));
        };
        let psession = self.frame_session(&parent)?;
        let owner = self.call_s(
            &psession,
            "DOM.getFrameOwner",
            json!({ "frameId": frame }),
            CALL_TIMEOUT,
        )?;
        let bm = self.call_s(
            &psession,
            "DOM.getBoxModel",
            json!({ "backendNodeId": owner["backendNodeId"] }),
            CALL_TIMEOUT,
        )?;
        let c = &bm["model"]["content"];
        let (x, y) = (c[0].as_f64().unwrap_or(0.0), c[1].as_f64().unwrap_or(0.0));
        let (ox, oy) = self.space_origin(&psession)?;
        Ok((x + ox, y + oy))
    }

    /// A point in the element's first non-degenerate quad. Returns the point in
    /// main-viewport pixels (where input is dispatched) and in the element's
    /// own frame (where hit-testing runs).
    fn clickable_point(&self, h: &Handle) -> Result<Option<ClickPoints>> {
        let quads = self.call_s(
            &h.session,
            "DOM.getContentQuads",
            json!({ "objectId": h.obj }),
            CALL_TIMEOUT,
        )?;
        let m = self.call_s(&h.session, "Page.getLayoutMetrics", json!({}), CALL_TIMEOUT)?;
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
                let (px, py) = (sx / 4.0, sy / 4.0);
                if h.frame == self.main_frame {
                    return Ok(Some(((px, py), (px, py))));
                }
                let (so_x, so_y) = self.space_origin(&h.session)?;
                let main = (px + so_x, py + so_y);
                let (fo_x, fo_y) = self.frame_origin(&h.frame)?;
                return Ok(Some((main, (main.0 - fo_x, main.1 - fo_y))));
            }
        }
        Ok(None)
    }

    /// (navigations requested, navigations committed, downloads started)
    fn nav_marks(&self) -> (u64, u64, u64) {
        self.sync();
        let st = self.st.borrow();
        (
            st.nav_requested,
            st.nav_committed,
            self.browser.borrow().downloads.seq,
        )
    }

    /// If an action started a navigation, wait (briefly) for it to commit, as
    /// Playwright does for actions that trigger navigations.
    fn settle_navigation(&self, since: (u64, u64, u64), limit: Duration) -> Result<()> {
        let deadline = Instant::now() + limit.min(Duration::from_secs(5));
        loop {
            let (req, com, dl) = self.nav_marks();
            // A requested navigation that became a download never commits.
            if req <= since.0 || com > since.1 || dl > since.2 {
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
        let dl_before = {
            let mut b = self.browser.borrow_mut();
            b.process_events();
            b.downloads.seq
        };
        let res = self.call_t(
            "Page.navigate",
            json!({ "url": url, "frameId": self.main_frame }),
            timeout,
        )?;
        if let Some(e) = res["errorText"].as_str() {
            // A URL that answers with an attachment aborts the navigation and
            // starts a download instead: not an error (see expect_download).
            if e == "net::ERR_ABORTED" {
                self.pump(Duration::from_millis(100))?;
                if self.browser.borrow().downloads.seq > dl_before {
                    return Ok(());
                }
            }
            return Err(Error::other(format!("navigation to {url} failed: {e}")));
        }
        let Some(loader) = res["loaderId"].as_str() else {
            return Ok(()); // same-document navigation: nothing to wait for
        };
        // From now on "the current document" is the one being loaded.
        self.st.borrow_mut().cur_loader = Some(loader.to_string());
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
        self.with_element(selector, timeout, what, &["visible", "enabled", "stable"], |h, left| {
            // Inside an iframe the browser routes the mouse event to the frame from the
            // outside, which can lag right after the frame appeared: let it paint first.
            let in_frame = h.frame != self.main_frame;
            if in_frame {
                let _ = self.call_on(
                    h,
                    "async function() { await Promise.race([new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r))), new Promise(r => setTimeout(r, 500))]); }",
                    &[],
                    true,
                    left,
                );
            }
            // Stale/invalid-layout errors here are Protocol errors => retried.
            self.call_s(&h.session, "DOM.scrollIntoViewIfNeeded", json!({ "objectId": h.obj }), left)?;
            let Some(((x, y), (lx, ly))) = self.clickable_point(h)? else {
                return Ok(Step::Retry("element has no clickable area in the viewport".into()));
            };
            // Ensure the element is what's under the pointer, and keep it
            // that way for the duration of the click (blocks events that
            // would hit something else if the page shifts underneath us).
            // Hit testing happens in the element's own frame (lx, ly);
            // the mouse is dispatched on the page in main-viewport pixels (x, y).
            let setup = self.call_on(
                h,
                "function(x, y, ev) { const i = globalThis.__rpa; const r = i.setupHitTargetInterceptor(this, 'mouse', { x, y }, false); if (typeof r === 'string') return r; globalThis.__rpa_hit = r; globalThis.__rpa_seen = 0; globalThis.__rpa_seen_ev = ev; if (ev) { globalThis.__rpa_seen_fn = () => { globalThis.__rpa_seen++; }; window.addEventListener(ev, globalThis.__rpa_seen_fn, true); } return 'ok'; }",
                &[
                    json!(lx),
                    json!(ly),
                    // In an iframe, watch for the event actually arriving (see below).
                    json!(if !in_frame {
                        ""
                    } else if o.hover_only {
                        "mousemove"
                    } else {
                        "mousedown"
                    }),
                ],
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
            // Did the frame receive the mouse event? The in-frame hit-target check cannot see
            // what covers the frame from outside (e.g. an overlay in the parent page), and
            // the browser may route early events elsewhere. Not seen => retry the click.
            let mut seen = true;
            if in_frame && sent.is_ok() {
                let patience = Instant::now() + Duration::from_millis(500);
                loop {
                    let n = self.call_on(
                        h,
                        "function() { return globalThis.__rpa_seen || 0; }",
                        &[],
                        false,
                        left,
                    );
                    match n {
                        Ok(v) if v.as_i64().unwrap_or(0) == 0 => {
                            if Instant::now() >= patience {
                                seen = false;
                                break;
                            }
                            self.pump(Duration::from_millis(20))?;
                        }
                        // Seen, or the call failed because the click navigated away.
                        _ => break,
                    }
                }
            }
            let stop = self.call_on(
                h,
                "function() { const ev = globalThis.__rpa_seen_ev; if (ev && globalThis.__rpa_seen_fn) window.removeEventListener(ev, globalThis.__rpa_seen_fn, true); const h = globalThis.__rpa_hit; globalThis.__rpa_hit = undefined; return h ? h.stop() : 'done'; }",
                &[],
                false,
                left,
            );
            sent?;
            if !seen {
                return Ok(Step::Retry(
                    "pointer events did not reach the element's frame (something may cover the iframe)".into(),
                ));
            }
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
            |h, left| {
                let r = self.call_on(
                    h,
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

    /// Select options of a `<select>`. Each entry is `{valueOrLabel|value|label|index}`.
    /// Waits (like Playwright) until the element is enabled and the options exist.
    /// Returns the values that ended up selected.
    pub fn select_option(
        &self,
        selector: &str,
        options: &[Value],
        timeout: Duration,
    ) -> Result<Vec<String>> {
        self.with_element(
            selector,
            timeout,
            "selecting option in",
            &["visible", "enabled"],
            |h, left| {
                let r = self.call_on(
                    h,
                    "function(o) { return globalThis.__rpa.selectOptions(this, o); }",
                    &[json!(options)],
                    false,
                    left,
                )?;
                match &r {
                    Value::Array(vals) => Ok(Step::Done(
                        vals.iter()
                            .filter_map(|v| v.as_str().map(String::from))
                            .collect(),
                    )),
                    Value::String(e) if e == "error:optionsnotfound" => {
                        Ok(Step::Retry("did not find some options".into()))
                    }
                    Value::String(e) if e == "error:optionnotenabled" => {
                        Ok(Step::Retry("option being selected is not enabled".into()))
                    }
                    _ => Ok(Step::Retry("element is not attached to the DOM".into())),
                }
            },
        )
    }

    pub fn focus(&self, selector: &str, timeout: Duration) -> Result<()> {
        self.with_element(selector, timeout, "focusing", &[], |h, left| {
            let r = self.call_on(
                h,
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
        self.with_element(selector, timeout, "reading", &[], |h, left| {
            Ok(Step::Done(self.call_on(h, decl, args, false, left)?))
        })
    }

    pub fn count(&self, selector: &str) -> Result<i64> {
        let Some((frame, part)) = self.locate(selector)? else {
            return Ok(0);
        };
        self.with_ctx(&frame, |session, ctx| {
            let expr = format!(
                "(() => {{ const i = globalThis.__rpa; return i.querySelectorAll(i.parseSelector({}), document).length; }})()",
                quote(&part)
            );
            let r = self.evaluate_in(session, Some(ctx), &expr, true, false, CALL_TIMEOUT)?;
            Ok(r["value"].as_i64().unwrap_or(0))
        })
    }

    pub fn is_visible(&self, selector: &str) -> Result<bool> {
        let Some(h) = self.resolve(selector, true)? else {
            return Ok(false);
        };
        let r = self.call_on(
            &h,
            "function() { return globalThis.__rpa.elementState(this, 'visible', true).matches; }",
            &[],
            false,
            CALL_TIMEOUT,
        );
        self.release(&h);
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
