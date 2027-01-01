#!/usr/bin/env python3
"""zoneinfo.py <zoneinfo directory> <version>: packs a compiled tz database into src/types/tz/zoneinfo.bin.zst, and prints the zones that differ from
those packed before.

A new release of the tz database (https://www.iana.org/time-zones; public domain) needs this and nothing else. The directory is the one of the PostgreSQL
image the engine is compared with, once that has the release (Alpine's tzdata, compiled by `zic -b fat`):

    docker run --rm postgres:18-alpine sh -c 'apk info tzdata | head -1 >&2; tar -C /usr/share -cf - zoneinfo' | tar -xf -
    crates/pg-engine/tools/zoneinfo.py zoneinfo 2026f

Then the tests in src/types/tz, and a word in the release notes: an index or a stored generated column over `AT TIME ZONE` of a zone that changed has the
values of the old rules until REINDEX, as in PostgreSQL."""
import os, struct, subprocess, sys

OUT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "../src/types/tz/zoneinfo.bin.zst")


def without_v1(b):
    """A TZif file with an empty first block: readers of version 2 on skip it."""
    isut, isstd, leap, time, types, chars = struct.unpack(">6l", b[20:44])
    return b[:20] + bytes(24) + b[44 + time * 5 + types * 6 + chars + leap * 8 + isstd + isut:]


def unpack(raw):
    at, names, blobs = 10, [], []
    for _ in range(struct.unpack_from("<I", raw, 6)[0]):
        n, = struct.unpack_from("<H", raw, at)
        names.append((raw[at + 2:at + 2 + n].decode(), struct.unpack_from("<I", raw, at + 2 + n)[0]))
        at += n + 6
    count, at = struct.unpack_from("<I", raw, at)[0], at + 4
    for _ in range(count):
        n, = struct.unpack_from("<I", raw, at)
        blobs.append(raw[at + 4:at + 4 + n])
        at += n + 4
    return {name: blobs[i] for name, i in names}


def main(zones, version):
    found = {}
    for top, _, files in os.walk(zones):
        for f in files:
            with open(os.path.join(top, f), "rb") as h:
                b = h.read()
            if b[:4] == b"TZif":
                found[os.path.relpath(os.path.join(top, f), zones)] = without_v1(b)
    blobs, names = {}, bytearray()
    for name in sorted(found):
        i = blobs.setdefault(found[name], len(blobs))
        names += struct.pack("<H", len(name)) + name.encode() + struct.pack("<I", i)
    raw = b"PGTZ1\n" + struct.pack("<I", len(found)) + names + struct.pack("<I", len(blobs)) + b"".join(struct.pack("<I", len(b)) + b for b in blobs)
    before = unpack(subprocess.run(["zstd", "-dc", OUT], stdout=subprocess.PIPE, check=True).stdout)
    assert unpack(raw) == found
    with open(OUT, "wb") as h:
        h.write(subprocess.run(["zstd", "-19", "-c"], input=raw, stdout=subprocess.PIPE, check=True).stdout)
    print(f"{version}: {len(found)} names, {len(blobs)} zones, {len(raw)} bytes")
    for what, which in (("new", found.keys() - before.keys()), ("gone", before.keys() - found.keys()), ("changed", {n for n in found.keys() & before.keys() if found[n] != before[n]})):
        print(f"{what}: {', '.join(sorted(which)) or 'none'}")


if __name__ == "__main__":
    main(sys.argv[1], sys.argv[2])
