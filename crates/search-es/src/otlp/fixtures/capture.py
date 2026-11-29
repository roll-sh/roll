"""Captures what Elasticsearch 9.5.5's own `POST /_otlp/v1/metrics` writes for one request, as
the fixture `otlp::metrics`'s tests replay: `es955-metrics.pb` (the request) and
`es955-metrics.json` (Elasticsearch's answer, its documents by data stream, and the types it
mapped each metric to).

Run against a private, empty Elasticsearch 9.5.5 (security off, nothing else writing
`metrics-*`):

    python3 -I capture.py http://<es>:9200 <out dir>

It deletes the `metrics-*` data streams it made when it's done. Only what Elasticsearch writes
is kept here (observed behaviour), never its source.
"""
import json, re, struct, sys, time, urllib.request

BASE, OUT = sys.argv[1], sys.argv[2]


def varint(v):
    out = bytearray()
    while True:
        b = v & 0x7F
        v >>= 7
        if v:
            out.append(b | 0x80)
        else:
            out.append(b)
            return bytes(out)


def key(n, wt): return varint(n << 3 | wt)
def ld(n, p): return key(n, 2) + varint(len(p)) + p
def f64(n, v): return key(n, 1) + struct.pack('<d', v)
def fx64(n, v): return key(n, 1) + struct.pack('<Q', v)
def sfx64(n, v): return key(n, 1) + struct.pack('<q', v)
def u(n, v): return key(n, 0) + varint(v)
def zz(v): return (v << 1) ^ (v >> 63)
def s(n, t): return ld(n, t.encode())
def sv(t): return s(1, t)
def kv(k, anyv): return s(1, k) + ld(2, anyv)
def kvlist(pairs): return ld(6, b''.join(ld(1, kv(k, v)) for k, v in pairs))
def arr(vals): return ld(5, b''.join(ld(1, v) for v in vals))
def packed_f64(xs): return b''.join(struct.pack('<d', x) for x in xs)
def packed_u64(xs): return b''.join(struct.pack('<Q', x) for x in xs)


NOW = int(time.time() * 1e9) - 60_000_000_000
START = NOW - 10_000_000_000


def number(name, value, unit='1', attrs=(), t=NOW, start=START, flags=0, sum_of=None):
    """A gauge, or a sum when `sum_of` is `(temporality, monotonic)`."""
    p = (fx64(2, start) if start else b'') + (fx64(3, t) if t else b'') + value + b''.join(ld(7, a) for a in attrs)
    if flags:
        p += u(8, flags)
    if sum_of is None:
        return s(1, name) + s(3, unit) + ld(5, ld(1, p))
    temporality, mono = sum_of
    return s(1, name) + s(3, unit) + ld(7, ld(1, p) + (u(2, temporality) if temporality else b'') + u(3, mono))


def histogram(name, unit, temporality, count, total=None, counts=(), bounds=(), lo=None, hi=None, attrs=(), flags=0):
    p = fx64(2, START) + fx64(3, NOW) + b''.join(ld(9, a) for a in attrs) + fx64(4, count)
    if total is not None:
        p += f64(5, total)
    if counts:
        p += ld(6, packed_u64(counts))
    if bounds:
        p += ld(7, packed_f64(bounds))
    if lo is not None:
        p += f64(11, lo)
    if hi is not None:
        p += f64(12, hi)
    if flags:
        p += u(10, flags)
    return s(1, name) + s(3, unit) + ld(9, ld(1, p) + u(2, temporality))


def exponential(name, unit, scale, attrs=()):
    buckets = lambda off, counts: u(1, zz(off)) + ld(2, b''.join(varint(c) for c in counts))
    p = (fx64(2, START) + fx64(3, NOW) + b''.join(ld(1, a) for a in attrs) + fx64(4, 10) + f64(5, 7.5) + u(6, zz(scale)) + fx64(7, 3)
         + ld(8, buckets(-2, [1, 0, 2])) + ld(9, buckets(1, [4])) + f64(12, -2.5) + f64(13, 6.5) + f64(14, 0.5))
    return s(1, name) + s(3, unit) + ld(10, ld(1, p) + u(2, 1))


