"""rpa.pause on a real terminal: keystrokes typed BEFORE the prompt must not answer it, and the
call must block until a fresh line arrives.  Usage: python3 tests/pause_tty.py LUA CPATH_PATTERN"""
import os, pty, select, sys, time

lua, cpath = sys.argv[1], sys.argv[2]
code = ('package.cpath=%r..";"..package.cpath; local rpa=require("rpa"); '
        'io.write("ready\\n"); io.flush(); local t=os.clock(); '
        'local line=rpa.pause("P> "); print("LINE=["..line.."]")') % cpath
pid, fd = pty.fork()
if pid == 0:
    os.execvp(lua, [lua, "-e", code])
buf = b""
def pump(seconds):
    global buf
    end = time.time() + seconds
    while time.time() < end:
        r, _, _ = select.select([fd], [], [], 0.05)
        if r:
            try: buf += os.read(fd, 4096)
            except OSError: return

os.write(fd, b"\n\n")          # stale keystrokes typed before the prompt appears
pump(1.2)
if b"LINE=" in buf:
    print("FAIL: pause returned immediately on stale input:", buf); sys.exit(1)
os.write(fd, b"proceed\n")     # the real answer
pump(1.0)
if b"LINE=[proceed]" not in buf:
    print("FAIL: expected LINE=[proceed], got:", buf); sys.exit(1)
print("ok: pause blocks on a terminal and ignores stale input")
