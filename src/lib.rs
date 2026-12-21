//! `require "rpa"` -- Playwright-style browser automation over the
//! Chrome DevTools Protocol, for Lua.

mod browser;
mod cdp;
mod chrome;
mod error;
mod hostcheck;
mod interrupt;
mod page;
mod pause;

use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use mlua::serde::SerializeOptions;
use mlua::{Lua, LuaSerdeExt, Result, Table, UserData, UserDataMethods, Value};
use serde_json::json;

use browser::CALL_TIMEOUT;
use page::{ClickOpts, Page};

fn err<S: std::fmt::Display>(msg: S) -> mlua::Error {
    mlua::Error::runtime(msg)
}

// ---- option helpers -----------------------------------------------------

fn opt_f64(o: &Option<Table>, key: &str) -> Result<Option<f64>> {
    match o {
        Some(t) => t.get::<Option<f64>>(key),
        None => Ok(None),
    }
}
fn opt_str(o: &Option<Table>, key: &str) -> Result<Option<String>> {
    match o {
        Some(t) => t.get::<Option<String>>(key),
        None => Ok(None),
    }
}
fn opt_bool(o: &Option<Table>, key: &str) -> Result<Option<bool>> {
    match o {
        Some(t) => t.get::<Option<bool>>(key),
        None => Ok(None),
    }
}
/// `timeout` is in milliseconds, as in Playwright; 0 means "no timeout".
fn ms(v: f64) -> Duration {
    if v <= 0.0 {
        Duration::from_secs(24 * 3600)
    } else {
        Duration::from_millis(v as u64)
    }
}
fn timeout_of(p: &Page, o: &Option<Table>) -> Result<Duration> {
    Ok(opt_f64(o, "timeout")?
        .map(ms)
        .unwrap_or_else(|| p.default_timeout()))
}

// ---- selector builders (Playwright's internal engines) ---------------------

fn quoted(v: &str, exact: bool) -> String {
    format!(
        "{}{}",
        serde_json::to_string(v).unwrap_or_default(),
        if exact { "s" } else { "i" }
    )
}
fn attr_quoted(v: &str, exact: bool) -> String {
    format!(
        "\"{}\"{}",
        v.replace('\\', "\\\\").replace('"', "\\\""),
        if exact { "s" } else { "i" }
    )
}
fn by_text(text: &str, o: &Option<Table>) -> Result<String> {
    Ok(format!(
        "internal:text={}",
        quoted(text, opt_bool(o, "exact")?.unwrap_or(false))
    ))
}
fn by_label(text: &str, o: &Option<Table>) -> Result<String> {
    Ok(format!(
        "internal:label={}",
        quoted(text, opt_bool(o, "exact")?.unwrap_or(false))
    ))
}
fn by_role(role: &str, o: &Option<Table>) -> Result<String> {
    let exact = opt_bool(o, "exact")?.unwrap_or(false);
    let mut sel = format!("internal:role={role}");
    // Playwright's get_by_role options, in the order its selector generator emits them.
    for key in [
        "checked",
        "disabled",
        "expanded",
        "include_hidden",
        "pressed",
        "selected",
    ] {
        if let Some(v) = opt_bool(o, key)? {
            sel.push_str(&format!("[{}={v}]", key.replace('_', "-")));
        }
    }
    if let Some(level) = opt_f64(o, "level")? {
        sel.push_str(&format!("[level={}]", level as i64));
    }
    if let Some(n) = opt_str(o, "name")? {
        sel.push_str(&format!("[name={}]", attr_quoted(&n, exact)));
    }
    Ok(sel)
}
fn by_placeholder(text: &str, o: &Option<Table>) -> Result<String> {
    Ok(format!(
        "internal:attr=[placeholder={}]",
        attr_quoted(text, opt_bool(o, "exact")?.unwrap_or(false))
    ))
}
fn by_test_id(id: &str) -> String {
    format!("internal:testid=[data-testid={}]", attr_quoted(id, true))
}

// ---- actions shared by Page (selector argument) and Locator --------------------

fn click_opts(o: &Option<Table>, count: u32, hover: bool) -> Result<ClickOpts> {
    Ok(ClickOpts {
        button: opt_str(o, "button")?.unwrap_or_else(|| "left".into()),
        count,
        hover_only: hover,
    })
}

