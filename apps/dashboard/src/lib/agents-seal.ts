/**
 * Sealing an endpoint's key to one daemon (docs/code/agents.md, "Endpoints"): the browser is the
 * only place the key is ever in the clear on roll's side. The box is crates/roll-seal's, opened by
 * `crates/agent-host/src/endpoints.rs` (`SealKey::open`), in the format the key is:
 *
 * - `roll-seal-v1` (`v: 1`): X25519 between a fresh key pair and the daemon's 32-byte `seal_key`
 *   (`MachineInfo.seal_key`); `roll-seal-v2-p256` (`v: 2`): ECDH on P-256 with a 65-byte
 *   uncompressed `seal_key` (a daemon with `[seal] p256`, a request key from a FIPS build);
 * - HKDF-SHA256 with salt `epk ‖ seal_key` and the format's name as info → an AES-256-GCM key;
 * - a random 12-byte nonce, and `roll-endpoint:<endpoint id>` as the associated data, so the box
 *   opens only on that daemon and only for that endpoint.
 *
 * The model gateway's upstream keys (docs/code/gateway.md) are the same box with
 * `roll-gateway-upstream:<upstream id>` as the associated data (agent-proto `upstream_key_context`),
 * so an endpoint's box never opens as an upstream's key, nor one upstream's as another's.
 *
 * roll secrets' secret requests (docs/secrets.md, "Asking for a value") are the same box too, sealed
 * to a request's own public key with `roll-secret-request:<id>:<KEY>` ([`sealTo`]).
 *
 * In audited pure JS (`@noble/curves`, `@noble/hashes`, `@noble/ciphers`), not WebCrypto: a page
 * served over plain http (a dashboard reached over a tailnet by its name) has no `crypto.subtle`,
 * and older Safari has no X25519 in it. Only the randomness is the browser's
 * (`crypto.getRandomValues`, there in every context). Nothing here keeps the key.
 *
 * The libraries load on the first seal, not with the page: the header's agents import this module
 * on every dashboard page, and sealing happens only when someone sets a key.
 */
const noble = () =>
  Promise.all([import("@noble/ciphers/aes"), import("@noble/curves/ed25519"), import("@noble/curves/nist"), import("@noble/hashes/hkdf"), import("@noble/hashes/sha2")]).then(([aes, curves, nist, hkdf, sha2]) => ({
    gcm: aes.gcm,
    x25519: curves.x25519,
    p256: nist.p256,
    hkdf: hkdf.hkdf,
    sha256: sha2.sha256,
  }));
import type { SealedSecret } from "./agents-api";

const INFO = { 1: new TextEncoder().encode("roll-seal-v1"), 2: new TextEncoder().encode("roll-seal-v2-p256") } as const;

export function b64url(bytes: Uint8Array): string {
  let s = "";
  for (const b of bytes) s += String.fromCharCode(b);
  return btoa(s).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}

export function fromB64url(s: string): Uint8Array<ArrayBuffer> {
  const bin = atob(s.replace(/-/g, "+").replace(/_/g, "/") + "=".repeat((4 - (s.length % 4)) % 4));
  const out = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
  return out;
}

/** For tests: a fixed ephemeral private key and nonce instead of fresh ones. */
export interface SealFixed {
  ephemeral: Uint8Array;
  nonce: Uint8Array;
}

/** Seals `key` to the daemon whose public key is `sealKey` (base64url), for `endpoint`. */
export function sealKey(sealKey: string, endpoint: string, key: string, fixed?: SealFixed): Promise<SealedSecret> {
  return seal(sealKey, `roll-endpoint:${endpoint}`, key, fixed);
}

/** Seals `plain` to any seal key (base64url: X25519, or a P-256 point), bound to `context`. */
export function sealTo(publicKey: string, context: string, plain: string, fixed?: SealFixed): Promise<SealedSecret> {
  return seal(publicKey, context, plain, fixed, "the public key isn't a seal key");
}

/** Seals an upstream's key to the gateway's daemon (`gateway.key`), for that upstream only. */
export function sealUpstreamKey(sealKey: string, upstream: string, key: string, fixed?: SealFixed): Promise<SealedSecret> {
  return seal(sealKey, `roll-gateway-upstream:${upstream}`, key, fixed);
}

