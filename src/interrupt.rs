//! Ctrl+C handling.
//!
//! Every call into this module blocks until it finishes, so while the script is waiting on the
//! browser a Ctrl+C would otherwise be noticed only when the call returns (Windows), or surface as
//! a confusing "connection lost" error from an interrupted socket read (Unix) that a `pcall` can
//! swallow while the script carries on.
//!
//! Instead a handler records the interrupt in a flag; every wait (socket reads, sleeps, browser
//! start-up, `rpa.pause`) checks it every ~100 ms and fails with `interrupted (Ctrl+C)`. The flag
//! is sticky: once set, every later call into rpa fails the same way, so wrapping the automation
//! in `pcall` cannot make it continue. A launched browser is closed straight away.
//!
//! The handler chains to whatever was installed before it (the standalone `lua` interpreter
//! installs one that raises "interrupted!"), and when nothing was installed it leaves the default
//! behaviour (the process ends) alone.

use crate::error::Error;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Once;
use std::time::Duration;

static FLAG: AtomicBool = AtomicBool::new(false);
static PREVIOUS: AtomicUsize = AtomicUsize::new(0);
static INSTALL: Once = Once::new();

/// How often a blocking wait looks at the flag.
pub const SLICE: Duration = Duration::from_millis(100);

pub fn is_set() -> bool {
    FLAG.load(Ordering::SeqCst)
}

/// `Err` once the user has pressed Ctrl+C.
pub fn check() -> Result<(), Error> {
    if is_set() {
        Err(Error::other(
            "interrupted (Ctrl+C): the automation was stopped",
        ))
    } else {
        Ok(())
    }
}

/// Sleep for `d`, waking early (with an error) on Ctrl+C.
pub fn sleep(d: Duration) -> Result<(), Error> {
    let end = std::time::Instant::now() + d;
    loop {
        check()?;
        let left = end.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            return Ok(());
        }
        std::thread::sleep(left.min(SLICE));
    }
}

pub fn install() {
    INSTALL.call_once(imp::install);
}

#[cfg(unix)]
mod imp {
    use super::*;
    use std::os::raw::c_int;

    extern "C" {
        fn signal(sig: c_int, handler: usize) -> usize;
    }
    const SIGINT: c_int = 2;
    const SIG_DFL: usize = 0;
    const SIG_IGN: usize = 1;

    extern "C" fn on_sigint(sig: c_int) {
        FLAG.store(true, Ordering::SeqCst);
        let prev = PREVIOUS.load(Ordering::SeqCst);
        if prev > SIG_IGN {
            // SAFETY: `prev` came from `signal` and is a handler with this signature.
            let f: extern "C" fn(c_int) = unsafe { std::mem::transmute(prev) };
            f(sig);
        }
    }

    pub fn install() {
        unsafe {
            let prev = signal(SIGINT, SIG_DFL);
            // Default action (end the process) or "ignored" (background job): leave both alone.
            if prev <= SIG_IGN {
                signal(SIGINT, prev);
                return;
            }
            PREVIOUS.store(prev, Ordering::SeqCst);
            signal(SIGINT, on_sigint as *const () as usize);
        }
    }
}

#[cfg(windows)]
mod imp {
    use super::*;

    #[link(name = "kernel32")]
    extern "system" {
        fn SetConsoleCtrlHandler(
            handler: Option<unsafe extern "system" fn(u32) -> i32>,
            add: i32,
        ) -> i32;
    }
    const CTRL_C_EVENT: u32 = 0;
    const CTRL_BREAK_EVENT: u32 = 1;

    unsafe extern "system" fn on_ctrl(kind: u32) -> i32 {
        if kind == CTRL_C_EVENT || kind == CTRL_BREAK_EVENT {
            FLAG.store(true, Ordering::SeqCst);
        }
        // FALSE: let the next handler run (the interpreter's, or the default that ends the process).
        0
    }

    pub fn install() {
        unsafe {
            SetConsoleCtrlHandler(Some(on_ctrl), 1);
        }
    }
}

#[cfg(not(any(unix, windows)))]
mod imp {
    pub fn install() {}
}
