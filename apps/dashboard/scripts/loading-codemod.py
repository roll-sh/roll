#!/usr/bin/env python3
"""Replace a page's or tab's own "Loading …" line with the shared skeleton.

Only an element whose whole content is a loading line is replaced: a <p> or <div> holding
"Loading…" (or "Loading rules…"), shimmering or not. It becomes a <div> with the same classes
around <Connecting shape="lines" rows={2} label="…" />, so the spacing stays and a screen reader
still hears the specific words. Buttons ("Load more"), <option>s and lines that mix in an error
are left alone. Prints each change; `--write` writes them.

    python3 apps/dashboard/scripts/loading-codemod.py apps/dashboard/src/components [--write]
"""
import os
import re
import sys

root = sys.argv[1]
write = "--write" in sys.argv

TEXT = r"((?:Loading|Reading|Looking)(?: [A-Za-z' ]+)?…)"
PATTERNS = [
    # <p className="x"><span className="shimmer">Loading rules…</span></p> (any whitespace)
    re.compile(r'<(p|div) className="([^"]*)">\s*<span className="shimmer">' + TEXT + r"</span>\s*</\1>"),
    # <p className="x">Loading…</p>
    re.compile(r'<(p|div) className="([^"]*)">\s*' + TEXT + r"\s*</\1>"),
    # <div className="shimmer x">Loading members…</div>
    re.compile(r'<(p|div) className="shimmer ([^"]*)">\s*' + TEXT + r"\s*</\1>"),
]


def ui_import(path: str) -> str:
    rel = os.path.relpath(os.path.join(root, "ui"), os.path.dirname(path))
    return rel if rel.startswith(".") else "./" + rel


changed = 0
for dirpath, _, files in os.walk(root):
    for name in files:
        if not name.endswith(".tsx") or ".test." in name:
            continue
        path = os.path.join(dirpath, name)
        src = open(path).read()
        out = src
        n = 0
        for pat in PATTERNS:
            def repl(m):
                global n
                classes = m.group(2).replace("shimmer", "").strip()
                cls = f' className="{classes}"' if classes else ""
                return f'<div{cls}><Connecting shape="lines" rows={{2}} label="{m.group(3)}" /></div>'
            out, k = pat.subn(repl, out)
            n += k
        if not n:
            continue
        # Connecting from components/ui.tsx: add it to an existing import of that file, or a new line.
        spec = ui_import(path)
        imp = re.search(r'import \{([^}]*)\} from "' + re.escape(spec) + r'";', out)
        if imp:
            if not re.search(r"\bConnecting\b", imp.group(1)):
                names = sorted({x.strip() for x in imp.group(1).split(",") if x.strip()} | {"Connecting"}, key=lambda x: x.lower())
                out = out[: imp.start()] + "import { " + ", ".join(names) + ' } from "' + spec + '";' + out[imp.end() :]
        elif not re.search(r"\bConnecting\b", src):
            last = list(re.finditer(r"^import [^\n]*;\n", out, re.M))[-1]
            out = out[: last.end()] + f'import {{ Connecting }} from "{spec}";\n' + out[last.end() :]
        else:
            print("SKIP (Connecting already means something else):", path)
            continue
        changed += n
        print(f"{n:2d}  {os.path.relpath(path, root)}")
        if write:
            open(path, "w").write(out)
print("total", changed, "(written)" if write else "(dry run)")
