#!/usr/bin/env python3
"""Writes big5_cns.bin.zst: which CNS 11643 character each BIG5 code is, and back, as a PostgreSQL 18.6 server answers it.

  gen_big5.py <a command that runs psql against the server> ...     e.g. gen_big5.py docker exec -i pg psql -U postgres

Every code is asked of the server's own conversions (BIG5 to MULE_INTERNAL and back). The table is not taken
from PostgreSQL's big5.c, which is partly from lv, under the GPL: don't port from it here.

The table: for each BIG5 code 0x8000 to 0xffff its plane (0: none) and the two bytes; then for planes 1 to 4
and each pair of bytes from 0x80 the BIG5 code (0: none), big-endian.
"""
import os
import subprocess
import sys

ASK = r"""create function pg_temp.c(b bytea, f name, t name) returns text language plpgsql as $$
begin return encode(convert(b, f, t), 'hex'); exception when others then return '!' || sqlstate; end $$;
\copy (select encode(b,'hex'), pg_temp.c(b, '%s', '%s') from (select p || set_byte(set_byte('\x0000', 0, h), 1, l) b from (values %s) v(p), generate_series(128, 255) h, generate_series(%d, 255) l) x order by b) to stdout
"""
# MULE_INTERNAL's leading bytes of the planes (pg_wchar.h's LC_CNS11643_n).
PLANES = {"95": 1, "96": 2, "9df6": 3, "9df7": 4, "9df8": 5, "9df9": 6, "9dfa": 7}


def ask(frm, to, first, low):
    values = ", ".join(f"('\\x{p}'::bytea)" for p in first)
    out = subprocess.run([*sys.argv[1:], "-qAtX", "-v", "ON_ERROR_STOP=1"], input=ASK % (frm, to, values, low), capture_output=True, text=True, check=True).stdout
    rows = dict(l.split("\t") for l in out.splitlines())
    other = {w for w in rows.values() if w[0] == "!"} - {"!22P05", "!22021"}
    assert not other, other
    return {b: w for b, w in rows.items() if w[0] != "!"}


there, back = ask("BIG5", "MULE_INTERNAL", [""], 0), ask("MULE_INTERNAL", "BIG5", PLANES, 128)
table = bytearray(3 * 0x8000 + 2 * 4 * 0x4000)
for b, w in there.items():
    i = 3 * (int(b, 16) - 0x8000)
    table[i : i + 3] = bytes([PLANES[w[:-4]]]) + bytes.fromhex(w[-4:])
for b, w in back.items():
    plane, h, l = PLANES[b[:-4]], int(b[-4:-2], 16), int(b[-2:], 16)
    assert plane <= 4 and len(w) == 4
    i = 3 * 0x8000 + 2 * ((plane - 1) * 0x4000 + (h - 0x80) * 0x80 + (l - 0x80))
    table[i : i + 2] = bytes.fromhex(w)
path = os.path.join(os.path.dirname(os.path.abspath(__file__)), "big5_cns.bin.zst")
packed = subprocess.run(["zstd", "-19", "-c"], input=bytes(table), capture_output=True, check=True).stdout
with open(path, "wb") as f:
    f.write(packed)
print(f"{len(there)} codes there, {len(back)} back, {os.path.getsize(path)} bytes")
