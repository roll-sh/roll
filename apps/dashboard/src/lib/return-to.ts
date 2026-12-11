/**
 * Where to go after signing in (`/signin?return_to=…`): a path on this site, never another host.
 * The path is resolved as a browser resolves a link, which drops tabs and newlines and reads `\`
 * as `/`, so `//host`, `/\host` and `/\t/host` (all another site to a browser) go to the
 * dashboard instead.
 */
export function safeReturn(r: string | null | undefined): string {
  const home = "/dashboard";
  if (!r?.startsWith("/")) return home;
  const base = "http://roll.invalid";
  let u: URL;
  try {
    u = new URL(r, base);
  } catch {
    return home;
  }
  return u.origin === base ? `${u.pathname}${u.search}${u.hash}` : home;
}

/** An OAuth authorize or device page's address, kept while its person signs in: a provider's sign-in
 *  (GitHub, Google, SSO) drops a `return_to` past 512 characters and lands on Home instead. */
const STASH = "roll.return-to";
const STASH_MS = 15 * 60_000;

export function stashReturn(to: string) {
  try {
    sessionStorage.setItem(STASH, JSON.stringify({ to, at: Date.now() }));
  } catch {
    // Private mode: the return_to alone, which a short address survives.
  }
}

/** The kept address, without using it up (sign-in's destination: a provider's leaves for its site first). */
export function peekReturn(): string | null {
  try {
    const raw = sessionStorage.getItem(STASH);
    const s = raw ? (JSON.parse(raw) as { to?: string; at?: number }) : null;
    const to = s?.to ? safeReturn(s.to) : null;
    return to && to.startsWith("/oauth/") && Date.now() - (s?.at ?? 0) < STASH_MS ? to : null;
  } catch {
    return null;
  }
}

/** The address an interrupted OAuth page asked to come back to, once (and only one of roll's own `/oauth/` pages, recently). */
export function takeReturn(): string | null {
  try {
    const raw = sessionStorage.getItem(STASH);
    sessionStorage.removeItem(STASH);
    const s = raw ? (JSON.parse(raw) as { to?: string; at?: number }) : null;
    const to = s?.to ? safeReturn(s.to) : null;
    return to && to.startsWith("/oauth/") && Date.now() - (s?.at ?? 0) < STASH_MS ? to : null;
  } catch {
    return null;
  }
}
