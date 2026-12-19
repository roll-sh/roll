"""A client for roll secrets (docs/secrets.md, "Consumption"), with the same surface as
@roll/secrets and sdk/go/secrets: an environment's values, the runtime resolve (sealed to a key only
this process holds, if asked), the digest that moves when the values would, a watch that follows
it and renews dynamic leases, one key's record and stored value, and one key's writes.

The standard library only, but for sealed resolves, which need ``cryptography`` (the ``seal``
extra).

A client holds a roll token (``rlt_…``, roll-access's) with a rule on one project, the operator
token, the short-lived token a workload identity's login gives (``login``,
``login_with_identity``, ``from_env``), or a person's own sign-in (a connection they signed in
themselves: ``roll login``'s ``rlo_…``). Only that last one reads the person's personal overrides
in ``values`` (docs/secrets.md, "Secrets"); ``set`` and ``delete`` act on the shared value.
"""

from __future__ import annotations

import base64
import copy
import hashlib
import hmac as _hmac
import http.client
import json
import socket
import os
import random
import select
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
from dataclasses import dataclass, field, replace
from typing import Any, Callable, Dict, List, Optional

__all__ = [
    "Client",
    "Values",
    "Problem",
    "Link",
    "SecretInfo",
    "Source",
    "SecretsError",
    "Totp",
    "totp_at",
    "login",
    "login_with_identity",
    "login_aws",
    "aws_signed_request",
    "oidc_token_from_env",
    "from_env",
    "generate_key",
    "public_key",
    "open_sealed",
]



# How far behind the kept ``X-Roll-Seq`` the home's answer may be (a minute of beats; a home node's
# answer may trail another's by a beat or two): further back, its beacon went back.
_SEQ_BACK = 60

class SecretsError(Exception):
    """An answer that wasn't a success: its status, roll's code and message. Never a value.
    ``retry_after`` is a 429's ``Retry-After`` in seconds, when it gave one. No answer at all (the
    network, a timeout) is status 0 with the code ``io`` or ``timeout``, the transport's error as
    ``__cause__``, as in the other clients."""

    def __init__(self, message: str, status: int, code: Optional[str] = None, retry_after: Optional[int] = None):
        super().__init__(message)
        self.status = status
        self.code = code
        self.retry_after = retry_after


def _parse_answer(text: bytes) -> Any:
    """A success's body, parsed. One that doesn't parse (a proxy's page, a body cut short) is a
    ``SecretsError`` that holds none of it: ``JSONDecodeError`` keeps the whole body in ``.doc``
    (and ``UnicodeDecodeError`` in ``.object``), so it's raised outside the ``except``, with
    neither ``__cause__`` nor ``__context__``."""
    try:
        return json.loads(text)
    except ValueError:
        pass
    raise SecretsError("the answer isn't JSON", 0, "invalid")


def _unanswered(e: BaseException) -> SecretsError:
    """A request that got no answer as a ``SecretsError`` (status 0): named by its kind only, never
    with the URL or a token."""
    reason = getattr(e, "reason", None) if isinstance(e, urllib.error.URLError) else e
    if isinstance(reason, (TimeoutError, socket.timeout)):
        err = SecretsError("roll secrets didn't answer in time", 0, "timeout")
    else:
        err = SecretsError("roll secrets didn't answer: " + type(reason).__name__, 0, "io")
    err.__cause__ = e
    return err


_RETRY = 0.25


def plain_http_elsewhere(api: str) -> bool:
    """Whether ``api`` is plain ``http://`` to anything but this machine: a token sent there
    crosses the network in the clear."""
    u = urllib.parse.urlsplit(api)
    if u.scheme.lower() != "http":
        return False
    host = (u.hostname or "").lower()
    if host == "localhost":
        return False
    try:
        import ipaddress

        return not ipaddress.ip_address(host).is_loopback
    except ValueError:
        return True


def _insecure_from_env() -> bool:
    return (os.environ.get("ROLL_INSECURE_HTTP") or "").strip().lower() in ("1", "true", "yes")


def _failure(a: "_Answer") -> SecretsError:
    """An answer that wasn't a success as a ``SecretsError``: roll's message and code, or the status.
    A redirect is named by its status, nothing of its body."""
    if a.status in _REDIRECTS:
        return SecretsError(f"roll secrets answered {a.status} {a.reason}: a redirect is never followed (the token would go with it), so set the API's URL to where it points", a.status, "redirect")
    try:
        err = json.loads(a.body[: 1 << 16] or b"{}")
    except ValueError:
        err = {}
    if not isinstance(err, dict):
        err = {}
    after = (a.headers.get("Retry-After") or "").strip() if a.status == 429 else ""
    return SecretsError(err.get("error") or f"{a.status} {a.reason}", a.status, err.get("code"), int(after) if after.isascii() and after.isdigit() else None)


def _watch_backoff(error: Exception, failures: int, every: float) -> float:
    """How long a watch waits after a round that failed (``failures`` in a row), as @roll/secrets
    does: 1 s doubling with each failure, with jitter, never past ``every``; at least a 429's
    ``Retry-After`` (at most an hour); and a refused token (401, 403) all of ``every``, since
    asking again soon won't change it."""
    d = min(every, 2.0 ** min(failures - 1, 20))
    backoff = d / 2 + random.random() * d / 2
    if isinstance(error, SecretsError):
        if error.status in (401, 403):
            return every
        if error.status == 429 and error.retry_after is not None:
            return max(min(error.retry_after, 3600), backoff)
    return backoff


# When a watch renews a dynamic credential's lease (docs/secrets.md, "Renewing leases"), as ``roll
# run --watch`` and the other clients do; sdk/testdata/lease-schedule.json holds the cases every one
# of them checks. Times are ms.
_RENEW_EVERY_MS = 600_000