/// Options for `select_option`: a string (value or label), a table
/// `{ value=, label=, index= }` (index is 0-based, as in Playwright), or an array of those.
fn select_specs(spec: &Value) -> Result<Vec<serde_json::Value>> {
    fn one(v: &Value) -> Result<serde_json::Value> {
        match v {
            Value::String(s) => Ok(json!({ "valueOrLabel": s.to_string_lossy().to_string() })),
            Value::Table(t) => {
                let mut o = serde_json::Map::new();
                if let Some(x) = t.get::<Option<String>>("value")? {
                    o.insert("value".into(), json!(x));
                }
                if let Some(x) = t.get::<Option<String>>("label")? {
                    o.insert("label".into(), json!(x));
                }
                if let Some(x) = t.get::<Option<i64>>("index")? {
                    o.insert("index".into(), json!(x));
                }
                if o.is_empty() {
                    return Err(err(
                        "select_option: an option table needs value, label or index",
                    ));
                }
                Ok(serde_json::Value::Object(o))
            }
            other => Err(err(format!(
                "select_option: expected a string or table, got {}",
                other.type_name()
            ))),
        }
    }
    match spec {
        Value::Table(t)
            if t.contains_key("value")?
                || t.contains_key("label")?
                || t.contains_key("index")? =>
        {
            Ok(vec![one(spec)?])
        }
        Value::Table(t) => {
            if t.raw_len() == 0 && t.pairs::<Value, Value>().next().is_some() {
                return Err(err(
                    "select_option: unknown option key(s); use value, label or index (or a list of options)",
                ));
            }
            t.sequence_values::<Value>().map(|v| one(&v?)).collect()
        }
        other => Ok(vec![one(other)?]),
    }
}

fn to_json(lua: &Lua, v: Value) -> Result<serde_json::Value> {
    match v {
        Value::Nil => Ok(json!({})),
        other => lua.from_value(other),
    }
}

fn now_ms() -> f64 {
    use std::sync::OnceLock;
    use std::time::Instant;
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_secs_f64() * 1000.0
}

fn to_lua(lua: &Lua, v: &serde_json::Value) -> Result<Value> {
    lua.to_value_with(
        v,
        SerializeOptions::new()
            .serialize_none_to_null(false)
            .serialize_unit_to_null(false),
    )
}

fn do_read(
    lua: &Lua,
    p: &Page,
    sel: &str,
    decl: &str,
    args: &[serde_json::Value],
    o: &Option<Table>,
) -> Result<Value> {
    let v = p.read(sel, decl, args, timeout_of(p, o)?)?;
    to_lua(lua, &v)
}

const INNER_TEXT: &str = "function() { return this.innerText; }";
const TEXT_CONTENT: &str = "function() { return this.textContent; }";
const INNER_HTML: &str = "function() { return this.innerHTML; }";
const GET_ATTR: &str = "function(n) { return this.getAttribute(n); }";
const INPUT_VALUE: &str = "function() { const e = globalThis.__rpa.retarget(this, 'follow-label'); if (!e || !['INPUT','TEXTAREA','SELECT'].includes(e.nodeName)) throw new Error('Node is not an <input>, <textarea> or <select> element'); return e.value; }";

// ---- Locator --------------------------------------------------------------

#[derive(Clone)]
struct Locator {
    page: Rc<Page>,
    sel: String,
}

impl Locator {
    fn child(&self, sub: String) -> Locator {
        Locator {
            page: self.page.clone(),
            sel: format!("{} >> {}", self.sel, sub),
        }
    }
}

