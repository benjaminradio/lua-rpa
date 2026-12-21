//! A small, blocking Chrome DevTools Protocol client.
//!
//! One WebSocket, no async runtime. Commands block until their response
//! arrives; any events that show up in the meantime are queued per session
//! and consumed by the page layer. Waiting (`pump`) reads from the socket, so
//! events keep flowing and dialogs keep getting dismissed while we "sleep".

use std::collections::{HashMap, VecDeque};
use std::io::ErrorKind;
use std::net::TcpStream;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tungstenite::{Error as WsError, Message, WebSocket};

use crate::error::{Error, Kind, Result};

#[derive(Clone)]
pub struct Event {
    pub method: String,
    pub params: Value,
}

const MAX_QUEUED_EVENTS: usize = 5000;

pub struct Conn {
    ws: WebSocket<TcpStream>,
    next_id: u64,
    /// Events by session id ("" = browser-level).
    queues: HashMap<String, VecDeque<Event>>,
}

fn is_timeout(e: &WsError) -> bool {
    matches!(e, WsError::Io(io) if matches!(io.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut))
}

impl Conn {
    /// Connect to a `ws://host:port/devtools/browser/<id>` endpoint.
    pub fn connect(ws_url: &str) -> Result<Conn> {
        let rest = ws_url.strip_prefix("ws://").ok_or_else(|| {
            Error::other(format!(
                "unsupported WebSocket URL '{ws_url}' (expected ws://)"
            ))
        })?;
        let host = rest.split('/').next().unwrap_or(rest);
        let stream = TcpStream::connect(host)
            .map_err(|e| Error::other(format!("cannot connect to {host}: {e}")))?;
        let _ = stream.set_nodelay(true);
        let (ws, _) = tungstenite::client(ws_url, stream)
            .map_err(|e| Error::other(format!("WebSocket handshake with {host} failed: {e}")))?;
        Ok(Conn {
            ws,
            next_id: 0,
            queues: HashMap::new(),
        })
    }

    fn write(&mut self, session: Option<&str>, method: &str, params: Value) -> Result<u64> {
        self.next_id += 1;
        let mut msg = json!({ "id": self.next_id, "method": method, "params": params });
        if let Some(s) = session {
            msg["sessionId"] = json!(s);
        }
        crate::interrupt::check()?;
        self.ws.send(Message::text(msg.to_string())).map_err(|e| {
            Error::new(
                Kind::Closed,
                format!("connection to the browser was lost: {e}"),
            )
        })?;
        Ok(self.next_id)
    }

    /// Read at most one message, waiting up to `wait`. `Ok(None)` = nothing arrived.
    fn read(&mut self, wait: Duration) -> Result<Option<Value>> {
        crate::interrupt::check()?;
        // Wake regularly so Ctrl+C is noticed even where a blocked read is not interrupted.
        let wait = wait
            .max(Duration::from_millis(1))
            .min(crate::interrupt::SLICE);
        let _ = self.ws.get_ref().set_read_timeout(Some(wait));
        match self.ws.read() {
            Ok(Message::Text(t)) => serde_json::from_str(t.as_str())
                .map(Some)
                .map_err(|e| Error::other(format!("malformed CDP message: {e}"))),
            Ok(Message::Close(_)) => Err(Error::new(
                Kind::Closed,
                "the browser closed the connection",
            )),
            Ok(_) => Ok(None), // ping/pong/binary
            Err(e) if is_timeout(&e) => Ok(None),
            Err(WsError::Io(io)) if io.kind() == ErrorKind::Interrupted => {
                crate::interrupt::check()?;
                Ok(None)
            }
            Err(WsError::ConnectionClosed | WsError::AlreadyClosed) => Err(Error::new(
                Kind::Closed,
                "the browser closed the connection",
            )),
            Err(e) => Err(Error::new(
                Kind::Closed,
                format!("connection to the browser was lost: {e}"),
            )),
        }
    }

    /// Queue an event, handling the ones that must never be left unanswered.
    fn on_event(&mut self, msg: &Value) {
        let method = msg["method"].as_str().unwrap_or_default().to_string();
        let session = msg["sessionId"].as_str().unwrap_or_default().to_string();
        let params = msg["params"].clone();
        // Like Playwright with no dialog listener: dismiss, so a stray alert()
        // can't freeze the page (beforeunload is accepted so navigation works).
        if method == "Page.javascriptDialogOpening" {
            let accept = params["type"] == "beforeunload";
            let s = (!session.is_empty()).then_some(session.as_str());
            let _ = self.write(
                s,
                "Page.handleJavaScriptDialog",
                json!({ "accept": accept }),
            );
        }
        let q = self.queues.entry(session).or_default();
        // Bounded: a session nobody drains must not grow without limit.
        if q.len() >= MAX_QUEUED_EVENTS {
            q.pop_front();
        }
        q.push_back(Event { method, params });
    }

    fn dispatch(&mut self, msg: Value, awaiting: Option<u64>) -> Option<Result<Value>> {
        if let Some(id) = msg["id"].as_u64() {
            if Some(id) != awaiting {
                return None; // response to a fire-and-forget command
            }
            if let Some(err) = msg.get("error") {
                let text = err["message"].as_str().unwrap_or("unknown error");
                let data = err["data"]
                    .as_str()
                    .map(|d| format!(": {d}"))
                    .unwrap_or_default();
                return Some(Err(Error::new(Kind::Protocol, format!("{text}{data}"))));
            }
            return Some(Ok(msg["result"].clone()));
        }
        if msg.get("method").is_some() {
            self.on_event(&msg);
        }
        None
    }

    /// Send a command and block for its response.
    pub fn call(
        &mut self,
        session: Option<&str>,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value> {
        let id = self.write(session, method, params)?;
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(Error::timeout(format!(
                    "{method}: no response from the browser within {}ms",
                    timeout.as_millis()
                )));
            }
            if let Some(msg) = self.read(left)? {
                if let Some(res) = self.dispatch(msg, Some(id)) {
                    return res;
                }
            }
        }
    }

    /// Process incoming messages for `wait` (a cooperative sleep).
    pub fn pump(&mut self, wait: Duration) -> Result<()> {
        let deadline = Instant::now() + wait;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(());
            }
            if let Some(msg) = self.read(left)? {
                self.dispatch(msg, None);
            }
        }
    }

    /// Take every queued event for a session.
    pub fn drain(&mut self, session: &str) -> Vec<Event> {
        self.queues
            .get_mut(session)
            .map(|q| q.drain(..).collect())
            .unwrap_or_default()
    }

    pub fn close(&mut self) {
        let _ = self.ws.close(None);
        let _ = self.ws.flush();
    }
}
