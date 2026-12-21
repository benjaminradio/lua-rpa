//! Finding, launching and discovering Chrome.

use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::error::{Error, Result};

/// GET http://host:port/path and parse the JSON body. (Chrome's discovery
/// endpoint is plain HTTP on loopback; no HTTP client dependency needed.)
fn http_get_json(host: &str, path: &str) -> Result<Value> {
    let mut s = TcpStream::connect(host).map_err(|e| {
        Error::other(format!(
            "cannot connect to {host}: {e} (is Chrome running with --remote-debugging-port?)"
        ))
    })?;
    let _ = s.set_read_timeout(Some(Duration::from_secs(10)));
    write!(
        s,
        "GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n"
    )
    .map_err(|e| Error::other(e.to_string()))?;
    // Chrome keeps the socket open regardless of "Connection: close", so read
    // the headers and then exactly Content-Length bytes (never to EOF).
    let mut raw = Vec::new();
    let mut buf = [0u8; 4096];
    let (head_end, len) = loop {
        let n = s
            .read(&mut buf)
            .map_err(|e| Error::other(format!("reading {host}{path}: {e}")))?;
        if n == 0 {
            return Err(Error::other(format!(
                "{host}{path}: connection closed early"
            )));
        }
        raw.extend_from_slice(&buf[..n]);
        if let Some(i) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&raw[..i]).to_ascii_lowercase();
            let len = head
                .lines()
                .find_map(|l| {
                    l.strip_prefix("content-length:")
                        .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                })
                .unwrap_or(0);
            break (i + 4, len);
        }
    };
    while raw.len() < head_end + len {
        let n = s
            .read(&mut buf)
            .map_err(|e| Error::other(format!("reading {host}{path}: {e}")))?;
        if n == 0 {
            break;
        }
        raw.extend_from_slice(&buf[..n]);
    }
    let text = String::from_utf8_lossy(&raw);
    let head = &text[..head_end.min(text.len())];
    let body = &text[head_end.min(text.len())..];
    if !head.starts_with("HTTP/1.1 200") && !head.starts_with("HTTP/1.0 200") {
        return Err(Error::other(format!(
            "{host}{path}: {}",
            head.lines().next().unwrap_or("")
        )));
    }
    serde_json::from_str(body.trim())
        .map_err(|e| Error::other(format!("bad JSON from {host}{path}: {e}")))
}

/// Turn whatever the user gave us into a browser WebSocket URL.
/// Accepts `ws://…`, `http://host:port`, `host:port`, or a bare port number.
pub fn resolve_endpoint(endpoint: &str) -> Result<String> {
    let e = endpoint.trim();
    if e.starts_with("ws://") {
        return Ok(e.to_string());
    }
    let host = e.strip_prefix("http://").unwrap_or(e).trim_end_matches('/');
    let host = if host.chars().all(|c| c.is_ascii_digit()) {
        format!("127.0.0.1:{host}")
    } else {
        host.to_string()
    };
    let v = http_get_json(&host, "/json/version")?;
    v["webSocketDebuggerUrl"]
        .as_str()
        .map(str::to_string)
        .ok_or_else(|| Error::other(format!("{host} did not report a webSocketDebuggerUrl")))
}

pub fn find_executable() -> Option<PathBuf> {
    for var in ["RPA_CHROME", "CHROME", "CHROME_PATH"] {
        if let Ok(p) = std::env::var(var) {
            if !p.is_empty() {
                return Some(PathBuf::from(p));
            }
        }
    }
    let fixed = [
        "/usr/bin/google-chrome",
        "/usr/bin/google-chrome-stable",
        "/usr/bin/chromium",
        "/usr/bin/chromium-browser",
        "/snap/bin/chromium",
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        "/Applications/Chromium.app/Contents/MacOS/Chromium",
        r"C:\Program Files\Google\Chrome\Application\chrome.exe",
        r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
        r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
    ];
    for p in fixed {
        if Path::new(p).exists() {
            return Some(PathBuf::from(p));
        }
    }
    if let Ok(path) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path) {
            for name in [
                "google-chrome",
                "chromium",
                "chromium-browser",
                "chrome",
                "chrome.exe",
            ] {
                let p = dir.join(name);
                if p.is_file() {
                    return Some(p);
                }
            }
        }
    }
    None
}

pub struct LaunchOptions {
    pub executable: Option<PathBuf>,
    pub headless: bool,
    pub no_sandbox: bool,
    pub user_data_dir: Option<PathBuf>,
    pub args: Vec<String>,
    pub timeout: Duration,
}

pub struct Launched {
    pub child: Child,
    pub ws_url: String,
    /// Profile directory we created (and must delete); `None` if user-supplied.
    pub temp_dir: Option<PathBuf>,
}

pub fn launch(o: &LaunchOptions) -> Result<Launched> {
    let exe = o
        .executable
        .clone()
        .or_else(find_executable)
        .ok_or_else(|| {
            Error::other("Chrome not found; pass { executable = ... } or set RPA_CHROME")
        })?;
    let (dir, temp_dir) = match &o.user_data_dir {
        Some(d) => (d.clone(), None),
        None => {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.subsec_nanos())
                .unwrap_or(0);
            let d = std::env::temp_dir().join(format!("rpa-{}-{nanos}", std::process::id()));
            (d.clone(), Some(d))
        }
    };
    fs::create_dir_all(&dir)
        .map_err(|e| Error::other(format!("cannot create profile dir {}: {e}", dir.display())))?;
    let _ = fs::remove_file(dir.join("DevToolsActivePort"));

    let mut cmd = Command::new(&exe);
    cmd.arg("--remote-debugging-port=0")
        .arg(format!("--user-data-dir={}", dir.display()))
        .args([
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-background-networking",
            "--disable-background-timer-throttling",
            "--disable-backgrounding-occluded-windows",
            "--disable-renderer-backgrounding",
            "--disable-popup-blocking",
            "--disable-default-apps",
            "--disable-extensions",
            "--password-store=basic",
            "--use-mock-keychain",
        ]);
    if o.headless {
        cmd.arg("--headless=new");
    }
    if o.no_sandbox {
        cmd.arg("--no-sandbox");
    }
    cmd.args(&o.args)
        .arg("about:blank")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = cmd
        .spawn()
        .map_err(|e| Error::other(format!("cannot start {}: {e}", exe.display())))?;

    // Chrome writes "<port>\n<browser ws path>" here once the debugger is up.
    let deadline = Instant::now() + o.timeout;
    let port_file = dir.join("DevToolsActivePort");
    loop {
        if let Ok(text) = fs::read_to_string(&port_file) {
            let mut lines = text.lines();
            if let (Some(port), Some(path)) = (lines.next(), lines.next()) {
                return Ok(Launched {
                    child,
                    ws_url: format!("ws://127.0.0.1:{}{}", port.trim(), path.trim()),
                    temp_dir,
                });
            }
        }
        if let Ok(Some(status)) = child.try_wait() {
            cleanup(&temp_dir);
            return Err(Error::other(format!(
                "Chrome exited during startup ({status}); as root/in containers try {{ no_sandbox = true }}"
            )));
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            cleanup(&temp_dir);
            return Err(Error::timeout("timed out waiting for Chrome to start"));
        }
        if let Err(e) = crate::interrupt::check() {
            let _ = child.kill();
            let _ = child.wait();
            cleanup(&temp_dir);
            return Err(e);
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

pub fn cleanup(dir: &Option<PathBuf>) {
    if let Some(d) = dir {
        let _ = fs::remove_dir_all(d);
    }
}