impl UserData for Locator {
    fn add_methods<M: UserDataMethods<Self>>(m: &mut M) {
        m.add_method("selector", |_, t, ()| Ok(t.sel.clone()));
        m.add_meta_method("__tostring", |_, t, ()| Ok(format!("Locator({})", t.sel)));

        m.add_method("locator", |_, t, sub: String| Ok(t.child(sub)));
        // locator:frame_locator("iframe") -- an iframe inside this locator's scope.
        m.add_method("frame_locator", |_, t, sub: String| {
            Ok(FrameLocator {
                page: t.page.clone(),
                owner: format!("{} >> {}", t.sel, sub),
            })
        });
        m.add_method("first", |_, t, ()| Ok(t.child("nth=0".into())));
        m.add_method("last", |_, t, ()| Ok(t.child("nth=-1".into())));
        // nth(i) is 0-based, like Playwright.
        m.add_method("nth", |_, t, i: i64| Ok(t.child(format!("nth={i}"))));
        m.add_method("get_by_text", |_, t, (s, o): (String, Option<Table>)| {
            Ok(t.child(by_text(&s, &o)?))
        });
        m.add_method("get_by_label", |_, t, (s, o): (String, Option<Table>)| {
            Ok(t.child(by_label(&s, &o)?))
        });
        m.add_method("get_by_role", |_, t, (s, o): (String, Option<Table>)| {
            Ok(t.child(by_role(&s, &o)?))
        });
        m.add_method(
            "get_by_placeholder",
            |_, t, (s, o): (String, Option<Table>)| Ok(t.child(by_placeholder(&s, &o)?)),
        );
        m.add_method("get_by_test_id", |_, t, s: String| {
            Ok(t.child(by_test_id(&s)))
        });

        m.add_method("click", |_, t, o: Option<Table>| {
            t.page
                .click(&t.sel, timeout_of(&t.page, &o)?, &click_opts(&o, 1, false)?)
                .map_err(Into::into)
        });
        m.add_method("dblclick", |_, t, o: Option<Table>| {
            t.page
                .click(&t.sel, timeout_of(&t.page, &o)?, &click_opts(&o, 2, false)?)
                .map_err(Into::into)
        });
        m.add_method("hover", |_, t, o: Option<Table>| {
            t.page
                .click(&t.sel, timeout_of(&t.page, &o)?, &click_opts(&o, 1, true)?)
                .map_err(Into::into)
        });
        m.add_method("fill", |_, t, (text, o): (String, Option<Table>)| {
            t.page
                .fill(&t.sel, &text, timeout_of(&t.page, &o)?)
                .map_err(Into::into)
        });
        m.add_method("focus", |_, t, o: Option<Table>| {
            t.page
                .focus(&t.sel, timeout_of(&t.page, &o)?)
                .map_err(Into::into)
        });
        // Empties an input, textarea or contenteditable (Playwright's locator.clear()).
        m.add_method("clear", |_, t, o: Option<Table>| {
            t.page
                .fill(&t.sel, "", timeout_of(&t.page, &o)?)
                .map_err(Into::into)
        });
        // locator:select_option("Label or value")
        // locator:select_option({ label = "Option" })  /  { value = "x" }  /  { index = 0 }
        // locator:select_option({ "a", "b" })           -- several, for <select multiple>
        // Returns the selected values.
        m.add_method(
            "select_option",
            |_, t, (spec, o): (Value, Option<Table>)| {
                t.page
                    .select_option(&t.sel, &select_specs(&spec)?, timeout_of(&t.page, &o)?)
                    .map_err(Into::into)
            },
        );
        m.add_method("press", |_, t, (key, o): (String, Option<Table>)| {
            t.page.focus(&t.sel, timeout_of(&t.page, &o)?)?;
            t.page.press_key(&key).map_err(Into::into)
        });
        m.add_method("inner_text", |lua, t, o: Option<Table>| {
            do_read(lua, &t.page, &t.sel, INNER_TEXT, &[], &o)
        });
        m.add_method("text_content", |lua, t, o: Option<Table>| {
            do_read(lua, &t.page, &t.sel, TEXT_CONTENT, &[], &o)
        });
        m.add_method("inner_html", |lua, t, o: Option<Table>| {
            do_read(lua, &t.page, &t.sel, INNER_HTML, &[], &o)
        });
        m.add_method("input_value", |lua, t, o: Option<Table>| {
            do_read(lua, &t.page, &t.sel, INPUT_VALUE, &[], &o)
        });
        m.add_method(
            "get_attribute",
            |lua, t, (n, o): (String, Option<Table>)| {
                do_read(lua, &t.page, &t.sel, GET_ATTR, &[json!(n)], &o)
            },
        );
        m.add_method("count", |_, t, ()| t.page.count(&t.sel).map_err(Into::into));
        m.add_method("is_visible", |_, t, ()| {
            t.page.is_visible(&t.sel).map_err(Into::into)
        });
        m.add_method("wait_for", |_, t, o: Option<Table>| {
            let state = opt_str(&o, "state")?.unwrap_or_else(|| "visible".into());
            t.page
                .wait_for(&t.sel, &state, timeout_of(&t.page, &o)?)
                .map_err(Into::into)
        });
    }
}

/// `page:expect_popup()` without an action: arm now, `:wait()` later.
struct PopupWaiter {
    page: Rc<Page>,
    mark: u64,
    timeout: Duration,
}

impl UserData for PopupWaiter {
    fn add_methods<M: UserDataMethods<Self>>(m: &mut M) {
        m.add_method("wait", |_, t, o: Option<Table>| {
            let timeout = match opt_f64(&o, "timeout")? {
                Some(v) => ms(v),
                None => t.timeout,
            };
            Ok(PageUd(t.page.await_popup(t.mark, timeout)?))
        });
    }
}

// ---- Downloads ------------------------------------------------------------------

struct DownloadUd {
    browser: browser::Shared,
    rec: browser::DownloadRec,
}

impl DownloadUd {
    /// Block until the browser has finished (or cancelled) the download.
    fn finish(&self, timeout: Duration) -> std::result::Result<browser::DownloadRec, error::Error> {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            let rec = {
                let mut b = self.browser.borrow_mut();
                b.process_events();
                b.downloads
                    .recs
                    .iter()
                    .find(|r| r.guid == self.rec.guid)
                    .cloned()
            };
            if let Some(r) = rec {
                if r.state != "inProgress" {
                    return Ok(r);
                }
            }
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return Err(error::Error::timeout(format!(
                    "Timeout {}ms exceeded while waiting for the download of {} to finish",
                    timeout.as_millis(),
                    self.rec.filename
                )));
            }
            self.browser
                .borrow_mut()
                .conn
                .pump(left.min(Duration::from_millis(20)))?;
        }
    }

    /// Where the finished file sits (inside the browser's temporary download dir).
    fn file(&self, timeout: Duration) -> Result<PathBuf> {
        let r = self.finish(timeout)?;
        if r.state != "completed" {
            return Err(err(format!("download of {} was {}", r.filename, r.state)));
        }
        let dir = self.browser.borrow().downloads.dir.clone();
        Ok(dir
            .ok_or_else(|| err("download directory is gone"))?
            .join(&r.guid))
    }
}

