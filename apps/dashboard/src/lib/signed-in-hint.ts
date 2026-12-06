/**
 * Whether this browser was signed in when it last asked, as a cookie on the dashboard's own origin
 * (`roll_signed_in=1`). The session itself is an httpOnly cookie only the API's host gets
 * (docs/accounts.md, "Sessions"), so the dashboard's server can't see it: this hint lets it decide
 * before anything renders (`/` sends a signed-in visitor to the app, the public header keeps the
 * avatar's place) instead of flashing the signed-out page first. It's no credential: the API still
 * decides everything, and a stale hint only costs one hop (the app asks again and clears it).
 * `accounts-session.ts` and `code-token.ts` keep it in step with the session and the saved token;
 * start.ts reads it for the server, `signedInHint` (public-pages.ts) for a route.
 */

export const HINT_COOKIE = "roll_signed_in";
const MONTH_S = 30 * 24 * 3600;

/** The hint in a `Cookie` header (or `document.cookie`). */
export function hintIn(cookies: string | null | undefined): boolean {
  if (!cookies) return false;
  return cookies.split(";").some((c) => c.trim() === `${HINT_COOKIE}=1`);
}

/** Set or clear it (in a browser; nothing on the server). */
export function writeHint(signedIn: boolean) {
  if (typeof document === "undefined" || hintIn(document.cookie) === signedIn) return;
  const secure = typeof location !== "undefined" && location.protocol === "https:" ? "; Secure" : "";
  document.cookie = `${HINT_COOKIE}=${signedIn ? "1" : ""}; Path=/; Max-Age=${signedIn ? MONTH_S : 0}; SameSite=Lax${secure}`;
}
