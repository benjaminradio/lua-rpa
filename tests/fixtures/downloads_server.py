"""Tiny server for tests/downloads.lua: python3 downloads_server.py PORT"""
import sys, time
from http.server import BaseHTTPRequestHandler, HTTPServer

PAGE = b"""<!doctype html><title>dl</title>
<a id=csv href="/report.csv">Export CSV</a>
<a id=slow href="/slow.bin">Slow</a>
<iframe name=inner src="/inner.html" style="width:300px;height:80px"></iframe>"""
INNER = b"""<!doctype html><a href="/report.csv">Inner export</a>"""

class H(BaseHTTPRequestHandler):
    def log_message(self, *a): pass
    def send(self, body, ctype="text/html", extra=None, slow=False):
        self.send_response(200)
        self.send_header("Content-Type", ctype)
        self.send_header("Content-Length", str(len(body)))
        for k, v in (extra or {}).items(): self.send_header(k, v)
        self.end_headers()
        if slow:
            h = len(body) // 2; self.wfile.write(body[:h]); self.wfile.flush(); time.sleep(1.5); self.wfile.write(body[h:])
        else:
            self.wfile.write(body)
    def do_GET(self):
        if self.path == "/page.html": self.send(PAGE)
        elif self.path == "/inner.html": self.send(INNER)
        elif self.path == "/report.csv":
            self.send(b"a,b\n1,2\n", "text/csv", {"Content-Disposition": 'attachment; filename="report 1.csv"'})
        elif self.path == "/slow.bin":
            self.send(b"0123456789" * 1000, "application/octet-stream",
                      {"Content-Disposition": 'attachment; filename="slow.bin"'}, slow=True)
        else:
            self.send_response(404); self.end_headers()

HTTPServer(("127.0.0.1", int(sys.argv[1])), H).serve_forever()