impl UserData for DownloadUd {
    fn add_fields<F: mlua::UserDataFields<Self>>(f: &mut F) {
        f.add_field_method_get("url", |_, t| Ok(t.rec.url.clone()));
        f.add_field_method_get("suggested_filename", |_, t| Ok(t.rec.filename.clone()));
    }
    fn add_methods<M: UserDataMethods<Self>>(m: &mut M) {
        m.add_meta_method("__tostring", |_, t, ()| {
            Ok(format!("Download({})", t.rec.filename))
        });
        // dl:save_as("/permanent/place/report.xlsx"): waits for the download to
        // finish, creates missing directories, copies the file, returns the path.
        m.add_method("save_as", |_, t, (dest, o): (String, Option<Table>)| {
            let src = t.file(timeout_ms(&o)?)?;
            let dest_path = PathBuf::from(&dest);
            if let Some(parent) = dest_path.parent().filter(|p| !p.as_os_str().is_empty()) {
                std::fs::create_dir_all(parent)
                    .map_err(|e| err(format!("cannot create {}: {e}", parent.display())))?;
            }
            std::fs::copy(&src, &dest_path)
                .map_err(|e| err(format!("cannot write {dest}: {e}")))?;
            Ok(dest)
        });
        // Temporary path of the finished file (removed when the browser closes).
        // Handy for reading it straight away, e.g. xlsx.open(dl:path()).
        m.add_method("path", |_, t, o: Option<Table>| {
            Ok(t.file(timeout_ms(&o)?)?.display().to_string())
        });
        // nil if it completed, otherwise the reason ("canceled").
        m.add_method("failure", |_, t, o: Option<Table>| {
            let r = t.finish(timeout_ms(&o)?)?;
            Ok((r.state != "completed").then_some(r.state))
        });
        m.add_method("cancel", |_, t, ()| {
            t.browser
                .borrow_mut()
                .call("Browser.cancelDownload", json!({ "guid": t.rec.guid }))
                .map(|_| ())
                .map_err(mlua::Error::from)
        });
        m.add_method("delete", |_, t, o: Option<Table>| {
            let _ = t.finish(timeout_ms(&o)?);
            let dir = t.browser.borrow().downloads.dir.clone();
            if let Some(d) = dir {
                let _ = std::fs::remove_file(d.join(&t.rec.guid));
            }
            Ok(())
        });
    }
}

/// `page:expect_download()` without an action: arm now, `:wait()` later.
struct DownloadWaiter {
    page: Rc<Page>,
    mark: u64,
    timeout: Duration,
}

impl UserData for DownloadWaiter {
    fn add_methods<M: UserDataMethods<Self>>(m: &mut M) {
        m.add_method("wait", |_, t, o: Option<Table>| {
            let timeout = match opt_f64(&o, "timeout")? {
                Some(v) => ms(v),
                None => t.timeout,
            };
            let rec = t.page.await_download(t.mark, timeout, false)?;
            Ok(DownloadUd {
                browser: t.page.browser(),
                rec,
            })
        });
    }
}

fn timeout_ms(o: &Option<Table>) -> Result<Duration> {
    Ok(opt_f64(o, "timeout")?
        .map(ms)
        .unwrap_or(Duration::from_secs(30)))
}

// ---- FrameLocator -------------------------------------------------------------

/// Points at an `<iframe>`; everything chained from it runs inside that frame.
#[derive(Clone)]
struct FrameLocator {
    page: Rc<Page>,
    /// Selector of the iframe element itself (in its parent frame).
    owner: String,
}

impl FrameLocator {
    fn inside(&self, sub: String) -> Locator {
        Locator {
            page: self.page.clone(),
            sel: format!("{} >> internal:control=enter-frame >> {}", self.owner, sub),
        }
    }
    fn narrowed(&self, sub: &str) -> FrameLocator {
        FrameLocator {
            page: self.page.clone(),
            owner: format!("{} >> {}", self.owner, sub),
        }
    }
}