/** Seals what a person pasted after a browser sign-in (`gateway.signin.finish`) to the gateway's daemon, for that sign-in only. */
export function sealGatewaySignin(sealKey: string, signin: string, pasted: string, fixed?: SealFixed): Promise<SealedSecret> {
  return seal(sealKey, `roll-gateway-signin:${signin}`, pasted, fixed);
}

async function seal(sealKey: string, context: string, key: string, fixed?: SealFixed, bad = "the machine's seal key isn't a seal key"): Promise<SealedSecret> {
  const daemon = fromB64url(sealKey);
  if (daemon.length !== 32 && daemon.length !== 65) throw new Error(bad);
  const v = daemon.length === 32 ? 1 : 2;
  const { gcm, x25519, p256, hkdf, sha256 } = await noble();
  const eph = fixed?.ephemeral ?? (v === 1 ? crypto.getRandomValues(new Uint8Array(32)) : p256.utils.randomSecretKey());
  let epk: Uint8Array;
  let shared: Uint8Array;
  if (v === 1) {
    epk = x25519.getPublicKey(eph);
    shared = x25519.getSharedSecret(eph, daemon);
    // The daemon refuses an all-zero secret (a low-order key): so does this side.
    if (shared.every((b) => b === 0)) throw new Error(bad);
  } else {
    epk = p256.getPublicKey(eph, false);
    try {
      // The x-coordinate of the agreed point; throws for a point not on the curve.
      shared = p256.getSharedSecret(eph, daemon, true).subarray(1);
    } catch {
      throw new Error(bad);
    }
  }
  const salt = new Uint8Array(epk.length + daemon.length);
  salt.set(epk, 0);
  salt.set(daemon, epk.length);
  const aes = hkdf(sha256, shared, salt, INFO[v], 32);
  const nonce = fixed?.nonce ?? crypto.getRandomValues(new Uint8Array(12));
  const aad = new TextEncoder().encode(context);
  const ct = gcm(aes, nonce, aad).encrypt(new TextEncoder().encode(key));
  return { v, epk: b64url(epk), nonce: b64url(nonce), ct: b64url(ct) };
}

/**
 * The gateway seals a new key directly to this browser, whether requested by a manager or
 * claimed by a guest. Every host with public keys supports roll-seal-v2-p256, including hosts
 * that require it in FIPS mode. The private key is used for this answer only.
 */
export async function oneTimeKey(): Promise<{ public: string; open: (context: string, box: SealedSecret) => Promise<string> }> {
  const { gcm, p256, hkdf, sha256 } = await noble();
  const secret = p256.utils.randomSecretKey();
  const pub = p256.getPublicKey(secret, false);
  return {
    public: b64url(pub),
    open: async (context, box) => {
      try {
        if (box.v !== 2) throw new Error("the key was sealed in a format this page doesn't open");
        const epk = fromB64url(box.epk);
        const nonce = fromB64url(box.nonce);
        const ct = fromB64url(box.ct);
        if (epk.length !== pub.length || nonce.length !== 12 || ct.length < 16) throw new Error("the sealed key isn't one");
        const shared = p256.getSharedSecret(secret, epk, true).subarray(1);
        const salt = new Uint8Array(epk.length + pub.length);
        salt.set(epk);
        salt.set(pub, epk.length);
        const aes = hkdf(sha256, shared, salt, INFO[2], 32);
        const plain = gcm(aes, nonce, new TextEncoder().encode(context)).decrypt(ct);
        return new TextDecoder().decode(plain);
      } finally {
        secret.fill(0);
      }
    },
  };
}

/** A pair for somebody to keep, as `roll secrets keygen --p256` makes one: what's sealed to `public` opens only with `secret`, which is never sent. */
export async function sealPair(): Promise<{ public: string; secret: string }> {
  const { p256 } = await noble();
  const secret = p256.utils.randomSecretKey();
  return { public: b64url(p256.getPublicKey(secret, false)), secret: b64url(secret) };
}
