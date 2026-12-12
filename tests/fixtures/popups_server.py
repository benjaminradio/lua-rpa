"""Server for tests/popups.lua: python3 popups_server.py PORT"""
import sys, time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

MAIN = b"""<!doctype html><title>main</title>
<button id=open onclick="window.open('/child.html', '_blank')">Open</button>
<a id=blank href="/child.html" target="_blank">Blank link</a>
<a id=noopener href="/child.html" target="_blank" rel="noopener">Noopener link</a>
<button id=empty onclick="window.open('')">Empty</button>
<a id=same href="/child.html">Same tab</a>
<button id=none onclick="void 0">Nothing</button>"""
CHILD = b"""<!doctype html><title>child</title>
<h1>Child</h1><button id=ping onclick="document.title='pinged'">Ping</button>
<a id=csv href="/report.csv">CSV</a>
<script src="/slow.js"></script>"""
HANG = b"""<!doctype html><title>hang</title><script src="/hang.js"></script>"""

class H(BaseHTTPRequestHandler):
    def log_message(self, *a): pass
    def send(self, body, ctype="text/html", extra=None):
        self.send_response(200)
        self.send_header("Content-Type", ctype)
        self.send_header("Content-Length", str(len(body)))
        for k, v in (extra or {}).items(): self.send_header(k, v)
        self.end_headers(); self.wfile.write(body)
    def do_GET(self):
        p = self.path
        if p == "/main.html": self.send(MAIN)
        elif p == "/child.html": self.send(CHILD)
        elif p == "/hang.html": self.send(HANG)
        elif p == "/slow.js":
            time.sleep(0.8); self.send(b"document.title='child loaded'", "text/javascript")
        elif p == "/hang.js":
            time.sleep(4); self.send(b"", "text/javascript")
        elif p == "/report.csv":
            self.send(b"a,b\n", "text/csv", {"Content-Disposition": 'attachment; filename="p.csv"'})
        else:
            self.send_response(404); self.end_headers()

ThreadingHTTPServer(("127.0.0.1", int(sys.argv[1])), H).serve_forever()
