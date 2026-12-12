# roll's, written into a stdio MCP server's image by apps_build::mcp_stdio (docs/mcp.md, "stdio
# servers"): after uv installed the server from its hashed requirements, it notes which of them
# PyPI has provenance for (PEP 740: a file's `provenance` in the simple index's JSON, the same
# index uv read), and writes what was installed, for roll's bridge to answer: the requirements,
# whole. Provenance is shown, never required: one that can't be read is unknown.
import concurrent.futures, json, os, re, sys, urllib.request

INDEX_MAX = 32 << 20


def requirements(text):
    for line in re.sub(r"\\[ \t]*\r?\n", " ", text).splitlines():
        line = line.strip()
        if not line or line.startswith(("#", "-")):
            continue
        m = re.match(r"([A-Za-z0-9][A-Za-z0-9._-]*)(?:\[[^\]]*\])?\s*==\s*([^\s;\\]+)", line)
        if m:
            name = re.sub(r"[-_.]+", "-", m.group(1)).lower()
            yield name, m.group(2), set(re.findall(r"--hash=sha256:([0-9a-f]{64})", line))


def provenance(name, hashes):
    req = urllib.request.Request(f"https://pypi.org/simple/{name}/", headers={"Accept": "application/vnd.pypi.simple.v1+json"})
    try:
        with urllib.request.urlopen(req, timeout=30) as r:
            body = r.read(INDEX_MAX + 1)
        if len(body) > INDEX_MAX:
            return None
        files = [f for f in json.loads(body).get("files", []) if (f.get("hashes") or {}).get("sha256") in hashes]
    except Exception:
        return None
    return any(f.get("provenance") for f in files) if files else None


def main(lock_path, out):
    lock = open(lock_path, encoding="utf-8").read()
    reqs = list(requirements(lock))
    with concurrent.futures.ThreadPoolExecutor(8) as pool:
        found = list(pool.map(lambda r: provenance(r[0], r[2]), reqs))
    os.makedirs(os.path.dirname(out), exist_ok=True)
    with open(out, "w", encoding="utf-8") as f:
        json.dump({"manager": "pypi", "lock": lock, "provenance": {f"{n}@{v}": p for (n, v, _), p in zip(reqs, found)}}, f)


if __name__ == "__main__":
    main(sys.argv[1], sys.argv[2])