def block(resource_attrs, scopes, dropped=0, schema=b''):
    resource = b''.join(ld(1, a) for a in resource_attrs) + (u(2, dropped) if dropped else b'')
    return ld(1, ld(1, resource) + b''.join(ld(2, sc + b''.join(ld(2, m) for m in ms)) for sc, ms in scopes) + schema)


def scope(name, extra=b''): return ld(1, s(1, name) + extra)


SVC = kv('service.name', sv('checkout'))
HOST = kv('host.name', sv('web-1'))
LABELS = kv('labels', kvlist([('z', sv('a<b&c>\x1f')), ('a', sv('x'))]))
RECEIVER = 'github.com/open-telemetry/opentelemetry-collector-contrib/receiver/hostmetricsreceiver/internal/scraper/cpuscraper'

request = b''.join([
    # Numbers: a gauge, sums of each temporality and monotonicity, a staleness marker, non-finite
    # values, a flagged value, no start, and the points Elasticsearch refuses or drops.
    block([SVC], [(scope('app'), [
        number('cpu.utilization', f64(4, 0.25), attrs=[HOST, LABELS]),
        number('stale.gauge', f64(4, float('nan')), attrs=[HOST, LABELS], flags=1),
        number('orders', sfx64(6, 42), attrs=[HOST, LABELS], sum_of=(2, 1)),
        number('queue', sfx64(6, -3), attrs=[HOST, LABELS], sum_of=(2, 0)),
        number('delta.mono', sfx64(6, 5), sum_of=(1, 1)),
        number('delta.non', sfx64(6, -2), sum_of=(1, 0)),
        number('cum.mono.d', f64(4, 2.5), sum_of=(2, 1)),
        number('unspec.sum', sfx64(6, 3), unit='u7', sum_of=(0, 1)),
        number('inf', f64(4, float('inf')), unit='u1'),
        number('ninf', f64(4, float('-inf')), unit='u1'),
        number('flagged.value', f64(4, 5.0), unit='u2', flags=1),
        number('no.start', f64(4, 1.0), unit='u3', start=0),
        number('novalue', b'', unit='u4'),
        number('dup', f64(4, 1.0), unit='u5'),
        number('dup', f64(4, 2.0), unit='u5'),
        number('zero.time', f64(4, 1.0), unit='u6', t=0),
        number('', f64(4, 1.0), unit='u8'),
        number('nested', f64(4, 1.0), unit='u9', attrs=[kv('list', arr([kvlist([('a', sv('1'))]), sv('s')]))]),
    ])]),
    # Histograms: delta (min and max split out), cumulative, negative bounds, no bounds, empty,
    # flagged, a NaN sum, both mapping hints; an exponential one in and out of scale.
    block([SVC], [(scope('app'), [
        histogram('latency.delta', 'ms', 1, 5, 40.0, [2, 0, 3], [1.0, 10.0], 0.2, 12.0, attrs=[HOST]),
        histogram('latency.cum', 'ms', 2, 4, 50.0, [1, 3, 0], [10.0, 20.0], 2.0, 18.0, attrs=[HOST]),
        histogram('temp.delta', 'Cel', 1, 8, 6.0, [1, 2, 4, 1], [-5.0, 0.0, 5.0], -7.5, 9.0, attrs=[HOST]),
        histogram('nobounds.delta', 's', 1, 4, 10.0, attrs=[HOST]),
        histogram('empty.delta', 'b', 1, 0, 0.0, [0, 0, 0], [1.0, 2.0], attrs=[HOST]),
        histogram('stale.hist', 'b', 1, 0, flags=1, attrs=[HOST]),
        histogram('h.nan', 'n', 1, 1, float('nan'), attrs=[HOST]),
        histogram('hinted', 'ms', 1, 4, 10.0, [1, 3], [5.0], attrs=[kv('elasticsearch.mapping.hints', arr([sv('aggregate_metric_double')]))]),
        histogram('dc', 'dc', 1, 4, 10.0, attrs=[kv('elasticsearch.mapping.hints', arr([sv('_doc_count')]))]),
        exponential('size.exp', 'By', -1, attrs=[HOST]),
        exponential('exp.big', 'big', 50),
        s(1, 'rpc.summary') + s(3, 'ms') + ld(11, ld(1, fx64(2, START) + fx64(3, NOW) + ld(7, HOST) + fx64(4, 4) + f64(5, 10.5))),
    ])]),
    # Contexts: schema URLs, a version, dropped counts, a key-value list on the resource.
    block([kv('service.name', sv('svc')), kv('res.list', kvlist([('k', sv('v'))]))],
          [(ld(1, s(1, 'lib') + s(2, '1.2.0') + ld(3, kv('scope.attr', sv('x'))) + u(4, 2)) + s(3, 'https://s'), [number('c', f64(4, 1.0), attrs=[HOST])])],
          dropped=3, schema=s(3, 'https://r')),
    # Routing: a receiver's scope, a resource's data_stream (dropped, not used), a scope's
    # data_stream, a point's data_stream and elasticsearch.index.
    block([SVC, kv('data_stream.dataset', sv('resds'))], [
        (scope(RECEIVER), [number('recv', f64(4, 1.0))]),
        (scope('app'), [number('resrouted', f64(4, 1.0), unit='rr0')]),
        (scope('sc', ld(3, kv('data_stream.dataset', sv('scopeds')))), [number('scoped', f64(4, 1.0))]),
        (scope('app'), [number('routed', f64(4, 1.0), attrs=[kv('data_stream.dataset', sv('Web-App')), kv('data_stream.namespace', sv('prod'))])]),
        (scope('app'), [number('ix', f64(4, 1.0), attrs=[kv('elasticsearch.index', sv('metrics-custom.otel-x'))])]),
    ]),
    # Grouping: two scope blocks of one scope, and two resource blocks of one resource.
    block([SVC], [(scope('twice'), [number('one', f64(4, 1.0), unit='t')]), (scope('twice'), [number('two', f64(4, 1.0), unit='t')])]),
    block([SVC], [(scope('twice'), [number('three', f64(4, 1.0), unit='t')])]),
])