impl UserData for FrameLocator {
    fn add_methods<M: UserDataMethods<Self>>(m: &mut M) {
        m.add_meta_method("__tostring", |_, t, ()| {
            Ok(format!("FrameLocator({})", t.owner))
        });
        // The <iframe> element as a locator (in the parent frame).
        m.add_method("owner", |_, t, ()| {
            Ok(Locator {
                page: t.page.clone(),
                sel: t.owner.clone(),
            })
        });
        m.add_method("locator", |_, t, sub: String| Ok(t.inside(sub)));
        m.add_method("frame_locator", |_, t, sub: String| {
            Ok(FrameLocator {
                page: t.page.clone(),
                owner: format!("{} >> internal:control=enter-frame >> {}", t.owner, sub),
            })
        });
        // Pick among several matching iframes (0-based nth, like Playwright).
        m.add_method("first", |_, t, ()| Ok(t.narrowed("nth=0")));
        m.add_method("last", |_, t, ()| Ok(t.narrowed("nth=-1")));
        m.add_method("nth", |_, t, i: i64| Ok(t.narrowed(&format!("nth={i}"))));
        m.add_method("get_by_text", |_, t, (s, o): (String, Option<Table>)| {
            Ok(t.inside(by_text(&s, &o)?))
        });
        m.add_method("get_by_label", |_, t, (s, o): (String, Option<Table>)| {
            Ok(t.inside(by_label(&s, &o)?))
        });
        m.add_method("get_by_role", |_, t, (s, o): (String, Option<Table>)| {
            Ok(t.inside(by_role(&s, &o)?))
        });
        m.add_method(
            "get_by_placeholder",
            |_, t, (s, o): (String, Option<Table>)| Ok(t.inside(by_placeholder(&s, &o)?)),
        );
        m.add_method("get_by_test_id", |_, t, s: String| {
            Ok(t.inside(by_test_id(&s)))
        });
    }
}

// ---- Page -----------------------------------------------------------------

struct PageUd(Rc<Page>);

impl PageUd {
    fn loc(&self, sel: String) -> Locator {
        Locator {
            page: self.0.clone(),
            sel,
        }
    }
}

