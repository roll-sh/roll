"""What phpMyAdmin's pages say, as text to compare: pma_text.py DIRECTORY (of php/pma.sh's answers)."""
import html, json, os, re, sys
for name in sorted(os.listdir(sys.argv[1])):
    raw = open(os.path.join(sys.argv[1], name), encoding="utf8", errors="replace").read()
    try: page = json.loads(raw)
    except ValueError: page = {"message": raw}
    text = "\n".join(str(page.get(k, "")) for k in ("error", "message", "sql_query") if page.get(k)) + ("" if page.get("success", True) else "\nSUCCESS IS FALSE")
    text = re.sub(r"(?is)<(script|style|select)\b.*?</\1>", " ", text)
    text = html.unescape(re.sub(r"(?s)<[^>]*>", "\n", text))
    # What is another each time: tokens, times, durations, the machine.
    text = re.sub(r"\b[0-9a-f]{16,}\b", "TOKEN", text)
    text = re.sub(r"\d+\.\d+ seconds", "N seconds", text)
    text = re.sub(r"[A-Z][a-z]{2} \d{1,2}, \d{4} at \d\d:\d\d [AP]M|\d{4}-\d\d-\d\d \d\d:\d\d(:\d\d)?", "TIME", text)
    lines = [l for l in (re.sub(r"\s+", " ", l).strip() for l in text.split("\n")) if l]
    print(f"===== {name}"); print("\n".join(lines))
