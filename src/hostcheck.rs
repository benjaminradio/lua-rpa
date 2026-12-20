//! Refuse to run inside a Lua other than the one this build was made for.
//!
//! A module is bound to one Lua ABI. Loaded into another version (a 5.4 build in a 5.5
//! interpreter) it does not fail cleanly: Lua's internal structures differ, and the process
//! just crashes with no message. This runs before anything touches the Lua state and turns
//! that into an ordinary `require` error.

use std::os::raw::{c_char, c_int};

#[cfg(feature = "lua51")]
const BUILT_FOR: &str = "5.1";
#[cfg(feature = "lua52")]
const BUILT_FOR: &str = "5.2";
#[cfg(feature = "lua53")]
const BUILT_FOR: &str = "5.3";
#[cfg(feature = "lua54")]
const BUILT_FOR: &str = "5.4";
#[cfg(feature = "lua55")]
const BUILT_FOR: &str = "5.5";

/// Lua's `LUA_VERSION_NUM` for this build (only needed where we can ask the host).
#[cfg(all(unix, any(feature = "lua54", feature = "lua55")))]
const BUILT_FOR_NUM: f64 = {
    #[cfg(feature = "lua54")]
    {
        504.0
    }
    #[cfg(feature = "lua55")]
    {
        505.0
    }
};

fn advice(found: &str) -> String {
    format!(
        "rpa was built for Lua {BUILT_FOR} but is running inside {found}. \
         Use the rpa build that matches your interpreter (the rpa-lua{BUILT_FOR}-* assets are for Lua {BUILT_FOR} only)."
    )
}

/// `Some(message)` if the interpreter hosting us is not the Lua version we were built for.
///
/// # Safety
/// `state` must be the `lua_State` that `require` passed to `luaopen_rpa`.
pub unsafe fn mismatch(state: *mut mlua::lua_State) -> Option<String> {
    let _ = state;

    // Unix: Lua's API is resolved from the host process, so `lua_version` is the host's own
    // (a constant in 5.4 and 5.5). Ask it before touching anything else.
    #[cfg(all(unix, any(feature = "lua54", feature = "lua55")))]
    {
        let got = mlua::ffi::lua_version(state);
        if got != BUILT_FOR_NUM {
            let host = match got as i64 {
                501..=505 => format!("Lua 5.{}", got as i64 - 500),
                _ => "a different Lua version".to_string(),
            };
            return Some(advice(&host));
        }
    }

    // Windows: the module imports luaXY.dll by name. If the interpreter is a different
    // version, that DLL still loads (when present) but is a second, unrelated Lua runtime
    // that the interpreter's state does not belong to.
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        extern "system" {
            fn GetModuleHandleA(name: *const c_char) -> *mut std::ffi::c_void;
        }
        let ours = format!("lua{}.dll", BUILT_FOR.replace('.', ""));
        for v in ["51", "52", "53", "54", "55"] {
            let dll = format!("lua{v}.dll");
            if dll == ours {
                continue;
            }
            let name = format!("{dll}\0");
            if !GetModuleHandleA(name.as_ptr() as *const c_char).is_null() {
                return Some(advice(&format!("a process that uses {dll}")));
            }
        }
    }

    None
}

/// The exported entry point `require "rpa"` calls: check the host, then hand over to mlua's.
///
/// # Safety
/// Called by Lua with a valid state.
pub unsafe fn raise(state: *mut mlua::lua_State, msg: &str) -> c_int {
    mlua::ffi::lua_pushlstring(state, msg.as_ptr() as *const c_char, msg.len());
    mlua::ffi::lua_error(state)
}