impl UserData for PageUd {
    fn add_methods<M: UserDataMethods<Self>>(m: &mut M) {
        // `goto` is a reserved word in Lua 5.2+, so `go` is the primary name;
        // `page["goto"](page, url)` also works (and plain `page:goto` on 5.1/LuaJIT).
        for name in ["go", "goto"] {
            m.add_method(name, |_, t, (url, o): (String, Option<Table>)| {
                let wait = opt_str(&o, "wait_until")?.unwrap_or_else(|| "load".into());
                t.0.goto(&url, &wait, timeout_of(&t.0, &o)?)
                    .map_err(Into::into)
            });
        }
        m.add_method("url", |lua, t, ()| {
            to_lua(lua, &t.0.evaluate("location.href")?)
        });
        m.add_method("title", |lua, t, ()| {
            to_lua(lua, &t.0.evaluate("document.title")?)
        });
        m.add_method("content", |lua, t, ()| {
            to_lua(lua, &t.0.evaluate("document.documentElement.outerHTML")?)
        });
        // page:evaluate("1 + 1") -> 2. Expression or async function body result; JSON in, JSON out.
        m.add_method("evaluate", |lua, t, js: String| {
            to_lua(lua, &t.0.evaluate(&js)?)
        });
        m.add_method("set_default_timeout", |_, t, v: f64| {
            t.0.set_default_timeout(ms(v));
            Ok(())
        });
        // page:screenshot{ path=, ... }  or, spyweb-style, page:screenshot(path [, opts]).
        m.add_method("screenshot", |lua, t, (a, b): (Value, Option<Table>)| {
            let (o, arg_path) = match a {
                Value::String(p) => (b, Some(p.to_string_lossy().to_string())),
                Value::Table(tb) => (Some(tb), None),
                _ => (b, None),
            };
            let path = arg_path.or(opt_str(&o, "path")?);
            let format = opt_str(&o, "format")?
                .or_else(|| {
                    path.as_deref()
                        .filter(|p| p.ends_with(".jpg") || p.ends_with(".jpeg"))
                        .map(|_| "jpeg".into())
                })
                .unwrap_or_else(|| "png".into());
            let quality = opt_f64(&o, "quality")?.map(|q| q as i64);
            let full = opt_bool(&o, "full_page")?
                .or(opt_bool(&o, "fullPage")?)
                .unwrap_or(false);
            let bytes =
                t.0.screenshot(&format, quality, full, timeout_of(&t.0, &o)?)?;
            match path {
                Some(p) => {
                    std::fs::write(&p, &bytes)
                        .map_err(|e| err(format!("cannot write {p}: {e}")))?;
                    Ok(Value::Nil)
                }
                None => Ok(Value::String(lua.create_string(&bytes)?)),
            }
        });
        m.add_method("close", |_, t, ()| t.0.close().map_err(Into::into));

        // ---- raw CDP (spyweb-compatible) --------------------------------------
        // page:call("Runtime.evaluate", { expression = "1+1" }) -> result table
        m.add_method("call", |lua, t, (method, params): (String, Value)| {
            let r = t.0.raw_call(&method, to_json(lua, params)?, CALL_TIMEOUT)?;
            to_lua(lua, &r)
        });
        // Saves the base64 `data` field of the response to `path`; returns the rest.
        m.add_method(
            "call_save",
            |lua, t, (method, params, path): (String, Value, String)| {
                use base64::Engine;
                let mut r = t.0.raw_call(&method, to_json(lua, params)?, CALL_TIMEOUT)?;
                if let Some(data) = r["data"].as_str() {
                    let bytes = base64::engine::general_purpose::STANDARD
                        .decode(data)
                        .map_err(|e| err(format!("{method}: bad base64 data: {e}")))?;
                    std::fs::write(&path, bytes)
                        .map_err(|e| err(format!("cannot write {path}: {e}")))?;
                    r.as_object_mut().map(|o| o.remove("data"));
                }
                to_lua(lua, &r)
            },
        );
        // page:wait_for_load_state(["load" | "domcontentloaded" | "networkidle"] [, { timeout = ms }])
        // Returns at once if the current document already got that far.
        m.add_method(
            "wait_for_load_state",
            |_, t, (a, b): (Value, Option<Table>)| {
                let (state, o) = match a {
                    Value::String(s) => (s.to_string_lossy().to_string(), b),
                    Value::Table(tb) => ("load".to_string(), Some(tb)),
                    _ => ("load".to_string(), b),
                };
                t.0.wait_load_state(&state, timeout_of(&t.0, &o)?)
                    .map_err(Into::into)
            },
        );
        // Popups (window.open, target=_blank links). Playwright's page.Popup event:
        //   local popup = page:expect_popup(function() page:click("#open") end)
        //   popup:wait_for_load_state()
        // Without an action it returns a waiter: arm now, `waiter:wait()` after.
        m.add_method("expect_popup", |_, t, (a, b): (Value, Option<Table>)| {
            let (action, o) = match a {
                Value::Function(f) => (Some(f), b),
                Value::Table(tb) => (None, Some(tb)),
                _ => (None, b),
            };
            let timeout = timeout_of(&t.0, &o)?;
            let mark = t.0.popup_mark()?;
            match action {
                Some(f) => {
                    f.call::<()>(())?;
                    Ok(mlua::Either::Left(PageUd(t.0.await_popup(mark, timeout)?)))
                }
                None => Ok(mlua::Either::Right(PopupWaiter {
                    page: t.0.clone(),
                    mark,
                    timeout,
                })),
            }
        });
        // Downloads. Like Playwright's WaitForDownloadAsync(action): arms the
        // listener, runs `action`, then returns the Download that it started.
        //   local dl = page:expect_download(function() page:get_by_text("Export"):click() end)
        //   dl:save_as("/data/reports/" .. dl.suggested_filename)
        // Without an action it returns a waiter: arm now, `waiter:wait()` after.
        m.add_method("expect_download", |_, t, (a, b): (Value, Option<Table>)| {
            let (action, o) = match a {
                Value::Function(f) => (Some(f), b),
                Value::Table(tb) => (None, Some(tb)),
                _ => (None, b),
            };
            let timeout = timeout_of(&t.0, &o)?;
            let mark = t.0.download_mark()?;
            match action {
                Some(f) => {
                    f.call::<()>(())?;
                    let rec = t.0.await_download(mark, timeout, false)?;
                    Ok(mlua::Either::Left(DownloadUd {
                        browser: t.0.browser(),
                        rec,
                    }))
                }
                None => Ok(mlua::Either::Right(DownloadWaiter {
                    page: t.0.clone(),
                    mark,
                    timeout,
                })),
            }
        });
        // page:wait_event("Page.loadEventFired" [, timeout_ms] [, predicate])
        // or page:wait_event(name, { timeout_ms = , predicate = }).
        // Returns { method=, params= }; buffered (recent) events count.
        m.add_method(
            "wait_event",
            |lua, t, (name, args): (String, mlua::MultiValue)| {
                let mut timeout = ms(30_000.0);
                let mut pred: Option<mlua::Function> = None;
                for a in args {
                    match a {
                        Value::Integer(i) => timeout = ms(i as f64),
                        Value::Number(n) => timeout = ms(n),
                        Value::Function(f) => pred = Some(f),
                        Value::Table(o) => {
                            if let Some(v) = o
                                .get::<Option<f64>>("timeout_ms")?
                                .or(o.get::<Option<f64>>("timeout")?)
                            {
                                timeout = ms(v);
                            }
                            if let Some(f) = o.get::<Option<mlua::Function>>("predicate")? {
                                pred = Some(f);
                            }
                        }
                        Value::Nil => {}
                        other => {
                            return Err(err(format!(
                                "wait_event: unexpected {} argument",
                                other.type_name()
                            )))
                        }
                    }
                }
                let ev = t.0.wait_event(&name, timeout, &mut |params| match &pred {
                    Some(f) => to_lua(lua, params)
                        .and_then(|p| f.call::<bool>(p))
                        .map_err(|e| error::Error::other(e.to_string())),
                    None => Ok(true),
                })?;
                let out = lua.create_table()?;
                out.set("method", ev.method)?;
                out.set("params", to_lua(lua, &ev.params)?)?;
                Ok(out)
            },
        );
        m.add_method("clear_events", |_, t, name: Option<String>| {
            t.0.clear_events(name.as_deref());
            Ok(())
        });
        // Cooperative sleep: CDP events keep being processed while waiting.
        m.add_method("sleep", |_, t, v: f64| t.0.sleep(ms(v)).map_err(Into::into));
        // Fall back to Lua-defined helpers (`rpa.Page`), so scripts can extend pages.
        m.add_meta_method("__index", |lua, _, key: Value| {
            let ext: Table = lua.named_registry_value("rpa.Page")?;
            ext.get::<Value>(key)
        });

        m.add_method("locator", |_, t, sel: String| Ok(t.loc(sel)));
        // page:frame_locator('iframe[name="filter"]'):get_by_role("button", { name = "Clear" }):click()
        m.add_method("frame_locator", |_, t, sel: String| {
            Ok(FrameLocator {
                page: t.0.clone(),
                owner: sel,
            })
        });
        m.add_method("get_by_text", |_, t, (s, o): (String, Option<Table>)| {
            Ok(t.loc(by_text(&s, &o)?))
        });
        m.add_method("get_by_label", |_, t, (s, o): (String, Option<Table>)| {
            Ok(t.loc(by_label(&s, &o)?))
        });
        m.add_method("get_by_role", |_, t, (s, o): (String, Option<Table>)| {
            Ok(t.loc(by_role(&s, &o)?))
        });
        m.add_method(
            "get_by_placeholder",
            |_, t, (s, o): (String, Option<Table>)| Ok(t.loc(by_placeholder(&s, &o)?)),
        );
        m.add_method(
            "get_by_test_id",
            |_, t, s: String| Ok(t.loc(by_test_id(&s))),
        );

        // Shortcuts, as in Playwright: page:click(sel) == page:locator(sel):click().
        m.add_method("click", |_, t, (sel, o): (String, Option<Table>)| {
            t.0.click(&sel, timeout_of(&t.0, &o)?, &click_opts(&o, 1, false)?)
                .map_err(Into::into)
        });
        m.add_method(
            "fill",
            |_, t, (sel, text, o): (String, String, Option<Table>)| {
                t.0.fill(&sel, &text, timeout_of(&t.0, &o)?)
                    .map_err(Into::into)
            },
        );
        m.add_method("clear", |_, t, (sel, o): (String, Option<Table>)| {
            t.0.fill(&sel, "", timeout_of(&t.0, &o)?)
                .map_err(Into::into)
        });
        m.add_method(
            "select_option",
            |_, t, (sel, spec, o): (String, Value, Option<Table>)| {
                t.0.select_option(&sel, &select_specs(&spec)?, timeout_of(&t.0, &o)?)
                    .map_err(Into::into)
            },
        );
        m.add_method(
            "wait_for_selector",
            |_, t, (sel, o): (String, Option<Table>)| {
                let state = opt_str(&o, "state")?.unwrap_or_else(|| "visible".into());
                t.0.wait_for(&sel, &state, timeout_of(&t.0, &o)?)?;
                Ok(t.loc(sel))
            },
        );
        // Press a key on whatever has focus.
        m.add_method("press", |_, t, key: String| {
            t.0.press_key(&key).map_err(Into::into)
        });
    }
}

