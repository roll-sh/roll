import { readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { afterEach, describe, expect, it, vi } from "vitest";
import { CLIPBOARD_MS, copySecret } from "./clipboard";

const dir = join(__dirname, "../components/secrets");

/** What stands from here to the brace that closes it, or to the next tag. */
function upTo(text: string, from: number, braced: boolean) {
  let open = 1, at = from;
  if (!braced) return text.slice(from, text.indexOf("<", from));
  for (; open; at++) open += text[at] === "{" ? 1 : text[at] === "}" ? -1 : 0;
  return text.slice(from, at - 1);
}

describe("roll secrets' pages copy only through lib/clipboard", () => {
  it("no component writes to the clipboard itself, so every copied value is cleared", () => {
    const direct = readdirSync(dir)
      .filter((f) => /\.tsx?$/.test(f) && !/\.test\.tsx?$/.test(f))
      .filter((f) => /clipboard\??\.writeText/.test(readFileSync(join(dir, f), "utf8")));
    expect(direct, "use copySecret (a value) or copyText (not a value) from @/lib/clipboard").toEqual([]);
  });

  it("copies with copyText (never cleared) only what's been looked at and holds no credential", () => {
    // Public material and references. Anything holding a token, a key or a value is copySecret's.
    const reviewed = [
      "cas.tsx: c.certificate",
      "cas.tsx: signed.certificate",
      "env-view.tsx: ref",
      "identities.tsx: snippet.text",
      "ssh-cas.tsx: what === \"key\" ? c.public_key : (c.known_hosts ?? \"\")",
      "transit-keys.tsx: all[all.length - 1]?.pem ?? \"\"",
    ];
    const calls = readdirSync(dir)
      .filter((f) => /\.tsx?$/.test(f) && !/\.test\.tsx?$/.test(f))
      .flatMap((f) => [...readFileSync(join(dir, f), "utf8").matchAll(/\bcopyText\(((?:[^()]|\([^()]*\))*)\)/g)].map((m) => `${f}: ${m[1]}`))
      .sort();
    expect(calls, "a credential goes through copySecret; add plain text here once you've checked it holds none").toEqual(reviewed);
  });

  const page = join(__dirname, "../components/resource/secrets");
  const files = readdirSync(page).filter((f) => f.endsWith(".tsx") && !f.endsWith(".test.tsx")).map((f) => [f, readFileSync(join(page, f), "utf8")] as const);

  it("nor does the card's own page: a value goes by copySecret, <CopyValue> or <Once>", () => {
    expect(files.filter(([, t]) => /clipboard\??\.writeText|\bcopy(Plain|Text)\(/.test(t)).map(([f]) => f)).toEqual([]);
  });

  it("and what its plain copy buttons take has been looked at and holds no credential", () => {
    // Public halves, ids, addresses and commands. A key or a code just made stands beside them in <Once>,
    // and the commands say THE_KEY, `…` or where it's read from in its place.
    const reviewed: Record<string, string[]> = {
      "cert-acme.tsx": ['at === "certbot" ? certbot(undefined, made) : at === "Caddy" ? caddy(made) : issuer(ca, made)', "made.key_id", "s.directory"],
      "cert-ca.tsx": ["(x.ca_chain ?? x.certificate).trim()", "`${ROLL_API}/v1/secrets/crl/${x.id}`", "`${ROLL_API}/v1/secrets/ocsp/${x.id}`", "made.certificate.trim()", "made.serial", "p.certificate.trim()", "p.cross_signed.trim()", "x.cross_signed.trim()", "x.csr.trim()"],
      "cert-est.tsx": ["`curl --user ${made.username} \\\\\\n  -H 'Content-Type: application/pkcs10' --data-binary @request.b64 \\\\\\n  ${made.base}/simpleenroll`", "made.username", "proxy.cert_header", "proxy.proof_header", "s.base", "s.well_known"],
      "cert-public.tsx": ['lets(v.key_name.trim(), webWrong(v.domains) ? "" : v.domains)', "rights(byRole).run"],
      "cert-ssh.tsx": ["HostCertificate /etc/ssh/ssh_host_ed25519_key-cert.pub", "`echo ${word(x.known_hosts)} >> ~/.ssh/known_hosts`", "line", "made.certificate", "trusts(x)", "x.public_key"],
      "cert-transit.tsx": ["k.pem.trim()", "uses[how](x, signs)"],
      "certs-form.tsx": ["text"],
      "connect.tsx": ["children", "text"],
      "first.tsx": ["code"],
      "side.tsx": ["line"],
      "source-form.tsx": ["first.run"],
      "sources.tsx": ["startLine(c)", "startLine(c, { identity: who?.id })"],
      "sync-trust.tsx": ["googleProvider({ issuer, project: project.id })", "run", "s.subject!"],
      "syncs-place.tsx": ["s.remote_id"],
    };
    const taken = files.map(([f, t]) => [
      f,
      [...t.matchAll(/<(?:CopyText|Copied|CopyButton)\b[^>]*?\btext=\{|<Code>\{?/g)]
        .map((m) => upTo(t, m.index + m[0].length, m[0].endsWith("{")))
        .filter((x) => !/^\w+\.id$/.test(x))
        .sort(),
    ] as const);
    expect(Object.fromEntries(taken.filter(([, x]) => x.length)), "a credential goes through <Once> or <CopyValue>; add plain text here once you've checked it holds none").toEqual(reviewed);
    // A press that copies without a button of its own: only names.
    const pressed = files.flatMap(([f, t]) => [...t.matchAll(/\bcopyOrSay\(((?:[^()]|\((?:[^()]|\([^()]*\))*\))*)\)/g)].map((m) => `${f}: ${m[1]}`));
    expect(pressed.sort()).toEqual(["one.tsx: s.key", 'several.tsx: list.map((s) => s.key).join("\\n")']);
  });

  afterEach(() => {
    vi.useRealTimers();
    vi.unstubAllGlobals();
  });

  it("clears a copied value after 90 seconds, once the page has the focus again, unless something else was copied in it since", async () => {
    vi.useFakeTimers();
    let board = "";
    let focused = true;
    const listeners: Record<string, () => void> = {};
    const on = (k: string, f: () => void) => (listeners[k] = f);
    vi.stubGlobal("navigator", { clipboard: { writeText: async (t: string) => void (board = t) } });
    vi.stubGlobal("window", { addEventListener: on, removeEventListener: () => {} });
    vi.stubGlobal("document", { hasFocus: () => focused, visibilityState: "visible", addEventListener: on, removeEventListener: () => {} });
    await copySecret("fake-value-1");
    expect(board).toBe("fake-value-1");
    await vi.advanceTimersByTimeAsync(CLIPBOARD_MS);
    expect(board).toBe("");

    // Pasted elsewhere: the window loses the focus, and the page can't write until it's back.
    await copySecret("fake-value-2");
    focused = false;
    listeners.blur?.();
    await vi.advanceTimersByTimeAsync(CLIPBOARD_MS);
    expect(board).toBe("fake-value-2");
    focused = true;
    listeners.focus();
    await vi.advanceTimersByTimeAsync(0);
    expect(board, "cleared on the way back").toBe("");

    await copySecret("fake-value-3");
    listeners.copy();
    await vi.advanceTimersByTimeAsync(CLIPBOARD_MS);
    expect(board, "a copy in the page since: left alone").toBe("fake-value-3");
  });
});
