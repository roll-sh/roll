/**
 * Read-your-writes across regions (docs/secrets/multi-region.md, 4.8; docs/secrets.md,
 * "Read-your-writes"): the newest `X-Roll-Seq` roll's answers carried, per roll secrets project,
 * sent back as `X-Roll-Min-Seq` on that project's later requests, so a read region never answers
 * older than what this tab wrote or read. A write outside roll secrets that its reads rest on (a
 * token made, a sign-in, a member added, a service's variables) carries one too, kept outside any
 * project and sent with every project's. Bookkeeping only, in memory: nothing shows it.
 */

/** How far behind the kept `seq` the home's answer may be (a minute of beats; a home node's answer
 *  may trail another's by a beat or two): further back, its beacon went back. */
export const SEQ_BACK = 60;

/** Project id (`""`: outside any) → the newest `seq` seen. */
const seen = new Map<string, number>();

/** The roll secrets project a path names, `""` for one outside any; `null` outside roll secrets. */
function secretsProject(path: string): string | null {
  const rest = path.split("?")[0];
  if (rest !== "/v1/secrets" && !rest.startsWith("/v1/secrets/")) return null;
  const m = /^\/v1\/secrets\/projects\/([^/]+)/.exec(rest);
  return m ? decodeURIComponent(m[1]) : "";
}

/** An answer to a request to `path` carried these headers: keep its `X-Roll-Seq` when it's newer.
 *  The home's answer (no `X-Roll-Region`) much further back replaces it, and every other kept one
 *  past it: the home's beacon (one for the deployment) went back (a restore, a reset), and the kept
 *  ones would hold every read up, then send it home. */
export function sawSeq(path: string, headers: Headers) {
  const s = headers.get("x-roll-seq");
  // Up to 15 digits: past that a number isn't exact here, and no beacon gets there.
  if (!s || !/^\d{1,15}$/.test(s)) return;
  const seq = Number(s);
  const key = secretsProject(path) ?? "";
  if (!headers.has("x-roll-region") && seq + SEQ_BACK < (seen.get(key) ?? 0)) {
    for (const [k, kept] of seen) if (seq + SEQ_BACK < kept) seen.set(k, seq);
  }
  if (seq > (seen.get(key) ?? 0)) seen.set(key, seq);
}

/** `headers` for a request to `path`, with the newest `seq` seen for its project or outside any as
 *  `X-Roll-Min-Seq` (as given when there's none). Only to roll secrets: a read region sends every
 *  other product's request home. */
export function withMinSeq(path: string, headers: Record<string, string> | undefined): Record<string, string> | undefined {
  const project = secretsProject(path);
  const seq = project === null ? 0 : Math.max(seen.get(project) ?? 0, seen.get("") ?? 0);
  return seq ? { ...headers, "x-roll-min-seq": String(seq) } : headers;
}

/** Forget every `seq`: on sign-out and when the signed-in account changes (lib/accounts-session.ts),
 *  so what one account read or wrote never holds another's reads. */
export function forgetSeqs() {
  seen.clear();
}
