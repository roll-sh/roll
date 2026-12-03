"""Fake Slack/PagerDuty (HTTP), PagerDuty behind a TLS-terminating CONNECT proxy, and SMTP
receivers for capture.sh. They answer exactly as crates/search-es/src/notify/testing.rs does,
so roll's records can be compared with Elasticsearch's. Usage: fakes.py LOG HTTP PROXY SMTP CERT KEY"""
import asyncio, json, ssl, sys

LOG, HTTP, PROXY, SMTP, CERT, KEY = sys.argv[1], int(sys.argv[2]), int(sys.argv[3]), int(sys.argv[4]), sys.argv[5], sys.argv[6]

def log(rec):
    with open(LOG, 'a') as f:
        f.write(json.dumps(rec) + "\n")

def answer(line, body):
    if 'fail' in line or '"channel":"#fail"' in body:
        return b'HTTP/1.1 404 Not Found\r\ncontent-type: text/html\r\ncontent-length: 15\r\nconnection: close\r\n\r\nno_such_channel'
    if '/v2/enqueue' in line and '"dedup_key":"fail' in body:
        return b'HTTP/1.1 401 Unauthorized\r\ncontent-type: application/json\r\ncontent-length: 26\r\nconnection: close\r\n\r\n{"status":"unauthorized"}\n'
    if '/v2/enqueue' in line:
        return b'HTTP/1.1 202 Accepted\r\ncontent-type: application/json\r\ncontent-length: 21\r\nconnection: close\r\n\r\n{"status":"success"}\n'
    return b'HTTP/1.1 200 OK\r\ncontent-type: text/html\r\ncontent-length: 2\r\nconnection: close\r\n\r\nok'

async def request(r, w, kind):
    head = b''
    while b'\r\n\r\n' not in head:
        c = await r.read(1)
        if not c:
            return
        head += c
    lines = head.decode('latin1').split('\r\n')
    hdrs = {k.strip().lower(): v.strip() for k, v in (l.split(':', 1) for l in lines[1:] if ':' in l)}
    body = (await r.readexactly(int(hdrs.get('content-length', '0')))).decode()
    log({'kind': kind, 'line': lines[0], 'body': body})
    w.write(answer(lines[0], body))
    await w.drain()
    w.close()

async def http(r, w):
    await request(r, w, 'http')

async def proxy(r, w):
    ctx = ssl.create_default_context(ssl.Purpose.CLIENT_AUTH)
    ctx.load_cert_chain(CERT, KEY)
    await r.readline()
    while (await r.readline()) not in (b'\r\n', b''):
        pass
    w.write(b'HTTP/1.1 200 Connection established\r\n\r\n')
    await w.drain()
    await w.start_tls(ctx)
    await request(r, w, 'pagerduty')

async def smtp(r, w):
    t, data, buf = [], False, []
    def send(s):
        w.write((s + '\r\n').encode())
    send('220 fake ESMTP')
    await w.drain()
    while True:
        l = await r.readline()
        if not l:
            break
        s = l.decode('utf8', 'replace').rstrip('\r\n')
        if data:
            if s == '.':
                data = False
                t.append({'data': '\n'.join(buf)})
                buf = []
                send('250 queued')
            else:
                buf.append(s)
        else:
            t.append(s)
            u = s.upper()
            if u.startswith('EHLO'):
                send('250-fake\r\n250-AUTH PLAIN LOGIN\r\n250 8BITMIME')
            elif u.startswith('AUTH'):
                send('235 ok')
            elif u.startswith('RCPT') and 'reject' in s:
                send('550 no such user')
            elif u.startswith('DATA'):
                data = True
                send('354 go')
            elif u.startswith('QUIT'):
                send('221 bye')
                await w.drain()
                break
            else:
                send('250 ok')
        await w.drain()
    log({'kind': 'smtp', 'transcript': t})
    w.close()

async def main():
    servers = [await asyncio.start_server(f, '127.0.0.1', p) for f, p in ((http, HTTP), (proxy, PROXY), (smtp, SMTP))]
    await asyncio.gather(*(s.serve_forever() for s in servers))

asyncio.run(main())
