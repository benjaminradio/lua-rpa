//! A browser connection: attached to a running Chrome, or one we launched.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Child;
use std::rc::{Rc, Weak};
use std::time::Duration;

use serde_json::{json, Value};

use crate::cdp::Conn;
use crate::chrome;
use crate::error::{Error, Result};
use crate::page::Page;

pub const CALL_TIMEOUT: Duration = Duration::from_secs(30);

pub struct Browser {
    pub conn: Conn,
    child: Option<Child>,
    temp_dir: Option<PathBuf>,
    pages: HashMap<String, Weak<Page>>,
    closed: bool,
}

pub type Shared = Rc<RefCell<Browser>>;

impl Browser {
    pub fn attach(endpoint: &str) -> Result<Shared> {
        let ws = chrome::resolve_endpoint(endpoint)?;
        Ok(Rc::new(RefCell::new(Browser {
            conn: Conn::connect(&ws)?,
            child: None,
            temp_dir: None,
            pages: HashMap::new(),
            closed: false,
        })))
    }

    pub fn launch(opts: &chrome::LaunchOptions) -> Result<Shared> {
        let launched = chrome::launch(opts)?;
        let mut child = launched.child;
        let conn = match Conn::connect(&launched.ws_url) {
            Ok(c) => c,
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                chrome::cleanup(&launched.temp_dir);
                return Err(e);
            }
        };
        Ok(Rc::new(RefCell::new(Browser {
            conn,
            child: Some(child),
            temp_dir: launched.temp_dir,
            pages: HashMap::new(),
            closed: false,
        })))
    }

    pub fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        if self.closed {
            return Err(Error::other("browser is closed"));
        }
        self.conn.call(None, method, params, CALL_TIMEOUT)
    }

    pub fn close(&mut self) {
        if self.closed {
            return;
        }
        if self.child.is_some() {
            // Ask politely, then insist.
            let _ = self
                .conn
                .call(None, "Browser.close", json!({}), Duration::from_secs(2));
        }
        self.conn.close();
        self.closed = true;
        if let Some(mut c) = self.child.take() {
            for _ in 0..40 {
                if matches!(c.try_wait(), Ok(Some(_))) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            let _ = c.kill();
            let _ = c.wait();
        }
        chrome::cleanup(&self.temp_dir.take());
    }

    pub fn version(&mut self) -> Result<String> {
        let v = self.call("Browser.getVersion", json!({}))?;
        Ok(v["product"].as_str().unwrap_or("unknown").to_string())
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        // An attached browser is left running; a launched one dies with us.
        self.close();
    }
}

/// Existing page targets (tabs), attached lazily and cached.
pub fn pages(b: &Shared) -> Result<Vec<Rc<Page>>> {
    let targets = b.borrow_mut().call("Target.getTargets", json!({}))?;
    let mut out = Vec::new();
    for t in targets["targetInfos"]
        .as_array()
        .cloned()
        .unwrap_or_default()
    {
        if t["type"] != "page" {
            continue;
        }
        let id = t["targetId"].as_str().unwrap_or_default().to_string();
        out.push(page_for_target(b, &id)?);
    }
    Ok(out)
}

pub fn new_page(b: &Shared) -> Result<Rc<Page>> {
    new_page_in(b, None)
}

/// A new tab, optionally inside an isolated browser context.
pub fn new_page_in(b: &Shared, context_id: Option<&str>) -> Result<Rc<Page>> {
    let mut params = json!({ "url": "about:blank" });
    if let Some(c) = context_id {
        params["browserContextId"] = json!(c);
    }
    let r = b.borrow_mut().call("Target.createTarget", params)?;
    let id = r["targetId"]
        .as_str()
        .ok_or_else(|| Error::other("Target.createTarget returned no targetId"))?
        .to_string();
    page_for_target(b, &id)
}

fn page_for_target(b: &Shared, target_id: &str) -> Result<Rc<Page>> {
    if let Some(p) = b.borrow().pages.get(target_id).and_then(Weak::upgrade) {
        return Ok(p);
    }
    let page = Page::attach(b.clone(), target_id)?;
    b.borrow_mut()
        .pages
        .insert(target_id.to_string(), Rc::downgrade(&page));
    Ok(page)
}