// ---- Browser context ----------------------------------------------------------

struct ContextUd {
    browser: browser::Shared,
    id: String,
}

impl UserData for ContextUd {
    fn add_fields<F: mlua::UserDataFields<Self>>(f: &mut F) {
        f.add_field_method_get("id", |_, t| Ok(t.id.clone()));
    }
    fn add_methods<M: UserDataMethods<Self>>(m: &mut M) {
        m.add_method("new_page", |_, t, ()| {
            Ok(PageUd(browser::new_page_in(&t.browser, Some(&t.id))?))
        });
        // Closes the context and every page in it.
        m.add_method("close", |_, t, ()| {
            t.browser
                .borrow_mut()
                .call(
                    "Target.disposeBrowserContext",
                    json!({ "browserContextId": t.id }),
                )
                .map(|_| ())
                .map_err(mlua::Error::from)
        });
    }
}

// ---- Browser ---------------------------------------------------------------

struct BrowserUd(browser::Shared);

impl UserData for BrowserUd {
    fn add_methods<M: UserDataMethods<Self>>(m: &mut M) {
        m.add_method("new_page", |_, t, ()| Ok(PageUd(browser::new_page(&t.0)?)));
        m.add_method("pages", |lua, t, ()| {
            let out = lua.create_table()?;
            for p in browser::pages(&t.0)? {
                out.push(PageUd(p))?;
            }
            Ok(out)
        });
        // The first open tab, or a new one if there is none.
        m.add_method("page", |_, t, ()| {
            let mut pages = browser::pages(&t.0)?;
            Ok(PageUd(if pages.is_empty() {
                browser::new_page(&t.0)?
            } else {
                pages.remove(0)
            }))
        });
        // Browser-level raw CDP command.
        m.add_method("call", |lua, t, (method, params): (String, Value)| {
            let r = t.0.borrow_mut().call(&method, to_json(lua, params)?)?;
            to_lua(lua, &r)
        });
        m.add_method("sleep", |_, t, v: f64| {
            t.0.borrow_mut().conn.pump(ms(v)).map_err(mlua::Error::from)
        });
        // Isolated session (own cookies/storage), like an incognito window.
        m.add_method("new_context", |_, t, ()| {
            let r = t.0.borrow_mut().call(
                "Target.createBrowserContext",
                json!({ "disposeOnDetach": false }),
            )?;
            let id = r["browserContextId"]
                .as_str()
                .ok_or_else(|| err("createBrowserContext returned no id"))?
                .to_string();
            Ok(ContextUd {
                browser: t.0.clone(),
                id,
            })
        });
        m.add_method("version", |_, t, ()| {
            t.0.borrow_mut().version().map_err(mlua::Error::from)
        });
        // Launched browsers are shut down; attached browsers are just disconnected.
        m.add_method("close", |_, t, ()| {
            t.0.borrow_mut().close();
            Ok(())
        });
    }
}

