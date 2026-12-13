//! Error type shared by the CDP transport and the automation layer.

use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A deadline passed (navigation, auto-wait, protocol call).
    Timeout,
    /// The browser answered a CDP command with an error. Often transient
    /// (stale node, destroyed context) and therefore retried by auto-wait.
    Protocol,
    /// Page-side JavaScript threw. Not retried (e.g. strict-mode violation).
    Js,
    /// The connection is gone.
    Closed,
    Other,
}

#[derive(Debug, Clone)]
pub struct Error {
    pub kind: Kind,
    pub msg: String,
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn new(kind: Kind, msg: impl Into<String>) -> Self {
        Error {
            kind,
            msg: msg.into(),
        }
    }
    pub fn other(msg: impl Into<String>) -> Self {
        Self::new(Kind::Other, msg)
    }
    pub fn timeout(msg: impl Into<String>) -> Self {
        Self::new(Kind::Timeout, msg)
    }
    /// The execution context a call targeted no longer exists (navigation).
    pub fn is_context_lost(&self) -> bool {
        self.kind == Kind::Protocol
            && (self.msg.contains("Cannot find context with specified id")
                || self.msg.contains("Execution context was destroyed")
                || self.msg.contains("Inspected target navigated or closed"))
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.msg)
    }
}

impl std::error::Error for Error {}

impl From<Error> for mlua::Error {
    fn from(e: Error) -> Self {
        mlua::Error::runtime(e.msg)
    }
}
