# Extracts Playwright's InjectedScript source (the `source5` string literal) from
# playwright-core/lib/coreBundle.js without executing it.
# Usage: python3 -I tools/vendor_injected.py <coreBundle.js> assets/injected.js
# NOTE: the variable name (`source5`) is a bundler artifact and may change between versions.
import sys, re
src, out = sys.argv[1], sys.argv[2]
lines = open(src, encoding="utf-8").read().split("\n")
ln = next(l for l in lines if l.lstrip().startswith("source5 = '"))
body = ln.strip()[len("source5 = '"):]
assert body.endswith("';"), body[-20:]
body = body[:-2]
esc = {"n":"\n","t":"\t","r":"\r","'":"'",'"':'"',"\\":"\\","b":"\b","f":"\f","v":"\v","0":"\0","/":"/"}
o=[];i=0
while i < len(body):
    c = body[i]
    if c != "\\": o.append(c); i+=1; continue
    n = body[i+1]
    if n == "u": o.append(chr(int(body[i+2:i+6],16))); i+=6
    elif n == "x": o.append(chr(int(body[i+2:i+4],16))); i+=4
    elif n in esc: o.append(esc[n]); i+=2
    else: raise SystemExit("unknown escape \\"+n)
open(out,"w",encoding="utf-8").write("".join(o))
print(len("".join(o)))
