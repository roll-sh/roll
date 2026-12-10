import assert from "node:assert/strict";
import { test } from "node:test";
import { createClient, generateKeyPair, openSealed, publicKey, sealTo } from "../src/index.js";
import type { SealedValues } from "../src/index.js";

const openJson = (b: Uint8Array) => JSON.parse(new TextDecoder().decode(b)) as unknown;

// Sealed by rolld (crates/roll-secrets/src/crypto.rs `seal_to`, through POST …/resolve with
// `seal_to`) to the key whose secret is bytes 1..32.
const secretKey = new Uint8Array(32).map((_, i) => i + 1);
const fromRust: SealedValues = {
  context: "roll-secrets:prj_fzuo337olof3:sdk-vector:app:web",
  leases: [],
  problems: [],
  dynamic: [],
  linked: [],
  sealed: {
    v: 1,
    epk: "9PO9fuY7QZoMBtaL5PMjpi6H10M9S1AwI39B8G0vFwU",
    nonce: "ksbfrm7uIhUUg1Fd",
    ct: "ynCWA9hcEEbY57aJSraE_2EF7dVVVHEZcQKs45UeXnOWMVc3Fg6lLgCp2YO8kBSphzOUGSYDPA1XdwZl6A7UrOU",
  },
};

// The same values, sealed by rolld for seal_version 2 (the folder /api in the context).
const fromRustV2: SealedValues = {
  ...fromRust,
  context: "roll-secrets:v2:prj_fzuo337olof3:sdk-vector:/api:app:web",
  sealed: {
    v: 1,
    epk: "tlPdavb3YZY1q4NDLlEHzoaXY9yfJfyqjs_-8xU0Zlc",
    nonce: "pFQ_N3bty1ao5Qsw",
    ct: "Jyma6EjgodjfWNIok_lLow6nn_Bi4GMlvkaulkA91qcagBdp_6M_yIqi_we2qtxN7Q4Psl1UY2lCe07qr8M5VXw",
  },
};

test("a box the server sealed opens here, only for its context", async () => {
  assert.equal(publicKey(secretKey), "B6N8vBQgk8i3VdwbEOhstCY3StFqqFPtC9_AsrhtHHw");
  const client = createClient({ api: "http://127.0.0.1", token: "t", project: "prj_fzuo337olof3" });
  assert.deepEqual(openJson(openSealed(fromRust.sealed, secretKey, fromRust.context)), { DATABASE_URL: "postgres://app:hunter2@db/main" });
  assert.deepEqual(await client.open(fromRustV2, secretKey, { environment: "sdk-vector", path: "/api/", consumer: " app:web" }), { DATABASE_URL: "postgres://app:hunter2@db/main" });
  // Opened as what was asked, never as what the answer says it is: the folder too.
  await assert.rejects(client.open(fromRustV2, secretKey, { environment: "sdk-vector", consumer: "app:web" }), { code: "sealed_context" });
  await assert.rejects(client.open({ ...fromRustV2, context: "roll-secrets:v2:prj_fzuo337olof3:sdk-vector:/:app:web" }, secretKey, { environment: "sdk-vector", consumer: "app:web" }), { code: "sealed_context" });
  await assert.rejects(client.open(fromRust, secretKey, { environment: "sdk-vector", consumer: "app:web" }), { code: "sealed_context" }, "a box from before seal_version 2");
  assert.throws(() => openSealed(fromRust.sealed, secretKey, "roll-secrets:prj_fzuo337olof3:sdk-vector:app:api"), /doesn't open/);
  assert.throws(() => openSealed(fromRust.sealed, generateKeyPair().secretKey, fromRust.context), /doesn't open/);

  const mine = generateKeyPair();
  assert.equal(new TextDecoder().decode(openSealed(sealTo(mine.publicKey, "ctx", "x"), mine.secretKey, "ctx")), "x");
});

// roll-seal-v2-p256: the vector every client opens (sdk/testdata/seal-v2-p256.json), sealed by this
// client to the P-256 key whose secret is bytes 1..32.
test("a P-256 box (roll-seal-v2-p256) opens here, only for its context and key", async () => {
  const { readFile } = await import("node:fs/promises");
  const vector = JSON.parse(await readFile(new URL("../../../../sdk/testdata/seal-v2-p256.json", import.meta.url), "utf8")) as { public_key: string; context: string; values: Record<string, string>; sealed: SealedValues["sealed"] };
  assert.equal(publicKey(secretKey, { p256: true }), vector.public_key);
  const client = createClient({ api: "http://127.0.0.1", token: "t", project: "prj_fzuo337olof3" });
  const r: SealedValues = { ...fromRustV2, context: vector.context, sealed: vector.sealed };
  assert.deepEqual(await client.open(r, secretKey, { environment: "sdk-vector", path: "/api", consumer: "app:web" }), vector.values);
  await assert.rejects(client.open(r, secretKey, { environment: "sdk-vector", consumer: "app:web" }), { code: "sealed_context" });
  // `v` is the curve: the same box called v1 doesn't open, nor with an X25519 key of the same bytes.
  assert.throws(() => openSealed({ ...vector.sealed, v: 1 }, secretKey, vector.context), /doesn't open/);
  assert.throws(() => openSealed(fromRust.sealed, secretKey, vector.context), /doesn't open/);

  const mine = generateKeyPair({ p256: true });
  assert.equal(mine.p256, true);
  assert.equal(mine.publicKey.length, 87);
  const box = sealTo(mine.publicKey, "ctx", "x");
  assert.equal(box.v, 2);
  assert.equal(new TextDecoder().decode(openSealed(box, mine.secretKey, "ctx")), "x");
  assert.throws(() => openSealed(box, generateKeyPair({ p256: true }).secretKey, "ctx"), /doesn't open/);
});
