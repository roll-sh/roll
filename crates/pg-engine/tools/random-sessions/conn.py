"""A small client for several sessions at once: send() doesn't wait, wait(t) gives None while the server works. COPY FROM STDIN: "sql;;data"."""
import socket, struct, select, time
class Conn:
    def __init__(s, port, db="postgres", host="127.0.0.1", user="postgres"):
        s.k = socket.create_connection((host, port)); s.buf = b''; s.busy = False; s.copy=None; s.port=port
        s.k.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        p = b"user\0"+user.encode()+b"\0database\0" + db.encode() + b'\0\0'
        s.k.sendall(struct.pack('!II', len(p) + 8, 196608) + p); s.busy = True; s.out = []
        r = s.wait(20)
        assert r is not None and not any(x.startswith('ERR') for x in r), r
    def send(s, sql):
        assert not s.busy, f"no answer yet to: {s.sql}"
        s.sql = sql
        sql,_,data=sql.partition(';;'); s.copy=data.replace('\\n','\n').replace('\\t','\t') if _ else None
        if sql[:1] == '@':  # (Unnamed, by the extended protocol: Parse, Bind, Execute, Sync.)
            m = lambda t, b: t + struct.pack('!I', len(b) + 4) + b
            s.k.sendall(m(b'P', b'\0' + sql[1:].encode() + b'\0\0\0') + m(b'B', b'\0' * 8) + m(b'E', b'\0' * 5) + m(b'S', b'')); s.busy = True; s.out = []; return
        b = sql.encode() + b'\0'; s.k.sendall(b'Q' + struct.pack('!I', len(b) + 4) + b); s.busy = True; s.out = []
    def wait(s, t=10):
        end = time.time() + t
        while s.busy:
            while len(s.buf) >= 5:
                n = struct.unpack('!I', s.buf[1:5])[0]
                if len(s.buf) < n + 1: break
                c, d, s.buf = s.buf[:1], s.buf[5:n + 1], s.buf[n + 1:]
                if c == b'D':
                    m = struct.unpack('!H', d[:2])[0]; o = 2; row = []
                    for _ in range(m):
                        l = struct.unpack('!i', d[o:o + 4])[0]; o += 4
                        if l < 0: row.append('NULL')
                        else: row.append(d[o:o + l].decode()); o += l
                    s.out.append('|'.join(row))
                elif c == b'd': s.out.append('c '+d.decode().rstrip('\n'))
                elif c == b'G':
                    if s.copy is None: s.k.sendall(b'f'+struct.pack('!I',6)+b'x\0')
                    else: x=s.copy.encode(); s.k.sendall(b'd'+struct.pack('!I',len(x)+4)+x+b'c'+struct.pack('!I',4))
                elif c == b'C': s.out.append('. '+d[:-1].decode())
                elif c == b'E':
                    f = {x[:1]: x[1:].decode() for x in d.split(b'\0') if x}
                    s.out.append('ERR %s %s' % (f[b'C'], f[b'M'])); s.where=f.get(b'D')
                elif c == b'Z': s.busy = False; break
            if not s.busy: return s.out
            left = end - time.time()
            if left <= 0: return None
            if select.select([s.k], [], [], left)[0]:
                b = s.k.recv(65536)
                if not b: s.busy = False; s.out.append('ERR closed'); return s.out
                s.buf += b
        return s.out
    def q(s, sql, t=10):
        """rows and errors, without the command tags (check.py's form)"""
        s.send(sql); r = s.wait(t); return None if r is None else [x for x in r if not x.startswith('. ')]
    def close(s): s.k.close()
