//! `rpa.pause()`: stop the script until the person at the terminal presses Enter.
//!
//! For manual steps in an otherwise automated flow (a login, a CAPTCHA, an approval).
//! Unlike a bare `io.read()` it throws away keystrokes that were typed *before* the prompt
//! (a stray Enter would otherwise answer it instantly), and it refuses to carry on when there
//! is nobody to ask (stdin closed or redirected from an empty source) instead of silently
//! skipping the step.

use std::io::{BufRead, Write};

#[cfg(unix)]
fn discard_pending_input() {
    use std::os::raw::c_int;
    extern "C" {
        fn isatty(fd: c_int) -> c_int;
        fn tcflush(fd: c_int, queue: c_int) -> c_int;
    }
    // TCIFLUSH: discard data received but not read.
    #[cfg(target_os = "linux")]
    const TCIFLUSH: c_int = 0;
    #[cfg(not(target_os = "linux"))]
    const TCIFLUSH: c_int = 1;
    unsafe {
        if isatty(0) == 1 {
            tcflush(0, TCIFLUSH);
        }
    }
}

#[cfg(windows)]
fn discard_pending_input() {
    use std::ffi::c_void;
    #[link(name = "kernel32")]
    extern "system" {
        fn GetStdHandle(which: u32) -> *mut c_void;
        fn FlushConsoleInputBuffer(h: *mut c_void) -> i32;
    }
    const STD_INPUT_HANDLE: u32 = -10i32 as u32;
    unsafe {
        let h = GetStdHandle(STD_INPUT_HANDLE);
        if !h.is_null() && h as isize != -1 {
            // Fails (harmlessly) when stdin is not a console.
            FlushConsoleInputBuffer(h);
        }
    }
}

#[cfg(not(any(unix, windows)))]
fn discard_pending_input() {}

/// Print `prompt`, wait for Enter, return what was typed (without the line break).
pub fn wait_for_enter(prompt: &str) -> Result<String, String> {
    let mut out = std::io::stdout();
    let _ = write!(out, "{prompt}");
    let _ = out.flush();
    discard_pending_input();
    let mut buf = Vec::new();
    match std::io::stdin().lock().read_until(b'\n', &mut buf) {
        Ok(0) => Err("rpa.pause: stdin is closed or not interactive, so there is no one to wait for \
                      (run the script from a terminal, not with input redirected from a file or NUL)"
            .into()),
        Ok(_) => Ok(String::from_utf8_lossy(&buf)
            .trim_end_matches(['\r', '\n'])
            .to_string()),
        Err(e) => Err(format!("rpa.pause: cannot read from stdin: {e}")),
    }
}
