import base64
import json
import os
import threading
import time
import unittest
import urllib.parse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from typing import List, Optional
from unittest import mock

from cryptography.hazmat.primitives.asymmetric.x25519 import X25519PrivateKey

import roll_secrets
from roll_secrets import _unb64

# A box sealed by rolld's seal_to with a fixed key, as a seal_version 2 resolve of prj_a's
# production root for app:web is: the same vector as sdk/go/secrets.
KEY = X25519PrivateKey.from_private_bytes(_unb64("AQIDBAUGBwgJCgsMDQ4PEBESExQVFhcYGRobHB0eHyA"))
CONTEXT = "roll-secrets:v2:prj_a:production:/:app:web"
BOX = {"v": 1, "epk": "4VGo4G8Cos9YLaeRaeO2xuzOOYy2BYe7w9MvFEJjp3Y", "nonce": "ULZjxqgWrPvCD7rT", "ct": "eiOEoWgfJ3dsUzohRzqbLtxVLfxr63k6nxqE-c28sVf68sWmj_IIV0rLvi8YHEM"}
# @roll/secrets' own vector (packages/secrets/test/seal.test.ts): sealed by rolld
# (crates/roll-secrets/src/crypto.rs seal_to, through POST …/resolve with seal_to) to the same key.
FROM_RUST_CONTEXT = "roll-secrets:prj_fzuo337olof3:sdk-vector:app:web"
FROM_RUST = {"v": 1, "epk": "9PO9fuY7QZoMBtaL5PMjpi6H10M9S1AwI39B8G0vFwU", "nonce": "ksbfrm7uIhUUg1Fd", "ct": "ynCWA9hcEEbY57aJSraE_2EF7dVVVHEZcQKs45UeXnOWMVc3Fg6lLgCp2YO8kBSphzOUGSYDPA1XdwZl6A7UrOU"}
# Its seal_version 2 vector: the same values, sealed for the folder /api.
FROM_RUST_V2 = {"v": 1, "epk": "tlPdavb3YZY1q4NDLlEHzoaXY9yfJfyqjs_-8xU0Zlc", "nonce": "pFQ_N3bty1ao5Qsw", "ct": "Jyma6EjgodjfWNIok_lLow6nn_Bi4GMlvkaulkA91qcagBdp_6M_yIqi_we2qtxN7Q4Psl1UY2lCe07qr8M5VXw"}


class Printing(unittest.TestCase):
    def test_printing_never_shows_a_value_or_the_token(self):
        v = roll_secrets.Values(values={"DB_PASSWORD": "fake-pw-not-real"})
        c = roll_secrets.Client("https://api.roll.example", "rlt_fake_token_not_real", project="prj_1")
        for s in (repr(v), str(v), repr(c), str(c), f"{v!r} {c!r}"):
            self.assertNotIn("fake-pw-not-real", s)
            self.assertNotIn("rlt_fake_token_not_real", s)
        self.assertIn("DB_PASSWORD", repr(v))


class Unanswered(unittest.TestCase):
    def test_no_answer_is_a_secrets_error_never_naming_the_token(self):
        # Nothing listens on port 1: the connection is refused at once.
        c = roll_secrets.Client("http://127.0.0.1:1", "rlt_fake_token", project="prj_a", retries=0)
        with self.assertRaises(roll_secrets.SecretsError) as e:
            c.values("staging")
        self.assertEqual((e.exception.status, e.exception.code), (0, "io"))
        self.assertIsNotNone(e.exception.__cause__)
        self.assertNotIn("rlt_fake_token", str(e.exception))
        with self.assertRaises(roll_secrets.SecretsError) as e:
            roll_secrets.Client("http://api.roll.example", "rlt_fake_token", insecure_http=False)
        self.assertEqual(e.exception.code, "config", "plain http:// elsewhere is refused")


class SealedBoxes(unittest.TestCase):
    def test_a_box_sealed_by_roll_opens_only_for_its_context(self):
        self.assertEqual(roll_secrets.public_key(KEY), "B6N8vBQgk8i3VdwbEOhstCY3StFqqFPtC9_AsrhtHHw")
        self.assertEqual(roll_secrets.open_sealed(FROM_RUST, KEY, FROM_RUST_CONTEXT), b'{"DATABASE_URL":"postgres://app:hunter2@db/main"}')
        with self.assertRaises(ValueError):
            roll_secrets.open_sealed(FROM_RUST, KEY, "roll-secrets:prj_fzuo337olof3:sdk-vector:app:api")
        v2 = roll_secrets._seal_context("prj_fzuo337olof3", "sdk-vector", "/api/", " app:web")
        self.assertEqual(roll_secrets.open_sealed(FROM_RUST_V2, KEY, v2), b'{"DATABASE_URL":"postgres://app:hunter2@db/main"}')
        with self.assertRaises(ValueError):
            roll_secrets.open_sealed(FROM_RUST_V2, KEY, roll_secrets._seal_context("prj_fzuo337olof3", "sdk-vector", "", "app:web"))
        self.assertEqual(roll_secrets.open_sealed(BOX, KEY, CONTEXT), b'{"DB_URL":"postgres://db/shop"}')
        with self.assertRaises(ValueError):
            roll_secrets.open_sealed(BOX, KEY, "roll-secrets:prj_a:staging:app:web")
        with self.assertRaises(ValueError):
            roll_secrets.open_sealed(BOX, roll_secrets.generate_key(), CONTEXT)

    def test_a_p256_box_opens_only_for_its_context_and_key(self):
        # roll-seal-v2-p256: the vector @roll/secrets sealed (sdk/testdata/seal-v2-p256.json) to the
        # P-256 key whose secret is the bytes 1..32.
        from cryptography.hazmat.primitives.asymmetric import ec

        with open(os.path.join(os.path.dirname(__file__), "..", "..", "..", "testdata", "seal-v2-p256.json")) as f:
            vector = json.load(f)
        key = ec.derive_private_key(int.from_bytes(bytes(range(1, 33)), "big"), ec.SECP256R1())
        self.assertEqual(roll_secrets.public_key(key), vector["public_key"])
        context = roll_secrets._seal_context("prj_fzuo337olof3", "sdk-vector", "/api", "app:web")
        self.assertEqual(json.loads(roll_secrets.open_sealed(vector["sealed"], key, context)), vector["values"])
        with self.assertRaises(ValueError):
            roll_secrets.open_sealed(vector["sealed"], key, roll_secrets._seal_context("prj_fzuo337olof3", "sdk-vector", "", "app:web"))
        # ``v`` is the curve: the box called v1, or an X25519 key, opens nothing.
        with self.assertRaises(ValueError):
            roll_secrets.open_sealed({**vector["sealed"], "v": 1}, key, context)
        with self.assertRaises(ValueError):
            roll_secrets.open_sealed(vector["sealed"], KEY, context)
        mine = roll_secrets.generate_key(p256=True)
        self.assertEqual(len(roll_secrets.public_key(mine)), 87)
        with self.assertRaises(ValueError):
            roll_secrets.open_sealed(vector["sealed"], mine, context)