def _renew_in(end: Optional[int], now: int, every: int = _RENEW_EVERY_MS) -> Optional[int]:
    """The wait before renewing a lease that ends at ``end``, from ``now``: two thirds of the life
    it has left (as Vault Agent's), at least a second; None once it has ended. Without an end,
    ``every``."""
    if end is None:
        return every
    if end <= now:
        return None
    return max(1000, (end - now) * 2 // 3)


def _retry_in(failures: int, end: Optional[int], now: int, retry_after: Optional[int], rand: float) -> Optional[int]:
    """The wait before trying a renewal again after ``failures`` in a row: 1 s doubling up to a
    minute, with jitter (``rand`` in [0, 1): between half and all of it), at least a 429's
    Retry-After (``retry_after``, ms), and never past half the life left, so a lease is tried
    several times before it ends; None once it has ended."""
    d = min(60_000.0, 1000.0 * 2.0 ** min(max(failures - 1, 0), 20))
    wait = int(d / 2 + rand * d / 2)
    if retry_after is not None:
        wait = max(wait, retry_after)
    if end is None:
        return wait
    if end <= now:
        return None
    return min(wait, max(1000, (end - now) // 2))


def _retryable(status: int) -> bool:
    """Whether a renewal that failed with ``status`` (0: no answer) is tried again: no answer, a
    429 or a 5xx. Any other refusal won't change by asking again (the lease ended, can't live
    longer, or isn't the caller's to renew): it ends when it's due."""
    return status == 0 or status == 429 or status >= 500


def _rereads(status: int) -> bool:
    """Whether a renewal refused with ``status`` means the lease can't be renewed but a new read can
    issue another credential: a 400 (GitHub App tokens, cloud access tokens and AWS sessions don't
    renew) or a 409 (it has ended, or would outlive its 30 days). The watch then reads its folder
    again, at the renewal's time, well before the lease ends."""
    return status == 400 or status == 409


def _seal_context(project: str, env: str, path: str, consumer: str) -> str:
    """The associated data rolld seals a resolve's values with when asked for ``seal_version`` 2
    (crates/roll-secrets/src/api.rs, ``resolve``): the folder in its one spelling, so a box for
    another folder of ``env`` doesn't open as this one."""
    folder = path or "/"
    if len(folder) > 1 and folder.endswith("/"):
        folder = folder[:-1]
    return f"roll-secrets:v2:{project}:{env}:{folder}:{consumer.strip()}"


# The most of an answer the client reads: a longer one is an error, never cut short.
_ANSWER_MAX = 16 << 20


@dataclass
class _Answer:
    """An answer read whole (at most 16 MiB): its status, reason, headers and body."""

    status: int
    reason: str
    headers: Any
    body: bytes = field(repr=False)


def _dropped(sock: socket.socket) -> bool:
    """Whether a kept connection's socket can't take another request: readable while idle means the
    server closed it (or sent something unasked for)."""
    try:
        return bool(select.select([sock], [], [], 0)[0])
    except (OSError, ValueError):
        return True


class _Connections(threading.local):
    """A client's connection to roll, one per thread: kept between requests (no handshake each
    time), dropped on any error and when the server closed it, and reopened on the next request.
    http.client follows no redirect."""

    conn: Optional[http.client.HTTPConnection] = None
    # What the request line names: the API's path, or the whole URL through a plain-http proxy;
    # and that proxy's credentials (a tunnel's go in its CONNECT).
    prefix = ""
    auth: Dict[str, str] = {}


class _HTTP(http.client.HTTPConnection):
    """A kept connection, closed with the client (or its thread) that kept it."""

    def __del__(self) -> None:
        self.close()


class _HTTPS(http.client.HTTPSConnection):
    """A kept connection, closed with the client (or its thread) that kept it."""

    def __del__(self) -> None:
        self.close()


def _origin(url: str) -> tuple:
    u = urllib.parse.urlsplit(url)
    return (u.scheme.lower(), u.hostname, u.port or {"http": 80, "https": 443}.get(u.scheme.lower()))


class _Redirects(urllib.request.HTTPRedirectHandler):
    """Follows a redirect with ``Authorization`` only to the same origin, for calls to other
    services (GitHub Actions' OIDC token, AWS's credentials and region): a token never goes to a
    host the server sent the client to."""

    def redirect_request(self, req, fp, code, msg, headers, newurl):  # noqa: ANN001, ANN201
        new = super().redirect_request(req, fp, code, msg, headers, newurl)
        if new is not None and _origin(new.full_url) != _origin(req.full_url):
            new.remove_header("Authorization")
        return new


# Every call to roll goes through a client's own connection (``Client._exchange``); ``_outside`` is
# for other services only.
_outside = urllib.request.build_opener(_Redirects)

_REDIRECTS = (301, 302, 303, 307, 308)


@dataclass
class Problem:
    key: str
    problem: str


@dataclass
class Followed:
    """A key left out because it links a resource the environment's preview branched: roll
    previews sets ``name`` from its branch's ``field``."""

    name: str
    kind: str
    parent: str
    field: str


@dataclass
class Link:
    """A linked key and what it links: the provider's resource kind and the resource."""

    name: str
    kind: str
    ref: str


@dataclass(repr=False)
class Values:
    """An environment's values. ``dynamic`` keys hold a credential that ends with its lease
    (``leases``; ``renew`` keeps it); ``linked`` keys come from a link to a resource; ``followed``
    keys link a resource a preview branched, and aren't in ``values``; ``withheld`` are sensitive
    keys left out (only roll's runtimes and syncs read them), ``sensitive`` those included (a
    runtime's read: never show them). ``links`` names what each ``linked`` key links, and
    ``plain`` the linked keys whose link field isn't a credential (a host, a port), which a log may
    show; every other value is a secret. ``digest`` is the folder's digest the values were read
    against, when the read asked for it (a cached or delta read does)."""

    values: Dict[str, str]
    problems: List[Problem] = field(default_factory=list)
    leases: List[str] = field(default_factory=list)
    dynamic: List[str] = field(default_factory=list)
    linked: List[str] = field(default_factory=list)
    followed: List[Followed] = field(default_factory=list)
    withheld: List[str] = field(default_factory=list)
    links: List[Link] = field(default_factory=list)
    plain: List[str] = field(default_factory=list)
    sensitive: List[str] = field(default_factory=list)
    digest: str = ""
    # When each of ``leases`` ends (ms), as the lease list's ``expires_at``; empty from a server
    # before it.
    lease_ends: Dict[str, int] = field(default_factory=dict)

    def __repr__(self) -> str:
        # Never a value: a logged or printed Values names its keys only.
        return f"Values(keys={sorted(self.values)!r}, problems={len(self.problems)}, leases={len(self.leases)})"

    @staticmethod
    def _of(d: Dict[str, Any], values: Optional[Dict[str, str]] = None) -> "Values":
        return Values(
            values=values if values is not None else dict(d.get("values") or {}),
            problems=[Problem(p["key"], p["problem"]) for p in d.get("problems") or []],
            leases=list(d.get("leases") or []),
            lease_ends={k: x for k, x in (d.get("lease_ends") or {}).items() if type(x) is int},
            dynamic=list(d.get("dynamic") or []),
            linked=list(d.get("linked") or []),
            followed=[Followed(f["name"], f["kind"], f["parent"], f["field"]) for f in d.get("followed") or []],
            withheld=list(d.get("withheld") or []),
            links=[Link(x["name"], x["kind"], x["ref"]) for x in d.get("links") or []],
            plain=list(d.get("plain") or []),
            sensitive=list(d.get("sensitive") or []),
            digest=d.get("digest") or "",
        )


@dataclass
class _Held:
    """A folder's last answer with every key's stamp, so a read after a change asks only for what
    changed (``…/values/delta``, docs/secrets.md "Delta reads"): what a watch keeps, and what
    ``cache_ttl`` keeps. ``off``: the folder's claim is past what rolld takes (a 413); its reads
    are full."""

    values: Optional[Values] = None
    digest: str = ""
    basis: str = ""
    stamps: Dict[str, str] = field(default_factory=dict)
    off: bool = False


@dataclass
class Source:
    """Where a key's record comes from: ``own`` (set in the folder itself), ``base`` (the
    environment's base: its ``environment``) or ``import`` (an imported folder: its
    ``environment`` and ``path``, and ``project`` when another project shares it)."""

    kind: str
    environment: Optional[str] = None
    path: Optional[str] = None
    project: Optional[str] = None


@dataclass
class SecretInfo:
    """One key's record as a folder sees it, never its value. ``link_kind`` is the kind of the link
    the value comes from (``postgres``, ``github``…), None for a value stored in roll."""

    key: str
    path: str
    type: str
    version: int
    comment: str
    tags: List[str]
    link_kind: Optional[str]
    source: Source
    updated_at: int
    updated_by: str
    expires_at: Optional[int] = None

    @staticmethod
    def _of(d: Dict[str, Any]) -> "SecretInfo":
        src, link = d.get("source") or {}, d.get("link") or None
        return SecretInfo(
            key=d.get("key") or "",
            path=d.get("path") or "/",
            type=d.get("type") or "shared",
            version=int(d.get("version") or 0),
            comment=d.get("comment") or "",
            tags=list(d.get("tags") or []),
            link_kind=link.get("kind") if link else None,
            source=Source(src.get("kind") or "own", src.get("environment"), src.get("path"), src.get("project")),
            updated_at=int(d.get("updated_at") or 0),
            updated_by=d.get("updated_by") or "",
            expires_at=d.get("expires_at"),
        )


def _q(path: str) -> str:
    return "?path=" + urllib.parse.quote(path, safe="") if path else ""


def _values_q(path: str, dynamic: bool = True, resolve: bool = True, format: str = "") -> str:
    """``…/values``' query: ``path``, then ``format``, ``resolve=false`` and ``dynamic=false``."""
    q = [("format", format)] if format else []
    q += [("resolve", "false")] if not resolve else []
    q += [("dynamic", "false")] if not dynamic else []
    if not q:
        return _q(path)
    return (_q(path) + "&" if path else "?") + urllib.parse.urlencode(q)


class Client:
    """Reads one project's secrets."""

    def __repr__(self) -> str:
        # Never the token.
        return f"Client(api={self.api!r}, project={self.project!r})"

    def __init__(self, api: str, token: str, project: Optional[str] = None, timeout: float = 30.0, cache_ttl: float = 0.0, clock: Callable[[], float] = time.monotonic, cache_size: int = 0, retries: int = 2, insecure_http: Optional[bool] = None):
        """``cache_ttl`` (seconds) keeps ``values`` answers that long and answers from memory
        meanwhile; after that it asks again with the answer's digest and every key's stamp
        (``…/values/delta``): an unchanged folder costs what a 304 does, and a changed one only its
        changed keys. A folder holding dynamic credentials is never kept (they end with their lease). ``cache_size`` caps how many
        folders are kept (past it, the one read longest ago goes; 0: no cap). ``clock`` is for
        tests. ``retries``: how many times a read (a GET) is tried again when roll didn't answer or
        answered 5xx, after 0.25 s and then 0.5 s (with jitter), as every roll client does; never a
        write, and never a 4xx. ``insecure_http`` lets ``api`` be plain ``http://`` on another
        machine, the token in the clear (a network you trust; default: ROLL_INSECURE_HTTP=1);
        without it only ``https://`` or loopback, else ``SecretsError`` (400, ``config``)."""
        self.insecure_http = _insecure_from_env() if insecure_http is None else insecure_http
        if not self.insecure_http and plain_http_elsewhere(api):
            raise SecretsError(f"{api} is plain http:// to another machine: the token would cross the network in the clear. Use https://, or insecure_http=True (ROLL_INSECURE_HTTP=1) on a network you trust", 400, "config")
        self.api = api.rstrip("/")
        self.token = token
        self.project = project
        self.timeout = timeout
        self.cache_ttl = cache_ttl
        self.cache_size = cache_size
        self.retries = max(0, retries)
        self._clock = clock
        self._cache: Dict[str, Any] = {}
        self._lock = threading.Lock()
        # A rolld without ``…/values/delta``: reads are full (conditional, with cache_ttl).
        self._no_delta = False
        # Renews the token of a client a workload identity's login made.
        self._login: Optional[_Relogin] = None
        self._conns = _Connections()
        # Read-your-writes across regions (docs/secrets/multi-region.md, 4.8): the newest
        # ``X-Roll-Seq`` an answer carried, sent back as ``X-Roll-Min-Seq``, so a read region never
        # answers older than what this client wrote or read.
        self._seq = 0
        self._seq_lock = threading.Lock()

    def _call(self, method: str, path: str, body: Any = None) -> Any:
        return self._authed(lambda token: self._send(token, method, path, body))

    def _authed(self, do: Callable[[str], Any]) -> Any:
        """``do`` with the client's token. A logged-in client's is renewed first when it's ending, and
        when the server refuses it (revoked, ended early): one new login, then once more."""
        if self._login is None:
            return do(self.token)
        token = self._login.token(self)
        try:
            return do(token)
        except SecretsError as e:
            if e.status != 401:
                raise
            return do(self._login.token(self, stale=token))

    def _send(self, token: str, method: str, path: str, body: Any = None, raw: bool = False) -> Any:
        data = None if body is None else json.dumps(body).encode()
        headers = {"Authorization": "Bearer " + token} if token else {}
        if data is not None:
            headers["Content-Type"] = "application/json"
        a = self._open(method, path, headers, data)
        if a.status >= 300:
            raise _failure(a)
        if raw:
            return a.body.decode()
        return _parse_answer(a.body) if a.body else None

    def _open(self, method: str, path: str, headers: Dict[str, str], data: Optional[bytes] = None) -> _Answer:
        """``path`` asked, a read tried again ``retries`` times when roll didn't answer (a body cut
        short too) or answered 5xx. No answer is a ``SecretsError``; any answer is returned."""
        if self._seq:
            headers = {**headers, "X-Roll-Min-Seq": str(self._seq)}
        for n in range(self.retries + 1):
            last = n >= self.retries or method != "GET"
            try:
                a = self._exchange(method, path, headers, data)
            except (OSError, http.client.HTTPException) as e:
                if last:
                    raise _unanswered(e) from e
            else:
                self._saw(a.headers.get("X-Roll-Seq"), a.headers.get("X-Roll-Region") is None)
                if last or a.status < 500:
                    return a
            time.sleep(_RETRY * 2**n * (0.5 + random.random()))
        raise AssertionError("unreachable")

    def _saw(self, h: Optional[str], home: bool = False) -> None:
        """Keeps an answer's ``X-Roll-Seq`` when it's newer: one decimal number of 1 to 20 digits
        (at most 2^64 - 1), as rolld takes it back; anything else is ignored. The home's answer
        (``home``: no ``X-Roll-Region``) much further back replaces it: the home's beacon went back
        (a restore, a reset), and the kept one would send every read home."""
        if not h or len(h) > 20 or h.strip("0123456789"):
            return
        n = int(h)
        if n < 1 << 64:
            with self._seq_lock:
                self._seq = n if home and n + _SEQ_BACK < self._seq else max(self._seq, n)

    def _connection(self) -> http.client.HTTPConnection:
        """This thread's connection to roll: the one it kept, unless the server closed it, or a new
        one, through the proxy the environment names for the API (``HTTPS_PROXY``, ``NO_PROXY``…,
        as urllib reads them)."""
        k = self._conns
        if k.conn is not None and k.conn.sock is not None and _dropped(k.conn.sock):
            k.conn.close()
        if k.conn is None:
            u = urllib.parse.urlsplit(self.api)
            scheme, host = u.scheme.lower(), u.hostname or ""
            port = u.port or (443 if scheme == "https" else 80)
            if scheme not in ("http", "https"):
                raise SecretsError(f"{self.api} isn't an http:// or https:// URL", 400, "config")
            proxy = None if urllib.request.proxy_bypass(host) else urllib.request.getproxies().get(scheme)
            k.prefix, k.auth = u.path, {}
            if not proxy:
                k.conn = (_HTTPS if scheme == "https" else _HTTP)(host, port, timeout=self.timeout)
            else:
                p = urllib.parse.urlsplit(proxy if "://" in proxy else "http://" + proxy)
                auth = {}
                if p.username:
                    cred = urllib.parse.unquote(p.username) + ":" + urllib.parse.unquote(p.password or "")
                    auth["Proxy-Authorization"] = "Basic " + base64.b64encode(cred.encode()).decode()
                if scheme == "https":
                    # A tunnel through the proxy (CONNECT): TLS to roll itself, end to end.
                    k.conn = _HTTPS(p.hostname or "", p.port or 80, timeout=self.timeout)
                    k.conn.set_tunnel(host, port, headers=auth)
                else:
                    k.conn = _HTTP(p.hostname or "", p.port or 80, timeout=self.timeout)
                    k.prefix = urllib.parse.urlunsplit((scheme, u.netloc.rpartition("@")[2], u.path, "", ""))
                    k.auth = auth
        return k.conn

    def _exchange(self, method: str, path: str, headers: Dict[str, str], data: Optional[bytes]) -> _Answer:
        """One request on this thread's connection, its answer read whole. Any failure closes the
        connection (the next request opens a new one) and is raised as it is."""
        conn = self._connection()
        try:
            if conn.sock is not None:
                conn.sock.settimeout(self.timeout)
            conn.timeout = self.timeout
            conn.request(method, self._conns.prefix + path, body=data, headers={**self._conns.auth, **headers})
            res = conn.getresponse()
            body = res.read(_ANSWER_MAX + 1)
            if len(body) > _ANSWER_MAX:
                conn.close()
                raise SecretsError("the answer is over 16 MiB", 502, "too_large")
            return _Answer(res.status, res.reason, res.headers, body)
        except BaseException:
            conn.close()
            raise

    def project_id(self) -> str:
        """The project: as given, or the token's own (GET /v1/secrets/whoami)."""
        with self._lock:
            if not self.project:
                who = self._call("GET", "/v1/secrets/whoami") or {}
                if not who.get("project"):
                    raise SecretsError("this token isn't limited to one project: pass project", 400, "project")
                self.project = who["project"]
            return self.project

    def _env(self, env: str) -> str:
        return f"/v1/secrets/projects/{urllib.parse.quote(self.project_id(), safe='')}/environments/{urllib.parse.quote(env, safe='')}"

    def values(self, env: str, path: str = "", fresh: bool = False, dynamic: bool = True, resolve: bool = True) -> Values:
        """``env``'s values under ``path`` (the root by default), references resolved
        (``resolve=False``: as written). ``fresh`` skips ``cache_ttl`` (a watch that saw the digest
        move reads anew). ``dynamic=False`` issues no dynamic credential (for a reader that can't
        renew a lease): those keys are left out and named in ``Values.dynamic``, and such an answer
        can be kept."""
        e, q = self._env(env), _values_q(path, dynamic, resolve)
        url = e + "/values" + q
        if self.cache_ttl <= 0 or fresh:
            v = Values._of(self._call("GET", url))
            if fresh:
                with self._lock:
                    self._cache.pop(url, None)
            return v
        return copy.deepcopy(self._cached(e, q, keep_dynamic=not dynamic, delta=resolve))

    def export(self, env: str, format: str, path: str = "", dynamic: bool = True, resolve: bool = True) -> str:
        """``env``'s values under ``path`` as text in ``format``: ``dotenv``, ``shell``, ``json``,
        ``yaml``, ``docker`` (an ``--env-file``) or ``kubernetes`` (a Secret). Never kept by
        ``cache_ttl``."""
        url = self._env(env) + "/values" + _values_q(path, dynamic, resolve, format)
        return self._authed(lambda token: self._send(token, "GET", url, raw=True))

    def _cached(self, e: str, q: str, keep_dynamic: bool = False, delta: bool = True) -> Values:
        """Kept for ``cache_ttl``, then asks for what changed since the kept answer
        (``…/values/delta``; the full set when nothing is kept). Where that fails, a conditional
        read: a 304 keeps the values. ``e`` is the environment's route, ``q`` the query;
        ``keep_dynamic``: read with ``dynamic=false``, so naming dynamic keys holds no credential;
        ``delta=False`` (a ``resolve=false`` read, which the delta route doesn't take: it always
        resolves): conditional reads only."""
        url = e + "/values" + q
        with self._lock:
            hit = self._cache.get(url)
        if hit and self._clock() - hit[1] < self.cache_ttl:
            return hit[0].values
        held = hit[0] if hit else _Held()
        off = held.off
        if delta and not off and not self._no_delta:
            h = replace(held)
            v = self._try_delta(e + "/values/delta" + q, h)
            if v is not None:
                self._keep(url, h, keep_dynamic)
                return v
            off = h.off
        return self._authed(lambda token: self._revalidate(url, token, hit, keep_dynamic, off))

    def _try_delta(self, url: str, h: _Held) -> Optional[Values]:
        """``_read_delta``, or None where it fails and the caller reads in full instead: a rolld
        without the route (404, 405) from then on, a claim past what it takes (413) for that
        folder, anything else this once."""
        try:
            return self._read_delta(url, h)
        except SecretsError as e:
            if e.status in (404, 405):
                self._no_delta = True
            elif e.status == 413:
                h.off = True
        except Exception:  # noqa: BLE001 - any failure of the delta reads in full
            pass
        return None

    def _read_delta(self, url: str, h: _Held) -> Values:
        """Asks ``url`` (``…/values/delta?…``) for what changed since the answer ``h`` holds and
        merges it in, leaving the new answer in ``h``: the full set when ``h`` holds nothing it may
        claim (nothing yet, problems, no basis) or when rolld answers it. On any failure ``h`` holds
        nothing, so the next claim asks for the full set."""
        claim: Dict[str, Any] = {}
        if h.values is not None and h.basis and not h.values.problems:
            claim = {"digest": h.digest, "basis": h.basis, "stamps": h.stamps}
        try:
            a = self._call("POST", url, claim) or {}
        except Exception:
            h.values, h.digest, h.basis, h.stamps = None, "", "", {}
            raise
        v = Values._of(a)
        stamps = dict(a.get("stamps") or {})
        if a.get("delta") and h.values is not None:
            values, kept = dict(h.values.values), dict(h.stamps)
            for k in a.get("removed") or []:
                values.pop(k, None)
                kept.pop(k, None)
            values.update(v.values)
            kept.update(stamps)
            v.values, stamps = values, kept
        v.digest = a.get("digest") or ""
        h.values, h.digest, h.basis, h.stamps = v, v.digest, a.get("basis") or "", stamps
        return v

    def _delta_values(self, env: str, path: str, h: _Held) -> Values:
        """A fresh read of the values through the delta route, keeping the answer in ``h``. Any
        failure of the delta reads in full (a rolld without the route: from then on)."""
        if not h.off and not self._no_delta:
            e = self._env(env)
            v = self._try_delta(e + "/values/delta" + _q(path), h)
            if v is not None:
                # The newest answer: a kept one for the folder goes.
                with self._lock:
                    self._cache.pop(e + "/values" + _q(path), None)
                return copy.deepcopy(v)
        return self.values(env, path, fresh=True)

    def _keep(self, url: str, h: _Held, keep_dynamic: bool) -> None:
        """Keeps an answer for ``cache_ttl``, unless it holds dynamic credentials (they end with
        their lease; with dynamic=false there are none, only their names) or a key that didn't
        resolve (the digest may not move when the link recovers). Past ``cache_size``, the folder
        read longest ago goes."""
        v = h.values
        with self._lock:
            if v is None or (v.dynamic and not keep_dynamic) or v.problems:
                self._cache.pop(url, None)
                return
            if url not in self._cache and 0 < self.cache_size <= len(self._cache):
                del self._cache[min(self._cache, key=lambda k: self._cache[k][1])]
            self._cache[url] = (h, self._clock())

    def _secret(self, env: str, key: str, path: str) -> str:
        return self._env(env) + "/secrets/" + urllib.parse.quote(key, safe="") + _q(path)

    def secret(self, env: str, key: str, path: str = "") -> Optional[SecretInfo]:
        """``key``'s record as ``path``'s folder (the root by default) sees it, without its value:
        its version, comment, link kind and where it's set (``source``: its own, a base's or an
        import's). None when the folder has no such key."""
        try:
            return SecretInfo._of(self._call("GET", self._secret(env, key, path)) or {})
        except SecretsError as e:
            if e.status != 404:
                raise
            return None

    def stored_value(self, env: str, key: str, path: str = "") -> str:
        """``key``'s value as stored, references left as written (``resolve=false``). A reveal: the
        token needs ``reveal``, the read is audited, and it's never kept by ``cache_ttl``. A linked
        key's value still comes from its link. A key that doesn't read (sensitive, a link that
        failed) is a ``SecretsError`` with the code ``unresolved``; errors never hold the value."""
        url = self._env(env) + "/secrets/" + urllib.parse.quote(key, safe="") + "/value" + (_q(path) or "?")
        r = self._call("GET", url + ("" if url.endswith("?") else "&") + "resolve=false") or {}
        problems = r.get("problems") or []
        if problems:
            raise SecretsError(f"{key} doesn't read: {problems[0].get('problem')}", 409, "unresolved")
        value = r.get("value")
        if not isinstance(value, str):
            raise SecretsError(f"the answer for {key} has no value", 502)
        return value

    def set(self, env: str, key: str, value: str, path: str = "", comment: Optional[str] = None, message: Optional[str] = None) -> Dict[str, Any]:
        """Sets ``key`` to ``value`` in ``path``'s folder (the root by default), replacing a link the
        key had. Answers ``{change, secret, warnings}``: the change (None when the same value writes
        nothing) and the key's new version. A protected environment, or a folder that needs
        approval, is a ``SecretsError`` with the code ``approval_required`` (open a change request
        instead). Errors never hold the value. Drops the cached reads."""
        body: Dict[str, Any] = {"value": value, "link": None}
        if comment is not None:
            body["comment"] = comment
        if message:
            body["message"] = message
        try:
            return self._call("PUT", self._secret(env, key, path), body) or {}
        finally:
            self._drop_cache()

    def delete(self, env: str, key: str, path: str = "") -> Dict[str, Any]:
        """Deletes ``key`` from ``path``'s folder. Answers ``{deleted, change}``: a key that isn't
        there (or only shows through a base or an import) is ``deleted: False``, not an error;
        ``approval_required`` as for ``set``. Drops the cached reads."""
        try:
            w = self._call("DELETE", self._secret(env, key, path)) or {}
        except SecretsError as e:
            if e.status != 404:
                raise
            return {"deleted": False, "change": None}
        finally:
            self._drop_cache()
        return {"deleted": True, "change": w.get("change")}

    def _drop_cache(self) -> None:
        # Every kept read: a reference or an import elsewhere may follow the key.
        with self._lock:
            self._cache.clear()

    def _revalidate(self, url: str, token: str, hit: Any, keep_dynamic: bool = False, off: bool = False) -> Values:
        """One conditional read of ``url`` with ``token``: a 304 keeps ``hit``'s values. ``off``:
        the folder's claims are past what rolld takes, kept with the answer."""
        headers = {"Authorization": "Bearer " + token} if token else {}
        if hit and hit[0].digest:
            headers["If-None-Match"] = '"' + hit[0].digest + '"'
        a = self._open("GET", url + ("&" if "?" in url else "?") + "digest=1", headers)
        if a.status == 304 and hit:
            self._keep(url, replace(hit[0], off=off), keep_dynamic)
            return hit[0].values
        if a.status >= 300:
            raise _failure(a)
        text, etag = a.body, a.headers.get("ETag") or ""
        parsed = _parse_answer(text)
        if not isinstance(parsed, dict):
            raise SecretsError("the answer isn't a JSON object", 0, "invalid")
        v = Values._of(parsed)
        etag = etag.removeprefix("W/").strip('"')
        v.digest = v.digest or etag
        self._keep(url, _Held(values=v, digest=etag, off=off), keep_dynamic)
        return v

    def resolve(self, env: str, consumer: str, path: str = "") -> Values:
        """``env``'s values as ``consumer`` (``app:web``), what a running service gets: dynamic
        credentials' leases are the consumer's, and the read is the consumer's in the audit log."""
        return Values._of(self._call("POST", self._env(env) + "/resolve", {"consumer": consumer, "path": path or "/"}))

    def resolve_sealed(self, env: str, consumer: str, key: Any, path: str = "") -> Values:
        """``resolve`` with the values sealed to ``key`` (``generate_key``) on the server and opened
        here: they are never in the clear between the two. They open only as the project, ``env``,
        ``path`` and ``consumer`` asked for (a ``SecretsError`` with the code ``sealed_context`` for a box
        sealed for anything else)."""
        r = self._call("POST", self._env(env) + "/resolve", {"consumer": consumer, "path": path or "/", "seal_to": public_key(key), "seal_version": 2})
        # Opened only as what was asked: the context the answer carries isn't trusted.
        want = _seal_context(self.project_id(), env, path, consumer)
        if r.get("context") != want:
            raise SecretsError(f"the sealed values are for {r.get('context')}, not {want}", 502, "sealed_context")
        try:
            plain = open_sealed(r.get("sealed") or {}, key, want)
        except ValueError:
            raise SecretsError(f"the sealed values don't open as {want}", 502, "sealed_context") from None
        try:
            opened = json.loads(plain)
        except ValueError:
            opened = None
        if not isinstance(opened, dict):
            raise SecretsError("the sealed values aren't a map", 502)
        return Values._of(r, values=opened)

    def digest(self, env: str, path: str = "", since: Optional[str] = None, wait: float = 0) -> str:
        """Moves whenever ``env``'s values under ``path`` would; reads no value. With ``since`` and
        ``wait`` (seconds, at most 25, the server's limit), a long poll: it answers as soon as the digest differs from
        ``since``, or with the same one when ``wait`` runs out."""
        q = _q(path)
        if since and wait >= 1:
            # Under this client's own timeout, and the server's 25.
            q += ("&" if q else "?") + "since=" + urllib.parse.quote(since, safe="") + "&wait=" + str(int(max(1, min(wait, 25, self.timeout - 5))))
        return self._call("GET", self._env(env) + "/digest" + q)["digest"]

    def totp(self, env: str, key: str, path: str = "") -> "Totp":
        """The current one-time code of ``env``'s TOTP key ``key`` (docs/secrets.md, "TOTP keys").
        It needs reveal, as reading the seed does, and is audited without the code."""
        d = self._call("GET", self._env(env) + "/secrets/" + urllib.parse.quote(key, safe="") + "/totp" + _q(path))
        return Totp(code=d["code"], expires_at=d["expires_at"], period=d["period"])

    def transit(self, name: str) -> "Transit":
        """The project's encryption key ``name`` (docs/secrets.md, "Encryption keys"): data is
        encrypted, signed and HMACed by roll, and the key never leaves it."""
        return Transit(self, name)

    def renew(self, lease: str, ttl_minutes: Optional[int] = None) -> Dict[str, Any]:
        """Pushes a dynamic lease's expiry out by ``ttl_minutes`` (its link's TTL by default)."""
        body = {"ttl_minutes": ttl_minutes} if ttl_minutes else {}
        return self._call("POST", f"/v1/secrets/projects/{urllib.parse.quote(self.project_id(), safe='')}/leases/{urllib.parse.quote(lease, safe='')}/renew", body)

    def revoke(self, lease: str) -> None:
        """Ends a dynamic lease now (``DELETE …/leases/{id}``): its credential stops working."""
        self._call("DELETE", f"/v1/secrets/projects/{urllib.parse.quote(self.project_id(), safe='')}/leases/{urllib.parse.quote(lease, safe='')}")

    def watch(
        self,
        env: str,
        on_change: Callable[[Values], None],
        path: str = "",
        consumer: Optional[str] = None,
        every: float = 5.0,
        renew_every: float = 600.0,
        on_error: Optional[Callable[[Exception], None]] = None,
        stop: Optional[threading.Event] = None,
        revoke_on_stop: bool = False,
    ) -> None:
        """Calls ``on_change`` with the values now, then again whenever the digest moves, renewing
        the latest values' dynamic leases meanwhile (as ``roll run --watch`` does: each at two
        thirds of the life it has left, a failed renewal tried again with a backoff well before the
        lease ends; ``renew_every`` seconds for a lease whose end the answer doesn't say, a server
        before ``lease_ends``), until ``stop`` is set. With ``revoke_on_stop``, the leases a change
        replaced are revoked once ``on_change`` has taken the new values, and the current ones when
        ``stop`` is set, before ``watch`` returns (otherwise each ends with its TTL). Values that don't resolve never reach ``on_change``: what's running keeps the
        previous ones, and they're read again after a backoff until they resolve. Errors go to ``on_error`` and the watch goes on; a read that failed is
        tried again after a wait (``_watch_backoff``), and the watch never stops by itself."""
        stop = stop or threading.Event()
        fail = on_error or (lambda _e: None)
        last: Optional[str] = None
        # The latest values' leases: each one's end (ms), when it's next renewed (monotonic s) and
        # failures in a row. And those handed to on_change and not revoked (revoke_on_stop).
        due: Dict[str, List[Any]] = {}
        handed: set = set()
        every_ms = int(renew_every * 1000)
        now_ms = lambda: int(time.time() * 1000)  # noqa: E731
        # The digest moved, so a kept answer is the old one: only what changed since the values
        # this watch holds (``…/resolve`` has no delta route, so a consumer resolves the folder).
        answer = _Held()
        failures = 0  # rounds that failed in a row: the wait after one grows with them
        # A lease that can't be renewed: the next round reads again for a new credential, whatever
        # the digest says.
        reread = False
        while not stop.is_set():
            # A long poll: a change arrives within a second or two; ``every`` paces a server
            # without them. It never outlasts the next renewal.
            pause = every
            asked = time.monotonic()
            try:
                until_renew = max(1.0, min((d[1] for d in due.values()), default=asked + 25) - asked)
                try:
                    now = self.digest(env, path, since=last, wait=min(25.0, until_renew)) if last and not reread else self.digest(env, path)
                    if stop.is_set():
                        break  # stopped while the poll was held: nothing more is called back
                    v = None
                    if now != last or reread:
                        v = self.resolve(env, consumer, path) if consumer else self._delta_values(env, path, answer)
                        if v.problems:
                            # A read that failed: ``last`` stays, so it's read again after the
                            # backoff, whether or not the digest moves again (it may not when a
                            # link recovers), as ``roll run --watch`` does.
                            p = v.problems[0]
                            raise SecretsError(f"{env} doesn't resolve: {p.key}: {p.problem}", 409, "unresolved")
                except Exception as e:  # noqa: BLE001
                    # Never at once after a failed read: the digest still differs, so that would loop.
                    failures += 1
                    pause = _watch_backoff(e, failures, every)
                    raise
                failures = 0
                if last is not None and (now != last or time.monotonic() - asked >= 1):
                    pause = 0
                if v is not None:
                    reread = False
                    before, last = last, now
                    kept, due = due, {}
                    for lease in v.leases:
                        if lease in kept:
                            due[lease] = kept[lease]
                        else:
                            end = v.lease_ends.get(lease)
                            wait = _renew_in(end, now_ms(), every_ms)
                            if wait is not None:
                                due[lease] = [end, time.monotonic() + wait / 1000, 0]
                    if revoke_on_stop:
                        handed.update(v.leases)
                    try:
                        on_change(v)
                    except Exception:
                        if before is None:
                            last = None  # nothing running yet: try again next time
                        raise
                    # Taken: the leases it replaced are no longer in use.
                    for lease in [x for x in handed if x not in v.leases]:
                        handed.discard(lease)
                        try:
                            self.revoke(lease)
                        except Exception as e:  # noqa: BLE001
                            fail(e)
            except Exception as e:  # noqa: BLE001 - the watch goes on, as documented
                fail(e)
            # Never past the next renewal.
            soonest = min((d[1] for d in due.values()), default=None)
            if soonest is not None:
                pause = min(pause, max(0.0, soonest - time.monotonic()))
            if pause and stop.wait(pause):
                break
            for lease, d in list(due.items()):
                if d[1] > time.monotonic() or stop.is_set():
                    continue
                try:
                    end = self.renew(lease).get("expires_at")
                    d[0] = end if type(end) is int else d[0]
                    d[2] = 0
                    wait = _renew_in(d[0], now_ms(), every_ms)
                except Exception as e:  # noqa: BLE001
                    fail(e)
                    d[2] += 1
                    status = e.status if isinstance(e, SecretsError) else 0
                    after = min(e.retry_after, 3600) * 1000 if isinstance(e, SecretsError) and e.retry_after is not None else None
                    wait = _retry_in(d[2], d[0], now_ms(), after, random.random()) if _retryable(status) else None
                    reread = reread or (wait is None and _rereads(status))
                if wait is None:
                    del due[lease]
                else:
                    d[1] = time.monotonic() + wait / 1000
        for lease in handed:
            try:
                self.revoke(lease)
            except Exception:  # noqa: BLE001 - stopped: nothing more is called back
                pass


@dataclass(frozen=True)
class Totp:
    """A TOTP key's code and when it stops being valid (``expires_at`` in ms since the epoch: the
    end of its step). The code is a credential: don't log it."""

    code: str = field(repr=False)
    expires_at: int
    period: int


_TOTP_ALGORITHMS = {"SHA1": hashlib.sha1, "SHA256": hashlib.sha256, "SHA512": hashlib.sha512}


def _base32_seed(s: str) -> bytes:
    """RFC 4648 base32 as the server decodes it (crates/roll-secrets/src/totp.rs): any case,
    spaces and trailing padding ignored, any length, the bits left over dropped."""
    out, buf, bits = bytearray(), 0, 0
    for c in s.rstrip("="):
        if c == " ":
            continue
        if "A" <= c <= "Z" or "a" <= c <= "z":
            v = (ord(c) & ~0x20) - ord("A")
        elif "2" <= c <= "7":
            v = ord(c) - ord("2") + 26
        else:
            raise ValueError("a TOTP seed is an otpauth://totp/ URI or base32")
        buf, bits = (buf << 5) | v, bits + 5
        if bits >= 8:
            bits -= 8
            out.append(buf >> bits)
            buf &= (1 << bits) - 1
    return bytes(out)


def totp_at(seed: str, at: Optional[float] = None) -> Totp:
    """The code of ``seed`` (an ``otpauth://totp/`` URI or bare base32: SHA1, 6 digits, 30 s) at
    ``at`` (Unix seconds; now by default), as the server computes it (RFC 6238): for a seed a sealed
    resolve already gave. Errors never quote the seed."""
    seed = seed.strip()
    alg, digits, period, raw = "SHA1", 6, 30, seed
    if seed[:10].lower() == "otpauth://":
        if seed[:15].lower() != "otpauth://totp/":
            raise ValueError("an otpauth URI must be otpauth://totp/… (HOTP isn't supported)")
        q = urllib.parse.parse_qs(urllib.parse.urlsplit(seed).query)
        raw = (q.get("secret") or [""])[0]
        if not raw:
            raise ValueError("an otpauth URI needs ?secret=")
        alg = (q.get("algorithm") or ["SHA1"])[0].upper()
        if alg not in _TOTP_ALGORITHMS:
            raise ValueError("algorithm must be SHA1, SHA256 or SHA512")
        try:
            digits = int((q.get("digits") or ["6"])[0])
            period = int((q.get("period") or ["30"])[0])
        except ValueError:
            raise ValueError("digits and period are numbers") from None
        if not 6 <= digits <= 8:
            raise ValueError("digits must be 6–8")
        if not 15 <= period <= 120:
            raise ValueError("period must be 15–120 seconds")
    secret = _base32_seed(raw)
    if not 10 <= len(secret) <= 128:
        raise ValueError("a TOTP secret is 16–205 base32 characters (80–1024 bits)")
    unix = int(time.time() if at is None else at)
    h = _hmac.new(secret, (unix // period).to_bytes(8, "big"), _TOTP_ALGORITHMS[alg]).digest()
    o = h[-1] & 0x0F
    n = (int.from_bytes(h[o : o + 4], "big") & 0x7FFFFFFF) % 10**digits
    return Totp(code=str(n).zfill(digits), expires_at=(unix // period + 1) * period * 1000, period=period)


class Transit:
    """One encryption key, as ``@roll/secrets``' ``transit(name)``: bytes or text in, base64 on the
    wire, bytes back from ``decrypt``."""

    def __init__(self, client: Client, name: str):
        self._client, self.name = client, name

    def _at(self, op: str) -> str:
        return f"/v1/secrets/projects/{urllib.parse.quote(self._client.project_id(), safe='')}/transit/{urllib.parse.quote(self.name, safe='')}/{op}"

    @staticmethod
    def _bytes(data: Any) -> bytes:
        return data.encode() if isinstance(data, str) else bytes(data)

    def encrypt(self, data: Any, context: Optional[str] = None) -> str:
        """The ciphertext (``roll:v<n>:…``); ``context``, when given, must be given to decrypt it."""
        return self._client._call("POST", self._at("encrypt"), {"plaintext": base64.b64encode(self._bytes(data)).decode(), "context": context})["ciphertext"]

    def decrypt(self, ciphertext: str, context: Optional[str] = None) -> bytes:
        """The plaintext (audited, as a reveal)."""
        return base64.b64decode(self._client._call("POST", self._at("decrypt"), {"ciphertext": ciphertext, "context": context})["plaintext"])

    def sign(self, data: Any) -> str:
        """An Ed25519 signature over the bytes as given: anyone with ``public_keys`` checks it."""
        return self._client._call("POST", self._at("sign"), {"input": base64.b64encode(self._bytes(data)).decode()})["signature"]

    def verify(self, data: Any, signature: str) -> bool:
        return bool(self._client._call("POST", self._at("verify"), {"input": base64.b64encode(self._bytes(data)).decode(), "signature": signature})["valid"])

    def hmac(self, data: Any) -> str:
        """HMAC-SHA256, the same for the same input: a lookup column over encrypted fields."""
        return self._client._call("POST", self._at("hmac"), {"input": base64.b64encode(self._bytes(data)).decode()})["hmac"]

    def public_keys(self) -> List[Dict[str, Any]]:
        """An Ed25519 key's public halves, every version (``public_key``, ``pem``, ``jwk``)."""
        return self._client._call("GET", self._at("public"))


def login(api: str, identity: str, oidc_token: str) -> Client:
    """Exchanges a workload's own OIDC token for a short-lived roll token through workload identity
    (docs/secrets.md, "Workload identities"): nothing long-lived in the workload's settings. The
    client logs in again with the same OIDC token before its roll token ends (``from_env`` reads a
    fresh OIDC token each time; ``login_with_identity`` takes where to get one)."""
    return login_with_identity(api, identity, lambda: oidc_token)


def login_with_identity(api: str, identity: str, token_source: Callable[[], str], project: Optional[str] = None, timeout: float = 30.0, cache_ttl: float = 0.0, insecure_http: Optional[bool] = None) -> Client:
    """A client logged in as the workload identity ``identity``, as ``from_env`` makes one:
    ``token_source`` is called for a fresh OIDC token at each login (this first one, then before the
    roll token ends and when the server refuses it), so a token file that's replaced on disk keeps
    working. ``oidc_token_from_env`` is the source ``from_env`` uses. Raises ``SecretsError`` when
    the first login fails. ``insecure_http`` as ``Client``'s."""
    return _login_with_proof(api, identity, lambda: {"token": token_source().strip()}, project, timeout, cache_ttl, insecure_http)


def login_aws(api: str, identity: str, region: str = "", server_id: str = "") -> Client:
    """Logs in as an AWS identity (docs/secrets.md, "AWS IAM") with the machine's own AWS credentials
    (the standard chain, read again for each login): a GetCallerIdentity signed for ``region``
    (empty: STS's global endpoint) naming ``server_id`` (empty: the API's URL), which roll sends to
    STS."""
    env = lambda k: (os.environ.get(k) or "").strip()  # noqa: E731
    return _login_with_proof(api, identity, _aws_proof(api, region, server_id, env))


def _aws_proof(api: str, region: str, server_id: str, env: Callable[[str], str]) -> Callable[[], Dict[str, Any]]:
    server_id = server_id or api.rstrip("/")
    return lambda: {"aws": aws_signed_request(_aws_credentials(env), region, server_id, time.time())}


def _login_with_proof(api: str, identity: str, source: Callable[[], Dict[str, Any]], project: Optional[str] = None, timeout: float = 30.0, cache_ttl: float = 0.0, insecure_http: Optional[bool] = None) -> Client:
    """A client logged in with what ``source`` gives at each login: an OIDC token or a signed AWS request."""
    c = Client(api, "", project=project, timeout=timeout, cache_ttl=cache_ttl, insecure_http=insecure_http)
    c._login = _Relogin(identity, source)
    c._login.token(c, stale="")
    return c


# The names the Ansible collection used before these were public.
_logged_in = login_with_identity


class _Relogin:
    """Keeps a logged-in client's token fresh: a new login once less than a fifth of its life (at
    least a minute) is left, or when the server refuses it."""

    def __init__(self, identity: str, source: Callable[[], Dict[str, Any]]):
        self.identity = identity
        self.source = source
        self.lock = threading.Lock()
        self.issued = self.expires = 0.0

    def token(self, c: Client, stale: Optional[str] = None) -> str:
        with self.lock:
            margin = max(60.0, (self.expires - self.issued) / 5)
            # An answer without an expiry is renewed only when the server refuses it.
            ending = self.expires > 0 and time.time() > self.expires - margin
            refused = stale == c.token
            if refused or ending:
                try:
                    r = Client(c.api, "", timeout=c.timeout, insecure_http=c.insecure_http)._send("", "POST", "/v1/secrets/login", {"identity": self.identity, **self.source()})
                except Exception:
                    # Renewing early that fails keeps the token it has until it really ends.
                    if refused or time.time() >= self.expires:
                        raise
                    return c.token
                if not r or not r.get("token"):
                    raise SecretsError("the login answered no token", 502)
                c.token, self.issued, self.expires = r["token"], time.time(), (r.get("expires_at") or 0) / 1000
                if not c.project:
                    c.project = r.get("project")
            return c.token


def from_env() -> Client:
    """A client as ``roll run`` makes one: ROLL_API_URL, then ROLL_TOKEN, or ROLL_IDENTITY with the
    workload's OIDC token from ROLL_OIDC_TOKEN, ROLL_OIDC_TOKEN_FILE (a Kubernetes projected token)
    or GitHub Actions (``permissions: id-token: write``; audience ROLL_OIDC_AUDIENCE, default the
    API's URL); without one (or with ROLL_IDENTITY_KIND=aws), a GetCallerIdentity signed with the
    machine's AWS credentials, naming ROLL_AWS_SERVER_ID (default the API's URL). ROLL_PROJECT names
    the project when the token doesn't."""
    env = lambda k: (os.environ.get(k) or "").strip()  # noqa: E731
    api = env("ROLL_API_URL")
    if not api:
        raise SecretsError("ROLL_API_URL isn't set", 400, "config")
    if env("ROLL_TOKEN"):
        c = Client(api, env("ROLL_TOKEN"))
    elif env("ROLL_IDENTITY"):
        # The OIDC token is read again for each login (a projected token is replaced on disk).
        kind = env("ROLL_IDENTITY_KIND")
        if kind not in ("", "aws", "oidc"):
            raise SecretsError("ROLL_IDENTITY_KIND is aws or oidc, not " + kind, 400, "config")
        oidc = any(env(k) for k in ("ROLL_OIDC_TOKEN", "ROLL_OIDC_TOKEN_FILE", "ACTIONS_ID_TOKEN_REQUEST_URL"))
        if kind == "aws" or (kind == "" and not oidc):
            c = _login_with_proof(api, env("ROLL_IDENTITY"), _aws_proof(api, _aws_region(env), env("ROLL_AWS_SERVER_ID"), env))
        else:
            c = login_with_identity(api, env("ROLL_IDENTITY"), lambda: oidc_token_from_env(api, env))
    else:
        raise SecretsError("set ROLL_TOKEN, or ROLL_IDENTITY for a workload identity", 400, "config")
    if env("ROLL_PROJECT"):
        c.project = env("ROLL_PROJECT")
    return c


def oidc_token_from_env(api: str, getenv: Optional[Callable[[str], str]] = None) -> str:
    """The workload's OIDC token as ``from_env`` finds it: ROLL_OIDC_TOKEN, the file
    ROLL_OIDC_TOKEN_FILE names (read now), or GitHub Actions' for the audience ROLL_OIDC_AUDIENCE
    (default ``api``). ``getenv`` reads a setting (the process's environment, stripped, by
    default). Raises ``SecretsError`` with the code ``config`` when there's none."""
    env = getenv or (lambda k: (os.environ.get(k) or "").strip())
    if env("ROLL_OIDC_TOKEN"):
        return env("ROLL_OIDC_TOKEN")
    if env("ROLL_OIDC_TOKEN_FILE"):
        with open(env("ROLL_OIDC_TOKEN_FILE"), encoding="utf-8") as f:
            return f.read()
    url, bearer = env("ACTIONS_ID_TOKEN_REQUEST_URL"), env("ACTIONS_ID_TOKEN_REQUEST_TOKEN")
    if not url or not bearer:
        raise SecretsError("ROLL_IDENTITY is set but there's no OIDC token: set ROLL_OIDC_TOKEN or ROLL_OIDC_TOKEN_FILE, or run in GitHub Actions with `permissions: id-token: write`", 400, "config")
    # The server's own URL by default: a token minted for one roll server isn't good at another.
    audience = env("ROLL_OIDC_AUDIENCE") or api.rstrip("/")
    req = urllib.request.Request(url + ("&" if "?" in url else "?") + "audience=" + urllib.parse.quote(audience, safe=""))
    req.add_header("Authorization", "Bearer " + bearer)
    try:
        with _outside.open(req, timeout=30) as res:
            value = json.loads(res.read(64 << 10)).get("value")
    except (urllib.error.URLError, ValueError):
        value = None
    if not value:
        raise SecretsError("GitHub Actions didn't give its OIDC token (does the job have `permissions: id-token: write`?)", 502, "oidc")
    return value


_oidc_token = oidc_token_from_env


# An AWS identity's login (docs/secrets.md, "AWS IAM"): the machine's own AWS credentials sign an
# sts:GetCallerIdentity that roll sends to STS, as Vault's AWS auth (IAM method) does. Credentials
# come from the standard chain: the environment, the shared files' profile (static keys), a web
# identity token (IRSA), the container endpoint (ECS task roles, EKS Pod Identity), then IMDSv2.

_AWS_BODY = "Action=GetCallerIdentity&Version=2011-06-15"
_AWS_CONTENT_TYPE = "application/x-www-form-urlencoded; charset=utf-8"


def _sigv4(creds: Dict[str, str], region: str, service: str, method: str, path: str, query: str, headers: Dict[str, str], payload: str, amz_date: str) -> str:
    """The Authorization header of a Signature Version 4 request: every header (lowercase names) is
    signed, and ``query`` is already canonical."""
    names = sorted(headers)
    canonical = "".join(f"{k}:{headers[k].strip()}\n" for k in names)
    signed = ";".join(names)
    request = "\n".join([method, path, query, canonical, signed, hashlib.sha256(payload.encode()).hexdigest()])
    day = amz_date[:8]
    scope = f"{day}/{region}/{service}/aws4_request"
    to_sign = "\n".join(["AWS4-HMAC-SHA256", amz_date, scope, hashlib.sha256(request.encode()).hexdigest()])
    key = ("AWS4" + creds["secret"]).encode()
    for part in (day, region, service, "aws4_request"):
        key = _hmac.new(key, part.encode(), hashlib.sha256).digest()
    signature = _hmac.new(key, to_sign.encode(), hashlib.sha256).hexdigest()
    return f"AWS4-HMAC-SHA256 Credential={creds['key']}/{scope}, SignedHeaders={signed}, Signature={signature}"


def _sts_endpoint(region: str) -> "tuple[str, str]":
    if not region:
        return "sts.amazonaws.com", "us-east-1"
    if region.startswith("cn-"):
        return f"sts.{region}.amazonaws.com.cn", region
    return f"sts.{region}.amazonaws.com", region


def aws_signed_request(creds: Dict[str, str], region: str, server_id: str, at: float) -> Dict[str, Any]:
    """A signed GetCallerIdentity for roll to send on (``creds``: ``key``, ``secret``, ``token``),
    naming ``server_id`` in X-Roll-Server-ID (signed, so it can't be replayed at another server)."""
    host, signing_region = _sts_endpoint(region)
    amz_date = time.strftime("%Y%m%dT%H%M%SZ", time.gmtime(at))
    headers = {"content-type": _AWS_CONTENT_TYPE, "host": host, "x-amz-date": amz_date, "x-roll-server-id": server_id}
    if creds.get("token"):
        headers["x-amz-security-token"] = creds["token"]
    auth = _sigv4(creds, signing_region, "sts", "POST", "/", "", headers, _AWS_BODY, amz_date)
    return {"method": "POST", "url": f"https://{host}/", "headers": {**headers, "authorization": auth}, "body": _AWS_BODY}


def _aws_file(env: Callable[[str], str], var: str, name: str) -> str:
    return env(var) or os.path.join(os.path.expanduser("~"), ".aws", name)


def _profile(env: Callable[[str], str]) -> str:
    return env("AWS_PROFILE") or env("AWS_DEFAULT_PROFILE") or "default"


def _config_section(env: Callable[[str], str]) -> str:
    p = _profile(env)
    return "default" if p == "default" else "profile " + p


def _profile_value(path: str, section: str, key: str) -> str:
    try:
        with open(path, encoding="utf-8") as f:
            lines = f.read().splitlines()
    except OSError:
        return ""
    inside = False
    for line in (l.strip() for l in lines):
        if line.startswith("[") and line.endswith("]"):
            inside = line[1:-1].strip() == section
        elif inside and "=" in line and line.split("=", 1)[0].strip() == key:
            return line.split("=", 1)[1].strip()
    return ""


def _aws_region(env: Callable[[str], str]) -> str:
    return env("AWS_REGION") or env("AWS_DEFAULT_REGION") or _profile_value(_aws_file(env, "AWS_CONFIG_FILE", "config"), _config_section(env), "region")


def _xml_text(doc: str, tag: str) -> str:
    start = doc.find(f"<{tag}>")
    end = doc.find(f"</{tag}>", start)
    return doc[start + len(tag) + 2:end].strip() if start >= 0 and end >= 0 else ""


def _container_url_ok(url: str) -> bool:
    import ipaddress

    u = urllib.parse.urlsplit(url)
    if u.scheme == "https":
        return True
    if u.scheme != "http" or not u.hostname:
        return False
    if u.hostname == "localhost":
        return True
    try:
        ip = ipaddress.ip_address(u.hostname)
    except ValueError:
        return False
    return ip.is_loopback or str(ip) in ("169.254.170.2", "169.254.170.23", "fd00:ec2::23")


def _fetch(req: urllib.request.Request, what: str, timeout: float) -> bytes:
    try:
        with _outside.open(req, timeout=timeout) as res:
            return res.read(64 << 10)
    except urllib.error.HTTPError as e:
        raise SecretsError(f"{what} answered {e.code}", 502, "aws") from None
    except (urllib.error.URLError, OSError) as e:
        raise SecretsError(f"can't reach {what}: {e}", 502, "aws") from None


def _creds_json(body: bytes, what: str) -> Dict[str, str]:
    try:
        v = json.loads(body)
    except ValueError:
        v = {}
    if not v.get("AccessKeyId") or not v.get("SecretAccessKey"):
        raise SecretsError(f"{what} answered no credentials", 502, "aws")
    return {"key": v["AccessKeyId"], "secret": v["SecretAccessKey"], "token": v.get("Token") or ""}


def _aws_credentials(env: Callable[[str], str]) -> Dict[str, str]:
    if env("AWS_ACCESS_KEY_ID") and env("AWS_SECRET_ACCESS_KEY"):
        return {"key": env("AWS_ACCESS_KEY_ID"), "secret": env("AWS_SECRET_ACCESS_KEY"), "token": env("AWS_SESSION_TOKEN")}
    shared, cfg, section = _aws_file(env, "AWS_SHARED_CREDENTIALS_FILE", "credentials"), _aws_file(env, "AWS_CONFIG_FILE", "config"), _config_section(env)
    value = lambda k: _profile_value(shared, _profile(env), k) or _profile_value(cfg, section, k)  # noqa: E731
    if value("aws_access_key_id") and value("aws_secret_access_key"):
        return {"key": value("aws_access_key_id"), "secret": value("aws_secret_access_key"), "token": value("aws_session_token")}
    if env("AWS_PROFILE") and not env("AWS_WEB_IDENTITY_TOKEN_FILE"):
        raise SecretsError(f"AWS profile {_profile(env)} has no access keys: roll reads a profile's static keys (for SSO, `eval \"$(aws configure export-credentials --format env)\"` first)", 400, "config")
    # IRSA: the pod's projected token for the role, exchanged with STS (unsigned).
    if env("AWS_WEB_IDENTITY_TOKEN_FILE") and env("AWS_ROLE_ARN"):
        with open(env("AWS_WEB_IDENTITY_TOKEN_FILE"), encoding="utf-8") as f:
            token = f.read().strip()
        host, _ = _sts_endpoint(_aws_region(env))
        form = {"Action": "AssumeRoleWithWebIdentity", "Version": "2011-06-15", "RoleArn": env("AWS_ROLE_ARN"), "RoleSessionName": env("AWS_ROLE_SESSION_NAME") or f"roll-{int(time.time())}", "WebIdentityToken": token}
        req = urllib.request.Request(f"https://{host}/", data=urllib.parse.urlencode(form).encode(), headers={"Content-Type": _AWS_CONTENT_TYPE}, method="POST")
        doc = _fetch(req, "STS (the web identity)", 10).decode("utf-8", "replace")
        creds = _xml_text(doc, "Credentials")
        if not creds:
            raise SecretsError("STS answered no credentials for the web identity", 502, "aws")
        return {"key": _xml_text(creds, "AccessKeyId"), "secret": _xml_text(creds, "SecretAccessKey"), "token": _xml_text(creds, "SessionToken")}
    # ECS task roles (relative) and EKS Pod Identity (full, with a token).
    rel = env("AWS_CONTAINER_CREDENTIALS_RELATIVE_URI")
    endpoint = "http://169.254.170.2" + rel if rel else env("AWS_CONTAINER_CREDENTIALS_FULL_URI")
    if endpoint:
        if not _container_url_ok(endpoint):
            raise SecretsError(f"the container credentials endpoint is local or https, not {endpoint}", 400, "config")
        req = urllib.request.Request(endpoint)
        auth = env("AWS_CONTAINER_AUTHORIZATION_TOKEN")
        if env("AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE"):
            with open(env("AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE"), encoding="utf-8") as f:
                auth = f.read().strip()
        if auth:
            req.add_header("Authorization", auth)
        return _creds_json(_fetch(req, "the container credentials endpoint", 5), "the container endpoint")
    if env("AWS_EC2_METADATA_DISABLED").lower() == "true":
        raise SecretsError("no AWS credentials (and the instance metadata service is off)", 400, "config")
    # IMDSv2: a session token, the instance profile's role, its credentials.
    base = (env("AWS_EC2_METADATA_SERVICE_ENDPOINT") or "http://169.254.169.254").rstrip("/")
    what = "the instance metadata service (no AWS credentials in the environment, a profile, a web identity or a container)"
    token = _fetch(urllib.request.Request(base + "/latest/api/token", method="PUT", headers={"X-aws-ec2-metadata-token-ttl-seconds": "300"}), what, 2).decode()
    path = base + "/latest/meta-data/iam/security-credentials/"
    roles = _fetch(urllib.request.Request(path, headers={"X-aws-ec2-metadata-token": token}), what, 2).decode().split("\n")
    if not roles[0].strip():
        raise SecretsError("the instance has no instance profile", 400, "config")
    body = _fetch(urllib.request.Request(path + urllib.parse.quote(roles[0].strip()), headers={"X-aws-ec2-metadata-token": token}), what, 2)
    return _creds_json(body, "the instance metadata service")


# Sealed boxes, as crates/roll-seal makes them: ``v`` 1 is roll-seal-v1, X25519 between a fresh key
# pair and the recipient's 32-byte key; ``v`` 2 is roll-seal-v2-p256, ECDH on P-256 with the
# recipient's 65-byte uncompressed point (what a FIPS build of rolld seals with). Both then take
# HKDF-SHA256 with salt epk ‖ recipient and the format's name as info into an AES-256-GCM key, a
# random 12-byte nonce, and the context as the associated data.


def _b64(b: bytes) -> str:
    return base64.urlsafe_b64encode(b).rstrip(b"=").decode()


def _unb64(s: str) -> bytes:
    return base64.urlsafe_b64decode(s + "=" * (-len(s) % 4))


def generate_key(p256: bool = False) -> Any:
    """A key a sealed resolve is sealed to: X25519, or with ``p256`` a P-256 key (roll-seal-v2-p256,
    which a FIPS build of rolld needs). Keep it in the process."""
    if p256:
        from cryptography.hazmat.primitives.asymmetric import ec

        return ec.generate_private_key(ec.SECP256R1())
    from cryptography.hazmat.primitives.asymmetric.x25519 import X25519PrivateKey

    return X25519PrivateKey.generate()


def _is_p256(key: Any) -> bool:
    from cryptography.hazmat.primitives.asymmetric import ec

    return isinstance(key, ec.EllipticCurvePrivateKey) and isinstance(key.curve, ec.SECP256R1)


def _public_bytes(key: Any) -> bytes:
    from cryptography.hazmat.primitives.serialization import Encoding, PublicFormat

    if _is_p256(key):
        return key.public_key().public_bytes(Encoding.X962, PublicFormat.UncompressedPoint)
    return key.public_key().public_bytes(Encoding.Raw, PublicFormat.Raw)


def public_key(key: Any) -> str:
    """The base64url public key of ``key``: what ``resolve_sealed`` sends (X25519's 32 bytes, or
    P-256's 65-byte uncompressed point)."""
    return _b64(_public_bytes(key))


def open_sealed(box: Dict[str, Any], key: Any, context: str) -> bytes:
    """Opens a box sealed to ``key`` for ``context`` (a ``v`` 1 box with an X25519 key, a ``v`` 2 box
    with a P-256 key); raises ValueError when it doesn't open."""
    from cryptography.hazmat.primitives import hashes
    from cryptography.hazmat.primitives.asymmetric import ec
    from cryptography.hazmat.primitives.asymmetric.x25519 import X25519PrivateKey, X25519PublicKey
    from cryptography.hazmat.primitives.ciphers.aead import AESGCM
    from cryptography.hazmat.primitives.kdf.hkdf import HKDF

    try:
        epk, nonce, ct = _unb64(box["epk"]), _unb64(box["nonce"]), _unb64(box["ct"])
        # ``v`` is compared whole: True and 1.0 aren't version 1.
        v = box.get("v")
        if type(v) is not int or v not in (1, 2) or len(nonce) != 12 or len(ct) < 16:
            raise ValueError
        if v == 1:
            if not isinstance(key, X25519PrivateKey) or len(epk) != 32:
                raise ValueError
            shared = key.exchange(X25519PublicKey.from_public_bytes(epk))
            info = b"roll-seal-v1"
        else:
            if not _is_p256(key) or len(epk) != 65:
                raise ValueError
            shared = key.exchange(ec.ECDH(), ec.EllipticCurvePublicKey.from_encoded_point(ec.SECP256R1(), epk))
            info = b"roll-seal-v2-p256"
        if not any(shared):
            raise ValueError
        k = HKDF(algorithm=hashes.SHA256(), length=32, salt=epk + _public_bytes(key), info=info).derive(shared)
        return AESGCM(k).decrypt(nonce, ct, context.encode())
    except Exception:  # noqa: BLE001 - any failure is the same answer
        raise ValueError("the box doesn't open") from None
