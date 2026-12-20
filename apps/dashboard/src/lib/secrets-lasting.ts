import type { LastingAccess } from "@roll/secrets/types";
import { agoMs, untilMs } from "./time";

/**
 * What a lasting-access row says about its use and its end (docs/secrets.md, "Lasting access that
 * ends"): "last used 3d ago" or "never used" (none for a promote, made once), whether it's flagged
 * unused, and "expires in 12d" or "expired" where its environment's lasting approvals end.
 */
export function lastingNotes(r: Pick<LastingAccess, "lasting" | "last_used_at" | "unused" | "expires_at" | "expired">, now = Date.now()) {
  const promote = r.lasting.registration === "promote";
  return {
    used: promote ? null : r.last_used_at ? `last used ${agoMs(r.last_used_at, now)}` : "never used",
    unused: !promote && r.unused,
    ends: r.expires_at == null ? null : r.expired || r.expires_at <= now ? "expired" : `expires ${untilMs(r.expires_at, now)}`,
    expired: r.expires_at != null && (r.expired || r.expires_at <= now),
  };
}