class Totp(unittest.TestCase):
    def test_codes_match_rfc_6238(self):
        # RFC 6238, Appendix B: each algorithm's own test seed, 8 digits, 30 s steps.
        seeds = {"SHA1": b"12345678901234567890", "SHA256": b"12345678901234567890123456789012", "SHA512": b"1234567890" * 6 + b"1234"}
        vectors = [(59, ("94287082", "46119246", "90693936")), (1111111109, ("07081804", "68084774", "25091201")), (1234567890, ("89005924", "91819424", "93441116")), (20000000000, ("65353130", "77737706", "47863826"))]
        for i, (alg, seed) in enumerate(seeds.items()):
            uri = f"otpauth://totp/roll:test?secret={base64.b32encode(seed).decode()}&algorithm={alg}&digits=8"
            for at, codes in vectors:
                self.assertEqual(roll_secrets.totp_at(uri, at).code, codes[i], f"{alg} at {at}")
        # Bare base32: SHA1, 6 digits, 30 s.
        self.assertEqual(roll_secrets.totp_at("gezd gnbv gy3t qojq gezd gnbv gy3t qojq", 59), roll_secrets.Totp("287082", 60_000, 30))
        # Any length the server takes: a 17th character's bits are dropped, as rolld drops them.
        self.assertEqual(roll_secrets.totp_at("GEZDGNBVGY3TQOJQA", 59), roll_secrets.totp_at("GEZDGNBVGY3TQOJQ", 59))
        with self.assertRaises(ValueError) as e:
            roll_secrets.totp_at("otpauth://totp/x?secret=GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ&digits=9")
        self.assertNotIn("GEZD", str(e.exception))
        self.assertNotIn("287082", repr(roll_secrets.totp_at("GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ", 59)))


class Rolld(BaseHTTPRequestHandler):
    """rolld as the client sees it: a workload identity's login, whoami, values, a sealed resolve,
    and a digest that moves when the values change."""

    state = {"digest": "d1", "value": "one", "token": "rlt_workload", "logins": 0}

    def log_message(self, *_):
        pass

    def answer(self, code, body=None):
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.end_headers()
        if body is not None:
            self.wfile.write(json.dumps(body).encode())

    def body(self):
        return json.loads(self.rfile.read(int(self.headers.get("Content-Length") or 0)) or b"{}")

    def do_POST(self):
        env = "/v1/secrets/projects/prj_a/environments/production"
        if self.path == "/v1/secrets/login":
            b = self.body()
            if (b.get("identity"), b.get("token")) != ("idn_ci", "the-oidc-token"):
                return self.answer(401, {"error": "no identity idn_ci takes this token", "code": "unauthorized"})
            Rolld.state["logins"] += 1
            return self.answer(200, {"token": Rolld.state["token"], "project": "prj_a", "expires_at": int(time.time() * 1000) + 3_600_000})
        if self.headers.get("Authorization") != "Bearer " + Rolld.state["token"]:
            return self.answer(401)
        if self.path == env + "/resolve":
            b = self.body()
            if (b.get("consumer"), b.get("seal_to"), b.get("seal_version")) != ("app:web", roll_secrets.public_key(KEY), 2):
                return self.answer(400)
            return self.answer(200, {"sealed": BOX, "context": CONTEXT, "problems": [], "leases": [], "dynamic": [], "linked": ["DB_URL"]})
        if self.path == "/v1/secrets/projects/prj_a/environments/staging/resolve":
            # Something in between answers staging's resolve with production's box.
            return self.answer(200, {"sealed": BOX, "context": CONTEXT, "problems": [], "leases": [], "dynamic": [], "linked": []})
        self.answer(404)

    def do_GET(self):
        env = "/v1/secrets/projects/prj_a/environments/production"
        if self.headers.get("Authorization") != "Bearer " + Rolld.state["token"]:
            return self.answer(401)
        if self.path.split("?")[0] == env + "/digest":
            return self.answer(200, {"digest": Rolld.state["digest"]})
        if self.path == env + "/values":
            return self.answer(200, {"values": {"A": Rolld.state["value"]}, "problems": [], "leases": []})
        self.answer(404)


