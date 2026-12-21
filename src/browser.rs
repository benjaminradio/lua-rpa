//! A browser connection: attached to a running Chrome, or one we launched.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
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

/// One download the browser told us about.
#[derive(Clone)]
pub struct DownloadRec {
    pub guid: String,
    pub url: String,
    pub filename: String,
    pub frame_id: String,
    /// "inProgress" | "completed" | "canceled"
    pub state: String,
    pub seq: u64,
}

#[derive(Default)]
pub struct Downloads {
    /// Where finished files land (named by guid). Created on first use, removed on close.
    pub dir: Option<PathBuf>,
    /// Browser contexts we already enabled download events for.
    enabled: HashSet<String>,
    pub recs: Vec<DownloadRec>,
    pub seq: u64,
}

/// A page target the browser announced (for popups: `opener_id` is the page that opened it).
#[derive(Clone)]
pub struct TargetRec {
    pub seq: u64,
    pub target_id: String,
    pub opener_id: String,
    pub url: String,
}

#[derive(Default)]
pub struct Targets {
    discovering: bool,
    pub created: Vec<TargetRec>,
    pub seq: u64,
}

pub struct Browser {
    pub conn: Conn,
    pub downloads: Downloads,
    pub targets: Targets,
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
            downloads: Downloads::default(),
            targets: Targets::default(),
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
            downloads: Downloads::default(),
            targets: Targets::default(),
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
        if self.child.is_some() && !crate::interrupt::is_set() {
            // Ask politely, then insist (straight to "insist" after Ctrl+C).
            let _ = self
                .conn
                .call(None, "Browser.close", json!({}), Duration::from_secs(2));
        }
        self.conn.close();
        self.closed = true;
        if let Some(mut c) = self.child.take() {
            let tries = if crate::interrupt::is_set() { 0 } else { 40 };
            for _ in 0..tries {
                if matches!(c.try_wait(), Ok(Some(_))) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            let _ = c.kill();
            let _ = c.wait();
        }
        chrome::cleanup(&self.temp_dir.take());
        chrome::cleanup(&self.downloads.dir.take());
    }

    /// Fold browser-level events (downloads) into state.
    pub fn process_events(&mut self) {
        for ev in self.conn.drain("") {
            let p = &ev.params;
            match ev.method.as_str() {
                "Browser.downloadWillBegin" => {
                    self.downloads.seq += 1;
                    let seq = self.downloads.seq;
                    let text = |k: &str| p[k].as_str().unwrap_or_default().to_string();
                    self.downloads.recs.push(DownloadRec {
                        guid: text("guid"),
                        url: text("url"),
                        filename: text("suggestedFilename"),
                        frame_id: text("frameId"),
                        state: "inProgress".into(),
                        seq,
                    });
                    if self.downloads.recs.len() > 200 {
                        self.downloads.recs.remove(0);
                    }
                }
                "Target.targetCreated" if p["targetInfo"]["type"] == "page" => {
                    let t = &p["targetInfo"];
                    let text = |k: &str| t[k].as_str().unwrap_or_default().to_string();
                    self.targets.seq += 1;
                    self.targets.created.push(TargetRec {
                        seq: self.targets.seq,
                        target_id: text("targetId"),
                        opener_id: text("openerId"),
                        url: text("url"),
                    });
                    if self.targets.created.len() > 200 {
                        self.targets.created.remove(0);
                    }
                }
                "Browser.downloadProgress" => {
                    let guid = p["guid"].as_str().unwrap_or_default();
                    let state = p["state"].as_str().unwrap_or_default();
                    if let Some(r) = self.downloads.recs.iter_mut().find(|r| r.guid == guid) {
                        if state != "inProgress" {
                            r.state = state.to_string();
                        }
                    }
                }
                _ => {}
            }
        }
    }

    /// Start receiving `Target.targetCreated` (popups, new tabs).
    pub fn enable_target_events(&mut self) -> Result<()> {
        if !self.targets.discovering {
            self.call("Target.setDiscoverTargets", json!({ "discover": true }))?;
            self.targets.discovering = true;
        }
        Ok(())
    }

    /// Make the browser keep downloads (named by guid) in our directory and
    /// report them, for the given browser context (`""` = the default one).
    pub fn enable_downloads(&mut self, context_id: &str) -> Result<()> {
        if self.downloads.enabled.contains(context_id) {
            return Ok(());
        }
        let dir = match &self.downloads.dir {
            Some(d) => d.clone(),
            None => {
                let nanos = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0);
                let d = std::env::temp_dir().join(format!("rpa-dl-{}-{nanos}", std::process::id()));
                std::fs::create_dir_all(&d)
                    .map_err(|e| Error::other(format!("cannot create {}: {e}", d.display())))?;
                self.downloads.dir = Some(d.clone());
                d
            }
        };
        let mut params = json!({
            "behavior": "allowAndName",
            "downloadPath": dir.display().to_string(),
            "eventsEnabled": true,
        });
        if !context_id.is_empty() {
            params["browserContextId"] = json!(context_id);
        }
        self.call("Browser.setDownloadBehavior", params)?;
        self.downloads.enabled.insert(context_id.to_string());
        Ok(())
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

pub fn page_for_target(b: &Shared, target_id: &str) -> Result<Rc<Page>> {
    if let Some(p) = b.borrow().pages.get(target_id).and_then(Weak::upgrade) {
        return Ok(p);
    }
    let page = Page::attach(b.clone(), target_id)?;
    b.borrow_mut()
        .pages
        .insert(target_id.to_string(), Rc::downgrade(&page));
    Ok(page)
}
