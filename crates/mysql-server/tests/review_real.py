# What the real server does with a compressed command right behind COM_STMT_CLOSE, and one sent while another runs.
import socket, struct, sys, time, zlib
PORT = int(sys.argv[1])
def rd(s, n):
    b = b""
    while len(b) < n:
        c = s.recv(n - len(b))
        if not c: raise EOFError
        b += c
    return b
def packet(s):
    h = rd(s, 4); return h[3], rd(s, h[0] | h[1] << 8 | h[2] << 16)
def login():
    s = socket.create_connection(("127.0.0.1", PORT)); s.settimeout(5); s.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
    seq, g = packet(s)
    caps = 1 | 1 << 5 | 1 << 9 | 1 << 13 | 1 << 15 | 1 << 19 | 1 << 24
    p = struct.pack("<IIB23x", caps, 1 << 24, 255) + b"root\0" + b"\0" + b"caching_sha2_password\0"
    s.sendall(struct.pack("<I", len(p))[:3] + bytes([seq + 1]) + p)
    while True:
        seq, r = packet(s)
        if r[0] == 0: return s
        if r[0] == 0xfe: s.sendall(b"\0\0\0" + bytes([seq + 1])); continue
        if r[0] == 0xff: raise SystemExit("login: %r" % r)
def framed(c):
    p = struct.pack("<I", len(c))[:3] + b"\0" + c
    return struct.pack("<I", len(p))[:3] + b"\0" + b"\0\0\0" + p
def frame(s):
    try: h = rd(s, 7)
    except (EOFError, socket.timeout) as e: return repr(e)
    b = rd(s, h[0] | h[1] << 8 | h[2] << 16)
    return zlib.decompress(b) if h[4:7] != b"\0\0\0" else b
s = login()
s.sendall(framed(b"\x16select 1")); print("prepare:", frame(s)[:12])
s.sendall(framed(b"\x19\x01\0\0\0") + framed(b"\x03select 5")); print("close + query in one write:", frame(s))
s.sendall(framed(b"\x03do sleep(0.3)")); time.sleep(0.1); s.sendall(framed(b"\x03select 6"))
print("sleep:", frame(s)); print("the query sent meanwhile:", frame(s))