class AWorkload(unittest.TestCase):
    def test_logs_in_reads_sealed_values_and_watches_for_changes(self):
        server = ThreadingHTTPServer(("127.0.0.1", 0), Rolld)
        threading.Thread(target=server.serve_forever, args=(0.01,), daemon=True).start()
        self.addCleanup(server.shutdown)
        api = f"http://127.0.0.1:{server.server_address[1]}"
        with mock.patch.dict(os.environ, {"ROLL_API_URL": api, "ROLL_IDENTITY": "idn_ci", "ROLL_OIDC_TOKEN": "wrong"}, clear=False):
            with self.assertRaises(roll_secrets.SecretsError) as e:
                roll_secrets.from_env()
            self.assertEqual(e.exception.status, 401)
        # Kept for the whole test: a new login reads the OIDC token again.
        env = mock.patch.dict(os.environ, {"ROLL_API_URL": api, "ROLL_IDENTITY": "idn_ci", "ROLL_OIDC_TOKEN": "the-oidc-token"}, clear=False)
        env.start()
        self.addCleanup(env.stop)
        c = roll_secrets.from_env()

        sealed = c.resolve_sealed("production", "app:web", KEY)
        self.assertEqual((sealed.values, sealed.linked), ({"DB_URL": "postgres://db/shop"}, ["DB_URL"]))
        with self.assertRaises(roll_secrets.SecretsError) as e:
            c.resolve_sealed("staging", "app:web", KEY)
        self.assertEqual(e.exception.code, "sealed_context", "production's box opened as staging")

        seen, stop = [], threading.Event()
        first, changed = threading.Event(), threading.Event()

        relogged = threading.Event()

        def on_change(v):
            seen.append(v.values["A"])
            (first if len(seen) == 1 else changed if len(seen) == 2 else relogged).set()

        watching = threading.Thread(target=c.watch, args=("production", on_change), kwargs={"every": 0.01, "stop": stop})
        watching.start()
        self.addCleanup(watching.join)
        self.addCleanup(stop.set)
        self.assertTrue(first.wait(5))
        Rolld.state.update(digest="d2", value="two")
        self.assertTrue(changed.wait(5))
        threading.Event().wait(0.05)
        self.assertEqual(seen, ["one", "two"], "an unchanged digest delivers nothing again")
        # The roll token stops working (revoked, ended): the client logs in again and keeps watching.
        Rolld.state.update(digest="d3", value="three", token="rlt_workload2")
        self.assertTrue(relogged.wait(5))
        self.assertEqual((seen[-1], Rolld.state["logins"]), ("three", 2))


class Login(BaseHTTPRequestHandler):
    """roll's login route: keeps what it was sent."""

    sent: list = []

    def log_message(self, *_):
        pass

    def do_POST(self):
        Login.sent.append(json.loads(self.rfile.read(int(self.headers["Content-Length"]))))
        body = json.dumps({"token": "rlt_aws", "project": "prj_shop", "expires_at": 0}).encode()
        self.send_response(200)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


