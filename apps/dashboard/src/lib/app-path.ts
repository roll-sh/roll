/**
 * Where the signed-in app lives. Public pages (owners, repositories, the marketing site) link into
 * it only through these, so moving the app (`/dashboard` → `/dashboard`) is a change to this line.
 */
export const APP_BASE = "/dashboard";

/** A path inside the app: `appHref("/account")` is `/dashboard/account`. */
export const appHref = (path = "") => `${APP_BASE}${path}`;
