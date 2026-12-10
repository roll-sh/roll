/**
 * Sealed boxes, as crates/roll-seal makes and opens them (docs/secrets.md, "Sealed boxes"), in two
 * formats told apart by the box's `v` (compared whole) and the key's length:
 *
 * - `roll-seal-v1` (`v: 1`): X25519 between a fresh key pair and the recipient's 32-byte key;
 * - `roll-seal-v2-p256` (`v: 2`): ECDH on P-256 with the recipient's 65-byte uncompressed point,
 *   the shared x-coordinate as the secret (what a FIPS build of rolld seals with).
 *
 * Both then take HKDF-SHA256 with salt `epk ‖ recipient` and the format's name as info into an
 * AES-256-GCM key, a random 12-byte nonce, and the context as the associated data, so a box opens
 * only for the purpose it was sealed for.
 *
 * Pure JS (`@noble`), so it runs in Node, workers and browsers on plain http alike.
 */
import { gcm } from "@noble/ciphers/aes";
import { x25519 } from "@noble/curves/ed25519";
import { p256 } from "@noble/curves/nist";
import { hkdf } from "@noble/hashes/hkdf";
import { sha256 } from "@noble/hashes/sha2";
import { randomBytes } from "@noble/hashes/utils";
import type { Sealed } from "./types.js";

const INFO = { 1: new TextEncoder().encode("roll-seal-v1"), 2: new TextEncoder().encode("roll-seal-v2-p256") } as const;

export function b64url(bytes: Uint8Array): string {
  let s = "";
  for (const b of bytes) s += String.fromCharCode(b);
  return btoa(s).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}

export function fromB64url(s: string): Uint8Array {
  const bin = atob(s.replace(/-/g, "+").replace(/_/g, "/") + "=".repeat((4 - (s.length % 4)) % 4));
  const out = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
  return out;
}

/** How a key pair is made: `p256` for a P-256 key (`roll-seal-v2-p256`, which a FIPS build of rolld needs); X25519 otherwise. */
export type KeyOptions = { p256?: boolean };

/**
 * A key pair: `publicKey` (base64url) is what `resolve`'s `sealTo` takes; keep `secretKey` in the
 * process. `p256` says which curve the secret key is on (both are 32 bytes).
 */
export type KeyPair = { publicKey: string; secretKey: Uint8Array; p256: boolean };

const curve = (o?: KeyOptions) => (o?.p256 ? p256 : x25519);

export function generateKeyPair(o?: KeyOptions): KeyPair {
  const secretKey = curve(o).utils.randomSecretKey();
  return { publicKey: publicKey(secretKey, o), secretKey, p256: !!o?.p256 };
}

/** The base64url public key of a secret key: X25519's 32 bytes, or with `p256`, P-256's 65-byte uncompressed point. */
export const publicKey = (secretKey: Uint8Array, o?: KeyOptions) => b64url(o?.p256 ? p256.getPublicKey(secretKey, false) : x25519.getPublicKey(secretKey));

function key(v: 1 | 2, shared: Uint8Array, epk: Uint8Array, recipient: Uint8Array): Uint8Array {
  if (shared.every((b) => b === 0)) throw new Error("not a usable key");
  const salt = new Uint8Array(epk.length + recipient.length);
  salt.set(epk);
  salt.set(recipient, epk.length);
  return hkdf(sha256, shared, salt, INFO[v], 32);
}

/** P-256's shared secret: the x-coordinate of the agreed point. */
const p256Shared = (secretKey: Uint8Array, peer: Uint8Array) => p256.getSharedSecret(secretKey, peer, true).subarray(1);

/** Opens a box sealed to `secretKey` for `context` (an X25519 key for `v: 1`, a P-256 key for `v: 2`); throws when it doesn't open. */
export function openSealed(box: Sealed, secretKey: Uint8Array, context: string): Uint8Array {
  try {
    if (box.v !== 1 && box.v !== 2) throw new Error();
    const epk = fromB64url(box.epk);
    const nonce = fromB64url(box.nonce);
    const ct = fromB64url(box.ct);
    // At least the 16-byte tag, as every client checks before opening.
    if (epk.length !== (box.v === 1 ? 32 : 65) || nonce.length !== 12 || ct.length < 16) throw new Error();
    const k =
      box.v === 1
        ? key(1, x25519.getSharedSecret(secretKey, epk), epk, x25519.getPublicKey(secretKey))
        : key(2, p256Shared(secretKey, epk), epk, p256.getPublicKey(secretKey, false));
    return gcm(k, nonce, new TextEncoder().encode(context)).decrypt(ct);
  } catch {
    throw new Error("the box doesn't open");
  }
}

/** Seals `plain` to `recipient` (a base64url X25519 key, or P-256 uncompressed point) for `context`, as the server does. */
export function sealTo(recipient: string, context: string, plain: Uint8Array | string): Sealed {
  const to = fromB64url(recipient);
  if (to.length !== 32 && to.length !== 65) throw new Error("the recipient is a base64url X25519 key (32 bytes) or P-256 point (65 bytes, uncompressed)");
  const v = to.length === 32 ? 1 : 2;
  const msg = typeof plain === "string" ? new TextEncoder().encode(plain) : plain;
  const nonce = randomBytes(12);
  if (v === 1) {
    const esk = x25519.utils.randomSecretKey();
    const epk = x25519.getPublicKey(esk);
    const ct = gcm(key(1, x25519.getSharedSecret(esk, to), epk, to), nonce, new TextEncoder().encode(context)).encrypt(msg);
    return { v, epk: b64url(epk), nonce: b64url(nonce), ct: b64url(ct) };
  }
  const esk = p256.utils.randomSecretKey();
  const epk = p256.getPublicKey(esk, false);
  // Throws for a point not on the curve.
  const ct = gcm(key(2, p256Shared(esk, to), epk, to), nonce, new TextEncoder().encode(context)).encrypt(msg);
  return { v, epk: b64url(epk), nonce: b64url(nonce), ct: b64url(ct) };
}
