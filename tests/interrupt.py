#!/usr/bin/env python3
"""Ctrl+C stops the automation (Unix).  Usage: python3 tests/interrupt.py LUA CPATH

Runs a script that waits inside pcall (which used to swallow the interruption), sends SIGINT to
the Lua process only (not to Chrome), and checks that: the script ends promptly, says it was
interrupted, never runs the code after the wait, and leaves no browser behind.
"""
import os, signal, subprocess, sys, tempfile, time

lua, cpath = sys.argv[1], sys.argv[2]
passed = 0

def check(cond, msg):
    global passed
    if not cond:
        print("FAIL:", msg); sys.exit(1)
    passed += 1

def chrome_children(ppid):
    out = subprocess.run(["pgrep", "-f", "--", "rpa-interrupt-profile"], capture_output=True, text=True).stdout
    return [p for p in out.split() if p.isdigit()]

def run(body, wait_for, label):
    script = f'''
package.cpath = {cpath!r} .. ";" .. package.cpath
local rpa = require "rpa"
{body}
'''
    with tempfile.NamedTemporaryFile("w", suffix=".lua", delete=False) as f:
        f.write(script)
    env = dict(os.environ, RPA_NO_SANDBOX="1")
    p = subprocess.Popen([lua, f.name], stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                         text=True, env=env, bufsize=1)
    # Wait until the script reports it is inside its wait.
    t0 = time.time()
    seen = []
    while time.time() - t0 < 30:
        line = p.stdout.readline()
        if not line:
            break
        seen.append(line)
        if wait_for in line:
            break
    check(any(wait_for in l for l in seen), f"{label}: script reached its wait ({seen})")
    time.sleep(0.5)
    t1 = time.time()
    p.send_signal(signal.SIGINT)      # to the Lua process only, as if Chrome were not in the group
    try:
        rest, _ = p.communicate(timeout=15)
    except subprocess.TimeoutExpired:
        p.kill(); check(False, f"{label}: script did not stop within 15s of Ctrl+C")
    took = time.time() - t1
    check(took < 5, f"{label}: stopped in {took:.1f}s")
    check("interrupted" in rest, f"{label}: message mentions interruption: {rest!r}")
    check("SHOULD-NOT-RUN" not in rest, f"{label}: code after the wait did not run: {rest!r}")
    os.unlink(f.name)
    time.sleep(1)
    return rest

# 1. Long sleep inside pcall, then more automation.
run('''
local b = rpa.launch{ headless = true, args = { "--rpa-interrupt-profile" } }
local p = b:new_page()
print("ready")
local ok, e = pcall(function() p:sleep(60000) end)
print("pcall returned", ok, e)
pcall(function() p:evaluate("1+1") end)   -- keeps failing: the interruption is sticky
print("SHOULD-NOT-RUN" .. tostring(p:evaluate("1+1")))
''', "ready", "sleep in pcall")
check(not chrome_children(0), "no Chrome left behind after Ctrl+C")

# 2. A wait for something that never appears (auto-wait loop).
run('''
local b = rpa.launch{ headless = true, args = { "--rpa-interrupt-profile" } }
local p = b:new_page()
print("ready")
local ok, e = pcall(function() p:wait_for_selector("#never", { timeout = 60000 }) end)
print("pcall returned", ok, e)
print("SHOULD-NOT-RUN" .. tostring(p:evaluate("1+1")))
''', "ready", "auto-wait in pcall")
check(not chrome_children(0), "no Chrome left behind (auto-wait)")

# 3. rpa.sleep without any browser.
run('''
print("ready")
local ok, e = pcall(rpa.sleep, 60000)
print("pcall returned", ok, e)
rpa.sleep(10)
print("SHOULD-NOT-RUN")
''', "ready", "rpa.sleep")
# 4. Ctrl+C while rpa.pause waits at a terminal.
import pty
master, slave = pty.openpty()
with tempfile.NamedTemporaryFile("w", suffix=".lua", delete=False) as f:
    f.write(f'''package.cpath = {cpath!r} .. ";" .. package.cpath
local rpa = require "rpa"
local ok, e = pcall(rpa.pause, "go? ")
print("pcall returned", ok, e)
print("SHOULD-NOT-RUN")
rpa.pause("again? ")
''')
p = subprocess.Popen([lua, f.name], stdin=slave, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
time.sleep(1.0)
p.send_signal(signal.SIGINT)
try:
    rest, _ = p.communicate(timeout=10)
except subprocess.TimeoutExpired:
    p.kill(); check(False, "rpa.pause did not stop on Ctrl+C")
check("interrupted" in rest, f"pause: interrupted message: {rest!r}")
os.unlink(f.name)
print(f"ok: {passed} assertions passed")