class AnAWSIdentity(unittest.TestCase):
    def test_signs_as_aws_published_example(self):
        # The IAM ListUsers request in AWS's "Examples of the complete Signature Version 4 signing
        # process", with its documented example keys.
        creds = {"key": "AKIDEXAMPLE", "secret": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"}
        headers = {"content-type": "application/x-www-form-urlencoded; charset=utf-8", "host": "iam.amazonaws.com", "x-amz-date": "20150830T123600Z"}
        auth = roll_secrets._sigv4(creds, "us-east-1", "iam", "GET", "/", "Action=ListUsers&Version=2010-05-08", headers, "", "20150830T123600Z")
        self.assertEqual(auth, "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20150830/us-east-1/iam/aws4_request, SignedHeaders=content-type;host;x-amz-date, Signature=5d672d79c15b13162d9279b0855cfba6789a8edb4c82c400e06b5924a6f2b5d7")

    def test_logs_in_with_a_signed_get_caller_identity(self):
        server = ThreadingHTTPServer(("127.0.0.1", 0), Login)
        threading.Thread(target=server.serve_forever, args=(0.01,), daemon=True).start()
        self.addCleanup(server.shutdown)
        api = f"http://127.0.0.1:{server.server_address[1]}"
        env = {"ROLL_API_URL": api, "ROLL_IDENTITY": "idn_web", "AWS_ACCESS_KEY_ID": "AKIAIOSFODNN7EXAMPLE", "AWS_SECRET_ACCESS_KEY": "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY", "AWS_SESSION_TOKEN": "EXAMPLETOKEN", "AWS_REGION": "eu-west-1"}
        unset = ["ROLL_TOKEN", "ROLL_OIDC_TOKEN", "ROLL_OIDC_TOKEN_FILE", "ACTIONS_ID_TOKEN_REQUEST_URL", "ROLL_IDENTITY_KIND", "ROLL_AWS_SERVER_ID"]
        with mock.patch.dict(os.environ, {**env, **{k: "" for k in unset}}, clear=False):
            c = roll_secrets.from_env()
        self.assertEqual(c.token, "rlt_aws")
        sent = Login.sent[-1]
        aws = sent["aws"]
        self.assertEqual((sent["identity"], aws["url"], aws["body"]), ("idn_web", "https://sts.eu-west-1.amazonaws.com/", "Action=GetCallerIdentity&Version=2011-06-15"))
        self.assertEqual((aws["headers"]["x-roll-server-id"], aws["headers"]["x-amz-security-token"]), (api, "EXAMPLETOKEN"))
        self.assertIn("/eu-west-1/sts/aws4_request, SignedHeaders=content-type;host;x-amz-date;x-amz-security-token;x-roll-server-id, ", aws["headers"]["authorization"])


if __name__ == "__main__":
    unittest.main()


class Cached(BaseHTTPRequestHandler):
    """rolld's values route with entity tags: a 304 when the digest still matches."""

    state = {"digest": "d1", "value": "1", "dynamic": [], "asked": []}

    def log_message(self, *_):
        pass

    def do_GET(self):
        tag = self.headers.get("If-None-Match")
        Cached.state["asked"].append(tag)
        assert "digest=1" in self.path
        digest = Cached.state["digest"]
        if tag == f'"{digest}"':
            self.send_response(304)
            self.send_header("ETag", f'"{digest}"')
            self.end_headers()
            return
        body = json.dumps({"values": {"A": Cached.state["value"]}, "problems": [], "leases": [], "dynamic": Cached.state["dynamic"], "linked": []}).encode()
        self.send_response(200)
        self.send_header("ETag", f'"{digest}"')
        self.send_header("Content-Type", "application/json")
        self.end_headers()
        self.wfile.write(body)


class ACache(unittest.TestCase):
    def test_values_are_kept_revalidated_and_never_kept_with_dynamic_credentials(self):
        server = ThreadingHTTPServer(("127.0.0.1", 0), Cached)
        threading.Thread(target=server.serve_forever, args=(0.01,), daemon=True).start()
        self.addCleanup(server.shutdown)
        clock = [0.0]
        c = roll_secrets.Client(f"http://127.0.0.1:{server.server_address[1]}", "rlt_x", project="prj_1", cache_ttl=20, clock=lambda: clock[0])
        asked = Cached.state["asked"]
        self.assertEqual((c.values("production").values["A"], c.values("production").values["A"], len(asked)), ("1", "1", 1))
        clock[0] += 25
        self.assertEqual(c.values("production").values["A"], "1")
        self.assertEqual(asked[1:], ['"d1"'], "revalidated: a 304 keeps them")
        clock[0] += 25
        Cached.state.update(digest="d2", value="2", dynamic=["PW"])
        self.assertEqual((c.values("production").values["A"], c.values("production").values["A"], len(asked)), ("2", "2", 4))


class CutShort(BaseHTTPRequestHandler):
    """A 200 whose body was cut short (a proxy closed it)."""

    def log_message(self, *_):
        pass

    def do_GET(self):
        body = b'{"values":{"FAKE":"fake-s3cr3t'
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


class AMalformedAnswer(unittest.TestCase):
    def test_is_a_secrets_error_holding_none_of_it(self):
        server = ThreadingHTTPServer(("127.0.0.1", 0), CutShort)
        threading.Thread(target=server.serve_forever, args=(0.01,), daemon=True).start()
        self.addCleanup(server.shutdown)
        for ttl in (0, 60):
            c = roll_secrets.Client(f"http://127.0.0.1:{server.server_address[1]}", "rlt_x", project="prj_1", cache_ttl=ttl)
            with self.assertRaises(roll_secrets.SecretsError) as e:
                c.values("staging")
            err = e.exception
            self.assertEqual((err.status, err.code), (0, "invalid"))
            # JSONDecodeError's .doc is the whole body: neither the cause nor the context.
            self.assertIsNone(err.__cause__)
            self.assertIsNone(err.__context__)
            self.assertNotIn("s3cr3t", f"{err} {err!r} {vars(err)}")


class Echo(BaseHTTPRequestHandler):
    """A transit endpoint that "encrypts" by echoing: enough to check the encoding both ways."""

    sent = []

    def log_message(self, *_):
        pass

    def do_POST(self):
        b = json.loads(self.rfile.read(int(self.headers.get("Content-Length") or 0)))
        Echo.sent.append({"path": self.path, **b})
        out = {"ciphertext": "roll:v1:" + b["plaintext"]} if self.path.endswith("/encrypt") else {"plaintext": b["ciphertext"][len("roll:v1:"):]}
        body = json.dumps(out).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.end_headers()
        self.wfile.write(body)


class ATransitKey(unittest.TestCase):
    def test_sends_base64_and_decrypts_back_to_the_same_bytes(self):
        server = ThreadingHTTPServer(("127.0.0.1", 0), Echo)
        threading.Thread(target=server.serve_forever, args=(0.01,), daemon=True).start()
        self.addCleanup(server.shutdown)
        cards = roll_secrets.Client(f"http://127.0.0.1:{server.server_address[1]}", "rlt_x", project="prj_1").transit("cards")
        ct = cards.encrypt("héllo ✓", "order:42")
        self.assertEqual(Echo.sent[0], {"path": "/v1/secrets/projects/prj_1/transit/cards/encrypt", "plaintext": "aMOpbGxvIOKckw==", "context": "order:42"})
        self.assertEqual(cards.decrypt(ct, "order:42").decode(), "héllo ✓")
        self.assertEqual(cards.decrypt(cards.encrypt(bytes([0, 255, 128, 7]))), bytes([0, 255, 128, 7]))


class Answers(BaseHTTPRequestHandler):
    """An answer's lists as rolld gives them, an export as text, refusals, an answer past 16 MiB,
    and redirects."""

    auth = []

    def log_message(self, *_):
        pass

    def answer(self, status, body, kind="application/json"):
        data = body if isinstance(body, bytes) else json.dumps(body).encode()
        self.send_response(status)
        self.send_header("Content-Type", kind)
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        env = "/v1/secrets/projects/prj_1/environments/"
        u = urllib.parse.urlsplit(self.path)
        q = dict(urllib.parse.parse_qsl(u.query))
        if u.path == env + "production/values":
            Answers.auth.append(self.headers.get("Authorization"))
        if u.path in (env + "here/values", env + "away/values"):
            host = "127.0.0.1" if "here" in u.path else "localhost"
            self.send_response(307)
            self.send_header("Location", f"http://{host}:{self.server.server_address[1]}{env}production/values")
            return self.end_headers()
        if u.path == env + "production/values" and q.get("format") == "json":
            return self.answer(200, b" " * ((16 << 20) + 1), "application/json")
        if u.path == env + "production/values" and q.get("format"):
            return self.answer(200, f"# {q['format']} resolve={q.get('resolve')}\nA='fake'\n".encode(), "text/plain")
        if u.path == env + "production/values" and q.get("resolve") == "false":
            return self.answer(200, {"values": {"A": "${development.FAKE}"}, "problems": [], "leases": [], "dynamic": [], "linked": []})
        if u.path == env + "production/values":
            return self.answer(200, {"values": {"DB_HOST": "db.internal", "DB_PASSWORD": "fake-pw"}, "problems": [], "leases": [], "dynamic": [], "linked": ["DB_HOST", "DB_PASSWORD"],
                                     "links": [{"name": "DB_HOST", "kind": "postgres", "ref": "pg_1"}, {"name": "DB_PASSWORD", "kind": "postgres", "ref": "pg_1"}],
                                     "plain": ["DB_HOST"], "sensitive": ["DB_PASSWORD"], "withheld": ["SIGNING_KEY"]})
        if u.path == env + "previews/values":
            return self.answer(403, {"error": "whoever chose the reference can no longer reveal there", "code": "maker_unreachable"})
        if u.path == env + "gone/values":
            return self.answer(410, {"error": "the project was deleted", "code": "gone"})
        self.answer(502, b"<html>upstream down</html>", "text/html")

    def do_POST(self):
        # The delta route always resolves: a resolve=false read never asks it.
        self.rfile.read(int(self.headers.get("Content-Length") or 0))
        self.answer(200, {"delta": False, "digest": "d1", "values": {"A": "fake-resolved"}, "problems": [], "leases": [], "dynamic": [], "linked": [], "stamps": {}})


class AnswersAndRefusals(unittest.TestCase):
    def test_answers_exports_and_refusals_as_rolld_gives_them(self):
        server = ThreadingHTTPServer(("127.0.0.1", 0), Answers)
        threading.Thread(target=server.serve_forever, args=(0.01,), daemon=True).start()
        self.addCleanup(server.shutdown)
        c = roll_secrets.Client(f"http://127.0.0.1:{server.server_address[1]}", "rlt_x", project="prj_1")
        v = c.values("production")
        self.assertEqual(v.links[0], roll_secrets.Link("DB_HOST", "postgres", "pg_1"))
        self.assertEqual((v.plain, v.sensitive, v.withheld), (["DB_HOST"], ["DB_PASSWORD"], ["SIGNING_KEY"]))
        self.assertEqual(c.export("production", "dotenv", resolve=False), "# dotenv resolve=false\nA='fake'\n")
        with self.assertRaises(roll_secrets.SecretsError):
            c.export("production", "json")  # past 16 MiB: an error, never a file cut short
        # A redirect isn't followed, to the same origin or another.
        Answers.auth.clear()
        for env in ("here", "away"):
            with self.assertRaises(roll_secrets.SecretsError) as e:
                c.values(env)
            self.assertEqual((e.exception.status, e.exception.code), (307, "redirect"), env)
        self.assertEqual(Answers.auth, [])
        cached = roll_secrets.Client(c.api, "rlt_x", project="prj_1", cache_ttl=3600)
        self.assertEqual(cached.values("production", resolve=False).values, {"A": "${development.FAKE}"}, "a kept resolve=false read")
        for env, want in {"previews": (403, "maker_unreachable", "whoever chose the reference can no longer reveal there"), "gone": (410, "gone", "the project was deleted"), "down": (502, None, "502 Bad Gateway")}.items():
            with self.assertRaises(roll_secrets.SecretsError) as e:
                c.values(env)
            self.assertEqual((e.exception.status, e.exception.code, str(e.exception)), want, env)


class Redirected(unittest.TestCase):
    def test_a_login_answered_307_is_an_error_and_where_it_points_gets_nothing(self):
        reached = []

        class Elsewhere(BaseHTTPRequestHandler):
            def log_message(self, *_):
                pass

            def do_POST(self):
                reached.append(self.rfile.read(int(self.headers.get("Content-Length") or 0)))
                self.send_response(200)
                self.end_headers()

        class Api(Elsewhere):
            def do_POST(self):
                self.send_response(307)
                self.send_header("Location", f"http://127.0.0.1:{elsewhere.server_address[1]}/v1/secrets/login")
                self.end_headers()
                self.wfile.write(b"fake-s3cr3t body")

        elsewhere = ThreadingHTTPServer(("127.0.0.1", 0), Elsewhere)
        api = ThreadingHTTPServer(("127.0.0.1", 0), Api)
        for server in (elsewhere, api):
            threading.Thread(target=server.serve_forever, args=(0.01,), daemon=True).start()
            self.addCleanup(server.server_close)
            self.addCleanup(server.shutdown)
        with self.assertRaises(roll_secrets.SecretsError) as e:
            roll_secrets.login(f"http://127.0.0.1:{api.server_address[1]}", "idn_fake", "fake-oidc")
        self.assertEqual((e.exception.status, e.exception.code), (307, "redirect"))
        self.assertIn("never followed", str(e.exception))
        self.assertNotIn("s3cr3t", str(e.exception))
        self.assertEqual(reached, [], "the OIDC token goes nowhere else")


class Writes(BaseHTTPRequestHandler):
    """rolld's one-key writes and a values route with a dynamic key (PW) that dynamic=false leaves
    out; a protected environment answers approval_required."""

    state = {"stored": {"A": "1"}, "generation": 0, "reads": 0, "protected": False, "writes": []}

    def log_message(self, *_):
        pass

    def answer(self, code, body):
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("ETag", '"g%d"' % Writes.state["generation"])
        self.end_headers()
        self.wfile.write(json.dumps(body).encode())

    def do_GET(self):
        s, q = Writes.state, urllib.parse.urlsplit(self.path).query
        s["reads"] += 1
        no_dynamic = "dynamic=false" in q
        values = dict(s["stored"]) if no_dynamic else {**s["stored"], "PW": "fake-issued"}
        self.answer(200, {"values": values, "problems": [], "leases": [] if no_dynamic else ["lse_1"], "dynamic": ["PW"], "linked": []})

    def write(self):
        s, u = Writes.state, urllib.parse.urlsplit(self.path)
        assert urllib.parse.parse_qs(u.query) == {"path": ["/api"]}, u.query
        if s["protected"]:
            return None, self.answer(409, {"error": "production is protected: open a change request", "code": "approval_required"})
        s["generation"] += 1
        return u.path.rsplit("/", 1)[1], {"seq": s["generation"], "environment": "production", "path": "/api", "kind": "write"}

    def do_PUT(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        key, change = self.write()
        if key:
            Writes.state["writes"].append(body)
            Writes.state["stored"][key] = body["value"]
            self.answer(200, {"change": change, "secret": {"key": key, "version": 2}, "warnings": []})

    def do_DELETE(self):
        key, change = self.write()
        if key and key not in Writes.state["stored"]:
            self.answer(404, {"error": f"no secret {key} in production:/api"})
        elif key:
            del Writes.state["stored"][key]
            self.answer(200, {"change": change, "secret": None, "warnings": []})


class OneKeyWrites(unittest.TestCase):
    def test_set_and_delete_write_one_key_and_drop_the_cache(self):
        server = ThreadingHTTPServer(("127.0.0.1", 0), Writes)
        threading.Thread(target=server.serve_forever, args=(0.01,), daemon=True).start()
        self.addCleanup(server.shutdown)
        c = roll_secrets.Client(f"http://127.0.0.1:{server.server_address[1]}", "rlt_x", project="prj_1", cache_ttl=3600)
        s = Writes.state

        v = c.values("production", dynamic=False)
        self.assertEqual((v.values, v.dynamic, v.leases), ({"A": "1"}, ["PW"], []), "dynamic=false leaves the dynamic key out")
        c.values("production", dynamic=False)
        self.assertEqual(s["reads"], 1, "and holds no credential, so it's kept")

        w = c.set("production", "B", "fake-value-1", path="/api", comment="made up")
        self.assertEqual((w["secret"]["version"], s["writes"]), (2, [{"value": "fake-value-1", "link": None, "comment": "made up"}]))
        self.assertEqual(c.values("production", dynamic=False).values.get("B"), "fake-value-1", "a set drops the cache")

        self.assertEqual(c.delete("production", "B", path="/api"), {"deleted": True, "change": {"seq": 2, "environment": "production", "path": "/api", "kind": "write"}})
        self.assertNotIn("B", c.values("production", dynamic=False).values, "a delete drops the cache")
        self.assertEqual(c.delete("production", "B", path="/api"), {"deleted": False, "change": None}, "a missing key is no change")

        s["protected"] = True
        with self.assertRaises(roll_secrets.SecretsError) as e:
            c.set("production", "C", "fake-value-2", path="/api")
        self.assertEqual((e.exception.code, e.exception.status), ("approval_required", 409))
        self.assertNotIn("fake-value-2", repr(e.exception) + str(e.exception) + repr(e.exception.__cause__) + repr(e.exception.__context__))


class Seqs(BaseHTTPRequestHandler):
    """Answers each request with the next ``X-Roll-Seq`` (a 21-digit one, a write's 7, a smaller
    5, none) and notes the ``X-Roll-Min-Seq`` it was sent."""

    answers = ["1" + "0" * 20, "7", "5", None]
    sent: List[Optional[str]] = []

    def log_message(self, *_):
        pass

    def answer(self, body):
        n = len(Seqs.sent)
        Seqs.sent.append(self.headers.get("X-Roll-Min-Seq"))
        self.send_response(200)
        if n < len(Seqs.answers) and Seqs.answers[n]:
            self.send_header("X-Roll-Seq", Seqs.answers[n])
        self.send_header("Content-Type", "application/json")
        self.end_headers()
        self.wfile.write(json.dumps(body).encode())

    def do_GET(self):
        self.answer({"values": {}, "problems": [], "leases": []})

    def do_PUT(self):
        self.rfile.read(int(self.headers["Content-Length"]))
        self.answer({"change": None, "secret": {"key": "A", "version": 1}, "warnings": []})


class ReadYourWrites(unittest.TestCase):
    def test_a_writes_seq_is_sent_back_on_later_reads(self):
        server = ThreadingHTTPServer(("127.0.0.1", 0), Seqs)
        threading.Thread(target=server.serve_forever, args=(0.01,), daemon=True).start()
        self.addCleanup(server.shutdown)
        c = roll_secrets.Client(f"http://127.0.0.1:{server.server_address[1]}", "rlt_x", project="prj_1")
        c.values("production")
        c.set("production", "A", "fake-value")
        c.values("production")
        c.values("production")
        self.assertEqual(Seqs.sent, [None, None, "7", "7"], "a malformed or smaller seq never replaces the newest")


class Reads(BaseHTTPRequestHandler):
    """rolld's one-key reads after a workload identity's login: a key's record (A its own, B a
    link's through the base) and A's value, stored as a reference that resolve=true follows."""

    state = {"logins": 0, "values": 0}
    prefix = "/v1/secrets/projects/prj_a/environments/staging/secrets/"
    records = {
        "A": {"key": "A", "path": "/api", "type": "shared", "version": 3, "comment": "made up", "tags": [], "link": None, "source": {"kind": "own"}, "updated_at": 1, "updated_by": "rlt_x", "expires_at": None},
        "B": {"key": "B", "path": "/api", "type": "shared", "version": 1, "comment": "", "tags": [], "link": {"kind": "postgres", "ref": "pg_1", "field": "url", "mode": "live"}, "source": {"kind": "base", "environment": "development"}, "updated_at": 2, "updated_by": "rlt_x", "expires_at": None},
    }

    def log_message(self, *_):
        pass

    def answer(self, code, body):
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.end_headers()
        self.wfile.write(json.dumps(body).encode())

    def do_POST(self):
        b = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        if (self.path, b) != ("/v1/secrets/login", {"identity": "idn_ci", "token": "fake-oidc"}):
            return self.answer(401, {"error": "no identity idn_ci takes this token"})
        Reads.state["logins"] += 1
        self.answer(200, {"token": "rlt_reads", "project": "prj_a", "expires_at": int(time.time() * 1000) + 3_600_000})

    def do_GET(self):
        u = urllib.parse.urlsplit(self.path)
        q = urllib.parse.parse_qs(u.query)
        key = u.path[len(Reads.prefix):]
        if self.headers.get("Authorization") != "Bearer rlt_reads" or q.get("path") != ["/api"]:
            return self.answer(401, {"error": "who"})
        if key == "A/value":
            Reads.state["values"] += 1
            return self.answer(200, {"value": "fake-resolved" if q.get("resolve") != ["false"] else "${development.FAKE_URL}", "problems": []})
        if key in Reads.records:
            return self.answer(200, Reads.records[key])
        self.answer(404, {"error": f"no secret {key} in staging:/api"})


class OneKeyReads(unittest.TestCase):
    def test_a_keys_record_and_stored_value_after_a_login_from_a_token_source(self):
        server = ThreadingHTTPServer(("127.0.0.1", 0), Reads)
        threading.Thread(target=server.serve_forever, args=(0.01,), daemon=True).start()
        self.addCleanup(server.shutdown)
        sourced = []
        c = roll_secrets.login_with_identity(f"http://127.0.0.1:{server.server_address[1]}", "idn_ci", lambda: sourced.append(1) or "fake-oidc", cache_ttl=3600)
        self.assertEqual((len(sourced), Reads.state["logins"], c.project), (1, 1, "prj_a"), "the source gives the login its OIDC token")
        self.assertIs(roll_secrets._logged_in, roll_secrets.login_with_identity)

        a = c.secret("staging", "A", path="/api")
        self.assertEqual((a.version, a.comment, a.link_kind, a.source.kind), (3, "made up", None, "own"))
        b = c.secret("staging", "B", path="/api")
        self.assertEqual((b.link_kind, b.source), ("postgres", roll_secrets.Source("base", "development")), "a link shows its kind only")
        self.assertIsNone(c.secret("staging", "NOPE", path="/api"), "a missing key is None")

        self.assertEqual(c.stored_value("staging", "A", path="/api"), "${development.FAKE_URL}", "the reference as written")
        c.stored_value("staging", "A", path="/api")
        self.assertEqual(Reads.state["values"], 2, "never kept, whatever cache_ttl says")
        with self.assertRaises(roll_secrets.SecretsError) as e:
            c.stored_value("staging", "NOPE", path="/api")
        self.assertEqual(e.exception.status, 404)


class Delta(BaseHTTPRequestHandler):
    """rolld's delta route as a watcher sees it: each key's stamp is its version, the basis is
    fixed, and a claim with it gets only the keys whose stamp moved; ``route`` off is an older
    rolld (a 404)."""

    state = {"values": {"A": "1", "B": "2"}, "versions": {"A": 1, "B": 1}, "route": True, "deltas": [], "full": 0}

    def log_message(self, *_):
        pass

    def answer(self, code, body):
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.end_headers()
        self.wfile.write(json.dumps(body).encode())

    def digest(self):
        return "d" + "".join(f"{k}{v}" for k, v in sorted(Delta.state["versions"].items()))

    def do_GET(self):
        u = urllib.parse.urlsplit(self.path)
        if u.path.endswith("/digest"):
            return self.answer(200, {"digest": self.digest()})
        Delta.state["full"] += 1
        self.answer(200, {"values": dict(Delta.state["values"]), "problems": [], "leases": [], "dynamic": [], "linked": []})

    def do_POST(self):
        s = Delta.state
        claim = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        if not s["route"] or not self.path.endswith("/values/delta"):
            return self.answer(404, {"error": "no route"})
        stamps = {k: str(v) for k, v in s["versions"].items()}
        held = claim.get("stamps") or {}
        delta = claim.get("basis") == "b1"
        keys = [k for k in s["values"] if not delta or held.get(k) != stamps[k]]
        removed = [k for k in held if k not in s["values"]] if delta else []
        s["deltas"].append(sorted(keys))
        self.answer(200, {"delta": delta, "digest": self.digest(), "basis": "b1", "values": {k: s["values"][k] for k in keys}, "removed": removed, "stamps": {k: stamps[k] for k in keys}, "problems": [], "leases": [], "dynamic": [], "linked": []})


class AWatchDelta(unittest.TestCase):
    def test_a_change_reads_through_the_delta_and_an_older_rolld_reads_in_full(self):
        server = ThreadingHTTPServer(("127.0.0.1", 0), Delta)
        threading.Thread(target=server.serve_forever, args=(0.01,), daemon=True).start()
        self.addCleanup(server.shutdown)
        c = roll_secrets.Client(f"http://127.0.0.1:{server.server_address[1]}", "rlt_x", project="prj_1")
        s, seen, stop = Delta.state, [], threading.Event()
        got = [threading.Event() for _ in range(3)]

        def on_change(v):
            seen.append(dict(v.values))
            got[len(seen) - 1].set()

        watching = threading.Thread(target=c.watch, args=("production", on_change), kwargs={"every": 0.01, "stop": stop})
        watching.start()
        self.addCleanup(watching.join)
        self.addCleanup(stop.set)
        self.assertTrue(got[0].wait(5))
        s["values"]["B"], s["versions"]["B"] = "3", 2
        self.assertTrue(got[1].wait(5))
        self.assertEqual((seen[1], s["deltas"], s["full"]), ({"A": "1", "B": "3"}, [["A", "B"], ["B"]], 0), "only B came back, merged into what the watch held")

        s["route"] = False
        s["values"]["A"], s["versions"]["A"] = "9", 2
        self.assertTrue(got[2].wait(5))
        self.assertEqual((seen[2], s["full"]), ({"A": "9", "B": "3"}, 1), "a 404 reads in full")


class Limited(BaseHTTPRequestHandler):
    """A rolld whose values reads answer 429 with ``Retry-After: 1`` while ``limited``."""

    state = {"digest": "d1", "limited": False, "refused": 0.0, "digests": [], "reads": []}

    def log_message(self, *_):
        pass

    def answer(self, code, body, headers=()):
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        for h in headers:
            self.send_header(*h)
        self.end_headers()
        self.wfile.write(json.dumps(body).encode())

    def values(self):
        s = Limited.state
        s["reads"].append(time.monotonic())
        if s["limited"]:
            s["refused"] = s["refused"] or time.monotonic()
            return self.answer(429, {"error": "too many reads", "code": "rate_limited"}, [("Retry-After", "1")])
        self.answer(200, {"values": {"A": s["digest"]}, "problems": [], "leases": [], "dynamic": [], "linked": []})

    def do_GET(self):
        if urllib.parse.urlsplit(self.path).path.endswith("/digest"):
            Limited.state["digests"].append(time.monotonic())
            return self.answer(200, {"digest": Limited.state["digest"]})
        self.values()

    def do_POST(self):
        self.rfile.read(int(self.headers["Content-Length"]))
        self.values()


class AWatchAfterAFailedRead(unittest.TestCase):
    def test_waits_before_asking_again(self):
        server = ThreadingHTTPServer(("127.0.0.1", 0), Limited)
        threading.Thread(target=server.serve_forever, args=(0.01,), daemon=True).start()
        self.addCleanup(server.shutdown)
        c = roll_secrets.Client(f"http://127.0.0.1:{server.server_address[1]}", "rlt_x", project="prj_1")
        s, seen, errors, stop = Limited.state, [], [], threading.Event()
        got = [threading.Event() for _ in range(2)]
        failed = threading.Event()

        def on_change(v):
            seen.append(v.values["A"])
            got[len(seen) - 1].set()

        def on_error(e):
            errors.append(e)
            failed.set()

        watching = threading.Thread(target=c.watch, args=("production", on_change), kwargs={"every": 0.005, "stop": stop, "on_error": on_error})
        watching.start()
        self.addCleanup(watching.join)
        self.addCleanup(stop.set)
        self.assertTrue(got[0].wait(5))
        s.update(digest="d2", limited=True)
        self.assertTrue(failed.wait(5))
        self.assertEqual((errors[0].status, errors[0].retry_after), (429, 1))
        time.sleep(0.6)
        # The digest still differs from what the watch holds, but nothing was asked meanwhile.
        self.assertEqual([t for t in s["digests"] if t > s["refused"]], [], "asked again before Retry-After")
        s["limited"] = False
        self.assertTrue(got[1].wait(5))
        self.assertGreaterEqual(s["reads"][-1] - s["refused"], 0.95)


class Unresolved(BaseHTTPRequestHandler):
    """A rolld whose first read after the digest moves has a problem (a link down for a moment), and
    whose next read, the digest unchanged, resolves."""

    state = {"digest": "d1", "broken": False}

    def log_message(self, *_):
        pass

    def answer(self, body):
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.end_headers()
        self.wfile.write(json.dumps(body).encode())

    def do_GET(self):
        self.answer({"digest": Unresolved.state["digest"]})

    def do_POST(self):
        self.rfile.read(int(self.headers["Content-Length"]))
        s = Unresolved.state
        if s["broken"]:
            s["broken"] = False
            return self.answer({"values": {}, "problems": [{"key": "DB_PASSWORD", "problem": "the link didn't answer"}], "leases": [], "digest": s["digest"]})
        self.answer({"values": {"DB_PASSWORD": "fake-" + s["digest"]}, "problems": [], "leases": [], "digest": s["digest"]})


class AWatchAfterAChangeThatDidntResolve(unittest.TestCase):
    def test_reads_it_again_though_the_digest_stays(self):
        server = ThreadingHTTPServer(("127.0.0.1", 0), Unresolved)
        threading.Thread(target=server.serve_forever, args=(0.01,), daemon=True).start()
        self.addCleanup(server.shutdown)
        c = roll_secrets.Client(f"http://127.0.0.1:{server.server_address[1]}", "rlt_x", project="prj_1")
        seen, errors, stop = [], [], threading.Event()
        got = [threading.Event() for _ in range(2)]

        def on_change(v):
            seen.append(v.values["DB_PASSWORD"])
            got[len(seen) - 1].set()

        watching = threading.Thread(target=c.watch, args=("production", on_change), kwargs={"every": 0.05, "stop": stop, "on_error": errors.append})
        watching.start()
        self.addCleanup(watching.join)
        self.addCleanup(stop.set)
        self.assertTrue(got[0].wait(5))
        Unresolved.state.update(digest="d2", broken=True)
        self.assertTrue(got[1].wait(5), "the change was never read again")
        self.assertEqual((seen, [e.code for e in errors]), (["fake-d1", "fake-d2"], ["unresolved"]))


class TheRenewalSchedule(unittest.TestCase):
    def test_matches_every_clients_cases(self):
        # sdk/testdata/lease-schedule.json: the cases roll run --watch and every client check.
        with open(os.path.join(os.path.dirname(__file__), "..", "..", "..", "testdata", "lease-schedule.json")) as f:
            cases = json.load(f)
        for c in cases["renew"]:
            self.assertEqual(roll_secrets._renew_in(c["end"], c["now"]), c["in"], c)
        for c in cases["retry"]:
            self.assertEqual(roll_secrets._retry_in(c["failures"], c["end"], c["now"], c["retry_after"], c["random"]), c["in"], c)
        for c in cases["retryable"]:
            self.assertEqual(roll_secrets._retryable(c["status"]), c["retry"], c)
            self.assertEqual(roll_secrets._rereads(c["status"]), c["reread"], c)


class Leased(BaseHTTPRequestHandler):
    """A rolld whose values hold a dynamic credential whose lease ends 1.5 s after each read."""

    state = {"n": 1, "renewed": [], "revoked": []}

    def log_message(self, *_):
        pass

    def answer(self, body, status=200):
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.end_headers()
        self.wfile.write(json.dumps(body).encode())

    def do_GET(self):
        s = Leased.state
        if self.path.split("?")[0].endswith("/digest"):
            return self.answer({"digest": f"d{s['n']}"})
        lease = f"lse_{s['n']}"
        self.answer({"values": {"API_KEY": "fake-key-" + lease}, "problems": [], "leases": [lease], "lease_ends": {lease: int(time.time() * 1000) + 1500}})

    def do_POST(self):
        self.rfile.read(int(self.headers.get("Content-Length") or 0))
        if self.path.endswith("/renew"):
            Leased.state["renewed"].append(time.monotonic())
            return self.answer({"expires_at": int(time.time() * 1000) + 600_000})
        self.answer({"error": "no delta here"}, 404)

    def do_DELETE(self):
        Leased.state["revoked"].append(self.path.rsplit("/", 1)[1])
        self.send_response(204)
        self.end_headers()


class AWatchsLeases(unittest.TestCase):
    def test_are_renewed_before_they_end_and_revoked_when_replaced_and_at_the_stop(self):
        server = ThreadingHTTPServer(("127.0.0.1", 0), Leased)
        threading.Thread(target=server.serve_forever, args=(0.01,), daemon=True).start()
        self.addCleanup(server.shutdown)
        c = roll_secrets.Client(f"http://127.0.0.1:{server.server_address[1]}", "rlt_fake", project="prj_1")
        s, stop, seen = Leased.state, threading.Event(), []
        began = time.monotonic()
        # renew_every is only for a lease whose end the answer doesn't say.
        watching = threading.Thread(target=c.watch, args=("staging", seen.append), kwargs={"every": 0.05, "renew_every": 0.01, "stop": stop, "revoke_on_stop": True})
        watching.start()
        self.addCleanup(stop.set)
        for _ in range(300):
            if s["renewed"]:
                break
            time.sleep(0.01)
        self.assertTrue(s["renewed"], "never renewed")
        self.assertGreaterEqual(s["renewed"][0] - began, 0.9, "renewed at two thirds of its 1.5 s, not at once")
        time.sleep(0.1)
        self.assertEqual(len(s["renewed"]), 1, "the renewal's answer says when it ends")
        s["n"] = 2
        for _ in range(300):
            if s["revoked"]:
                break
            time.sleep(0.01)
        self.assertEqual(s["revoked"], ["lse_1"])
        stop.set()
        watching.join(10)
        self.assertEqual((len(seen), s["revoked"]), (2, ["lse_1", "lse_2"]))
