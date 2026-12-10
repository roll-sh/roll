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