with open(f'{OUT}/es955-metrics.pb', 'wb') as f:
    f.write(request)


def call(method, path, body=None, ctype='application/json'):
    req = urllib.request.Request(BASE + path, data=body, method=method, headers={'content-type': ctype})
    with urllib.request.urlopen(req) as r:
        return r.read()


answer = call('POST', '/_otlp/v1/metrics', request, 'application/x-protobuf')
rejected, message, rest = 0, '', answer
# ExportMetricsServiceResponse { partial_success = 1 { rejected_data_points = 1; error_message = 2 } }
if rest:
    assert rest[0] == 0x0a
    i, n, shift = 1, 0, 0
    while True:
        b = rest[i]; n |= (b & 0x7f) << shift; i += 1; shift += 7
        if b < 0x80:
            break
    inner = rest[i:i + n]
    j = 0
    while j < len(inner):
        tag = inner[j]; j += 1
        v, shift = 0, 0
        while True:
            b = inner[j]; v |= (b & 0x7f) << shift; j += 1; shift += 7
            if b < 0x80:
                break
        if tag == 0x08:
            rejected = v
        else:
            message = inner[j:j + v].decode(); j += v
call('POST', '/metrics-*/_refresh')
hits = json.loads(call('POST', '/metrics-*/_search', json.dumps({'size': 1000, 'query': {'match_all': {}}}).encode()))['hits']['hits']
stream = lambda index: re.sub(r'^\.ds-(.*)-\d{4}\.\d{2}\.\d{2}-\d+$', r'\1', index)
documents = sorted(({'index': stream(h['_index']), 'source': h['_source']} for h in hits), key=lambda d: json.dumps(d, sort_keys=True))
types = {}
for v in json.loads(call('GET', '/metrics-*/_mapping')).values():
    for name, f in v['mappings'].get('properties', {}).get('metrics', {}).get('properties', {}).items():
        types[name] = [f.get('type'), f.get('time_series_metric')]
with open(f'{OUT}/es955-metrics.json', 'w') as f:
    json.dump({'answer': {'rejected': rejected, 'message': message}, 'documents': documents, 'types': dict(sorted(types.items()))}, f, indent=1, sort_keys=True)
    f.write('\n')
call('DELETE', '/_data_stream/metrics-*')
print(len(request), 'bytes;', len(documents), 'documents;', rejected, 'rejected')
