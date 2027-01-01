/** A JSON Web Token opened, explained and checked, with the browser's own WebCrypto. */

export interface Decoded {
  header: Record<string, unknown>;
  payload: Record<string, unknown>;
  /** The three parts as they stand. */
  parts: [string, string, string];
}

function bytes(b64url: string): Uint8Array<ArrayBuffer> {
  const s = atob(b64url.replace(/-/g, "+").replace(/_/g, "/"));
  return Uint8Array.from(s, (c) => c.charCodeAt(0));
}
const b64url = (b: Uint8Array) => btoa(String.fromCharCode(...b)).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");

export function decode(raw: string): Decoded | { error: string } {
  const s = raw.trim().replace(/^(authorization:\s*)?bearer\s+/i, "").replace(/^["']|["']$/g, "").replace(/\s+/g, "");
  const parts = s.split(".");
  if (!s) return { error: "Paste a token. It starts with eyJ." };
  if (parts.length === 5) return { error: "This token is encrypted (a JWE, five parts). Only whoever has its key can read it." };
  if (parts.length !== 3) return { error: `A JWT has three parts with dots between them, and this has ${parts.length}.` };
  const open = (part: string, name: string) => {
    let text: string;
    try {
      text = new TextDecoder("utf-8", { fatal: true }).decode(bytes(part));
    } catch {
      return `The ${name} isn’t base64url, so part of it is probably missing.`;
    }
    try {
      const v: unknown = JSON.parse(text);
      return v && typeof v === "object" && !Array.isArray(v) ? (v as Record<string, unknown>) : `The ${name} isn’t a JSON object.`;
    } catch {
      return `The ${name} isn’t JSON, so this isn’t a JWT or part of it is missing.`;
    }
  };
  const header = open(parts[0]!, "header");
  if (typeof header === "string") return { error: header };
  const payload = open(parts[1]!, "payload");
  if (typeof payload === "string") return { error: payload };
  return { header, payload, parts: parts as [string, string, string] };
}

/** What a claim means. The first seven are RFC 7519's, the rest OpenID Connect's and OAuth's. */
const CLAIMS: Record<string, string> = {
  iss: "Who made the token",
  sub: "Who or what it’s about, usually the user’s id",
  aud: "Who it’s meant for. Anybody else has to refuse it",
  exp: "When it stops working",
  nbf: "When it starts working",
  iat: "When it was made",
  jti: "Its own id, so one token can be cancelled",
  azp: "The app it was made for",
  client_id: "The app that asked for it",
  scope: "What it allows",
  scp: "What it allows",
  roles: "The roles it gives",
  groups: "The groups the person is in",
  name: "The person’s name",
  given_name: "First name",
  family_name: "Last name",
  preferred_username: "The name they sign in with",
  email: "Their email address",
  email_verified: "Whether the address was confirmed",
  picture: "Their picture",
  nonce: "Ties it to one sign-in, against replay",
  auth_time: "When the person signed in",
  acr: "How strong the sign-in was",
  amr: "How they signed in, such as a password or a code",
  at_hash: "Ties it to an access token",
  sid: "The session it belongs to",
  tid: "The organization (Microsoft Entra)",
  org_id: "The organization",
};
const HEADER: Record<string, string> = {
  alg: "How it’s signed",
  typ: "What kind of token it is",
  kid: "Which of the issuer’s keys signed it",
  jku: "Where its keys are. Never fetch an address a token gives you",
  cty: "What’s inside, if it’s another token",
};
const TIMES = ["exp", "nbf", "iat", "auth_time", "updated_at"];

export interface Claim {
  name: string;
  value: string;
  means: string;
  /** The instant it stands for. */
  at?: number;
}
const show = (v: unknown) => (typeof v === "string" ? v : JSON.stringify(v));
export const claims = (payload: Record<string, unknown>): Claim[] =>
  Object.entries(payload).map(([name, v]) => ({ name, value: show(v), means: CLAIMS[name] ?? (name.includes("://") || name.includes(":") ? "The issuer’s own, named by address" : "The issuer’s own"), at: TIMES.includes(name) && typeof v === "number" ? v * 1000 : undefined }));
export const headerClaims = (header: Record<string, unknown>): Claim[] => Object.entries(header).map(([name, v]) => ({ name, value: show(v), means: HEADER[name] ?? "The issuer’s own" }));

export type Life = { state: "live" | "expired" | "early" | "forever"; from?: number; until?: number };
const num = (v: unknown) => (typeof v === "number" && Number.isFinite(v) ? v * 1000 : undefined);
export function life(payload: Record<string, unknown>, now: number): Life {
  const until = num(payload.exp);
  const from = num(payload.nbf) ?? num(payload.iat);
  const nbf = num(payload.nbf);
  return { state: until !== undefined && now >= until ? "expired" : nbf !== undefined && now < nbf ? "early" : until === undefined ? "forever" : "live", from, until };
}

/** What a careful person would say about it. */
export function jwtNotes({ header, payload, parts }: Decoded): string[] {
  const out: string[] = [];
  if (String(header.alg).toLowerCase() === "none") out.push("It isn’t signed (alg is none), so anybody can write one. Refuse it.");
  else if (!parts[2]) out.push("The signature is missing. Nothing in it can be trusted.");
  for (const k of ["exp", "nbf", "iat"]) {
    const v = payload[k];
    if (typeof v === "string") out.push(`${k} is text. It has to be a number of seconds, and many libraries refuse this.`);
    else if (typeof v === "number" && v > 1e11) out.push(`${k} is in milliseconds. JWTs count in seconds, so this reads as the year ${Math.round(1970 + v / 31_556_952).toLocaleString("en-US")}.`);
  }
  if (payload.exp === undefined) out.push("It never expires. Whoever gets hold of it can use it for good.");
  else if (typeof payload.exp === "number" && typeof payload.iat === "number" && payload.exp < 1e11 && payload.exp - payload.iat > 90 * 86_400) out.push(`It works for ${Math.round((payload.exp - payload.iat) / 86_400)} days. A stolen one does too.`);
  const secret = Object.keys(payload).find((k) => /passw|secret|private|ssn|card_?number/i.test(k));
  if (secret) out.push(`${secret} can be read by anybody who has the token. A JWT is signed, never hidden.`);
  return out;
}

// The signature

type Alg = { name: string; hash?: string; curve?: string; salt?: number };
const ALGS: Record<string, Alg> = {
  HS256: { name: "HMAC", hash: "SHA-256" },
  HS384: { name: "HMAC", hash: "SHA-384" },
  HS512: { name: "HMAC", hash: "SHA-512" },
  RS256: { name: "RSASSA-PKCS1-v1_5", hash: "SHA-256" },
  RS384: { name: "RSASSA-PKCS1-v1_5", hash: "SHA-384" },
  RS512: { name: "RSASSA-PKCS1-v1_5", hash: "SHA-512" },
  PS256: { name: "RSA-PSS", hash: "SHA-256", salt: 32 },
  PS384: { name: "RSA-PSS", hash: "SHA-384", salt: 48 },
  PS512: { name: "RSA-PSS", hash: "SHA-512", salt: 64 },
  ES256: { name: "ECDSA", hash: "SHA-256", curve: "P-256" },
  ES384: { name: "ECDSA", hash: "SHA-384", curve: "P-384" },
  ES512: { name: "ECDSA", hash: "SHA-512", curve: "P-521" },
  EdDSA: { name: "Ed25519" },
  Ed25519: { name: "Ed25519" },
};
/** Whether its key is a shared secret, a public key, or nothing this page can check. */
export const keyKind = (alg: unknown): "secret" | "public" | null => (!ALGS[String(alg)] ? null : ALGS[String(alg)]!.name === "HMAC" ? "secret" : "public");

/** `BEGIN RSA PUBLIC KEY` holds only the two numbers: WebCrypto wants them inside an SPKI. */
function spki(rsa: Uint8Array): Uint8Array<ArrayBuffer> {
  const der = (tag: number, ...body: Uint8Array[]) => {
    const n = body.reduce((a, b) => a + b.length, 0);
    const len = n < 128 ? [n] : n < 256 ? [0x81, n] : [0x82, n >> 8, n & 255];
    return Uint8Array.from([tag, ...len, ...body.flatMap((b) => [...b])]);
  };
  const algorithm = Uint8Array.from([0x30, 0x0d, 0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01, 0x05, 0x00]);
  return der(0x30, algorithm, der(0x03, Uint8Array.from([0]), rsa));
}

export type Verdict = { ok: boolean; note?: string } | { error: string };

export async function verify(token: Decoded, key: string, base64 = false): Promise<Verdict> {
  const name = String(token.header.alg);
  const alg = ALGS[name];
  const k = key.trim();
  if (name.toLowerCase() === "none") return { error: "It isn’t signed, so there’s nothing to check." };
  if (!alg) return { error: `This page can’t check ${name}.` };
  if (!token.parts[2]) return { error: "The signature is missing." };
  if (/PRIVATE KEY/.test(k) || /"d"\s*:/.test(k)) return { error: "That’s the private key. Checking needs only the public one, so paste that." };
  const params = { name: alg.name, ...(alg.hash && { hash: alg.hash }), ...(alg.curve && { namedCurve: alg.curve }), ...(alg.salt && { saltLength: alg.salt }) };
  let imported: CryptoKey;
  let note: string | undefined;
  try {
    if (alg.name === "HMAC") {
      if (/BEGIN .*(PUBLIC KEY|CERTIFICATE)/.test(k)) return { error: `The token says ${name}, which uses a shared secret, and you pasted a public key. A server that accepts this pair lets anybody sign tokens.` };
      const secret = base64 ? bytes(k) : new TextEncoder().encode(key);
      const least = Number(name.slice(2)) / 8;
      if (secret.length < least) note = `The secret is ${secret.length} bytes. ${name} wants at least ${least} (RFC 7518), or it can be guessed offline.`;
      imported = await crypto.subtle.importKey("raw", secret, params, false, ["verify"]);
    } else if (k.startsWith("{")) {
      const json = JSON.parse(k) as JsonWebKey & { kid?: string; keys?: (JsonWebKey & { kid?: string })[] };
      const jwk = json.keys ? (json.keys.find((x) => x.kid === token.header.kid) ?? (json.keys.length === 1 ? json.keys[0] : undefined)) : json;
      if (!jwk) return { error: `None of those keys has the token’s kid${token.header.kid ? ` (${String(token.header.kid)})` : ""}.` };
      const { kty, n, e, crv, x, y } = jwk;
      imported = await crypto.subtle.importKey("jwk", { kty, n, e, crv, x, y }, params, false, ["verify"]);
    } else {
      if (/BEGIN CERTIFICATE/.test(k)) return { error: "That’s a certificate. Take the key out of it with: openssl x509 -in cert.pem -pubkey -noout" };
      const body = /-----BEGIN (RSA )?PUBLIC KEY-----([\s\S]+?)-----END/.exec(k);
      if (!body) return { error: `${name} is checked with a public key: a PEM that starts with BEGIN PUBLIC KEY, or a JWK.` };
      const der = bytes(body[2]!.replace(/\s|\\n/g, ""));
      imported = await crypto.subtle.importKey("spki", body[1] ? spki(der) : der, params, false, ["verify"]);
    }
  } catch {
    return { error: alg.name === "HMAC" ? "That secret isn’t base64." : `That isn’t a key for ${name}.` };
  }
  try {
    return { ok: await crypto.subtle.verify(params, imported, bytes(token.parts[2]), new TextEncoder().encode(`${token.parts[0]}.${token.parts[1]}`)), note };
  } catch {
    return { ok: false, note };
  }
}

/** The secret of the page's own example, shown on the page. */
export const EXAMPLE_SECRET = "this-secret-is-on-a-web-page-never-use-it";
/** A real token, signed with it: made 20 minutes before `now` and good for an hour. */
export async function exampleToken(now: number): Promise<string> {
  const iat = Math.floor(now / 1000) - 1200;
  const enc = (v: unknown) => b64url(new TextEncoder().encode(JSON.stringify(v)));
  const body = `${enc({ alg: "HS256", typ: "JWT" })}.${enc({ iss: "https://auth.example.com", sub: "user_2048", aud: "https://api.example.com", iat, exp: iat + 3600, scope: "orders:read orders:write", email: "ada@example.com" })}`;
  const key = await crypto.subtle.importKey("raw", new TextEncoder().encode(EXAMPLE_SECRET), { name: "HMAC", hash: "SHA-256" }, false, ["sign"]);
  return `${body}.${b64url(new Uint8Array(await crypto.subtle.sign("HMAC", key, new TextEncoder().encode(body))))}`;
}