// ---- module ------------------------------------------------------------------

/// Exported entry point for `require "rpa"`: verify the interpreter first, then run mlua's
/// generated `luaopen_rpa_impl`. (See `hostcheck.rs` for why.)
///
/// # Safety
/// Called by Lua with a valid state.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn luaopen_rpa(state: *mut mlua::lua_State) -> std::os::raw::c_int {
    if let Some(msg) = hostcheck::mismatch(state) {
        return hostcheck::raise(state, &msg);
    }
    luaopen_rpa_impl(state)
}

#[mlua::lua_module(name = "rpa_impl")]
fn rpa(lua: &Lua) -> Result<Table> {
    interrupt::install();
    let m = lua.create_table()?;
    m.set("_VERSION", env!("CARGO_PKG_VERSION"))?;

    // rpa.now() -> monotonic milliseconds (os.clock is CPU time: useless for waits).
    m.set("now", lua.create_function(|_, ()| Ok(now_ms()))?)?;
    // rpa.sleep(ms): plain sleep. Prefer page:sleep / browser:sleep while a page is live.
    m.set(
        "sleep",
        lua.create_function(|_, v: f64| interrupt::sleep(ms(v)).map_err(err))?,
    )?;

    // rpa.pause([message]) -> the line typed. Blocks until the person presses Enter, e.g. to
    // finish a login by hand in the visible browser and then resume the automation.
    m.set(
        "pause",
        lua.create_function(|_, msg: Option<String>| {
            pause::wait_for_enter(
                msg.as_deref()
                    .unwrap_or("Press Enter to continue the automation... "),
            )
            .map_err(err)
        })?,
    )?;

    // rpa.Page: methods written in Lua (embedded lua/page.lua). Add your own:
    //   function rpa.Page:my_helper() ... end
    let page_ext = lua.create_table()?;
    lua.set_named_registry_value("rpa.Page", page_ext.clone())?;
    m.set("Page", page_ext)?;
    lua.globals().set("__rpa_module", m.clone())?;
    lua.load(include_str!("../lua/page.lua"))
        .set_name("=rpa/page.lua")
        .exec()?;
    lua.globals().set("__rpa_module", Value::Nil)?;

    // rpa.connect("http://127.0.0.1:9222") | "127.0.0.1:9222" | 9222 | "ws://..."
    m.set(
        "connect",
        lua.create_function(|_, endpoint: Value| {
            let e = match endpoint {
                Value::String(s) => s.to_string_lossy().to_string(),
                Value::Integer(i) => i.to_string(),
                Value::Number(n) => (n as i64).to_string(),
                other => {
                    return Err(err(format!(
                        "endpoint must be a string or port, got {}",
                        other.type_name()
                    )))
                }
            };
            Ok(BrowserUd(browser::Browser::attach(&e)?))
        })?,
    )?;

    // rpa.launch{ executable=, headless=true, no_sandbox=false, user_data_dir=, args={}, timeout=30000 }
    m.set(
        "launch",
        lua.create_function(|_, o: Option<Table>| {
            let args = match &o {
                Some(t) => t.get::<Option<Vec<String>>>("args")?.unwrap_or_default(),
                None => Vec::new(),
            };
            let env_no_sandbox =
                std::env::var("RPA_NO_SANDBOX").is_ok_and(|v| !v.is_empty() && v != "0");
            let opts = chrome::LaunchOptions {
                executable: opt_str(&o, "executable")?.map(PathBuf::from),
                headless: opt_bool(&o, "headless")?.unwrap_or(true),
                no_sandbox: opt_bool(&o, "no_sandbox")?.unwrap_or(env_no_sandbox),
                user_data_dir: opt_str(&o, "user_data_dir")?.map(PathBuf::from),
                args,
                timeout: ms(opt_f64(&o, "timeout")?.unwrap_or(30_000.0)),
            };
            Ok(BrowserUd(browser::Browser::launch(&opts)?))
        })?,
    )?;

    // rpa.find_chrome() -> path | nil
    m.set(
        "find_chrome",
        lua.create_function(
            |_, ()| Ok(chrome::find_executable().map(|p| p.display().to_string())),
        )?,
    )?;
    Ok(m)
}
