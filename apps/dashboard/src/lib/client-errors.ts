/**
 * Errors that reach someone (docs/dashboard-polish.md, "Failing"): when a page breaks, the error
 * page sends one report to the dashboard's own server (`POST /dashboard/client-errors`), which
 * writes it as one JSON line on stderr, where the fleet's container logs already go. No rolld
 * route, no store, nothing about who was signed in.
 *
 * The endpoint is open, so it trusts nothing it's sent: same origin only, 4 KiB at most, a fixed
 * set of fields each cut to size, query strings dropped wherever they appear, and a rate per
 * address plus one for everyone, so a flood can't fill the logs.
 *
 * The fleet counts these lines (deploy/cloud's metric filters `RollCloud/DashboardErrors` and
 * `DashboardStaleErrors`, alarmed outside deploy rollbacks): keep one JSON object a line, `event`
 * exactly "dashboard_client_error" and `stale` a JSON boolean, or the filters stop counting.
 * A drawing that stopped (`@roll/brand`'s `useDrawing`) left its page whole, so its line has an
 * `event` of its own, "dashboard_drawing_stopped", and no broken page is counted for it.
 */

export const REPORT_PATH = "/dashboard/client-errors";

/** Where in the dashboard it broke: a route (loader, code that didn't arrive), a page's own render, the agents page, a canvas. */
export type ReportKind = "route" | "content" | "agents" | "drawing";

export interface Report {
  kind: ReportKind;
  /** The page, without its query: `/dashboard/code`. */
  path: string;
  name: string;
  message: string;
  /** The first lines of the stack. */
  stack: string[];
  /** A chunk from a build a deploy replaced (lib/stale-build.ts). */
  stale: boolean;
}

const MAX_BODY = 4096;
const KINDS: ReadonlySet<string> = new Set(["route", "content", "agents", "drawing"]);

/** A URL's query and fragment, wherever one appears in text: `?token=…` never reaches a log. */
const QUERY = /[?#][^\s)'"]*/g;

function text(v: unknown, max: number): string {
  // Control characters out (a log line stays one line), queries out, then cut to size.
  return typeof v === "string" ? v.replace(/[\u0000-\u001f\u007f]+/g, " ").replace(QUERY, "").slice(0, max) : "";
}

/** The report in a body, or null if it isn't one. Only these fields, each cut to size. */
export function parseReport(body: unknown): Report | null {
  if (!body || typeof body !== "object") return null;
  const b = body as Record<string, unknown>;
  const kind = typeof b.kind === "string" && KINDS.has(b.kind) ? (b.kind as ReportKind) : null;
  const path = text(b.path, 200);
  if (!kind || !path.startsWith("/")) return null;
  const stack = Array.isArray(b.stack) ? b.stack.slice(0, 12).map((l) => text(l, 200)).filter(Boolean) : [];
  return { kind, path, name: text(b.name, 60) || "Error", message: text(b.message, 300), stack, stale: b.stale === true };
}

/** What the error page sends: the same fields, already cut, so the server keeps it whole. */
export function reportFor(kind: ReportKind, error: unknown, path: string, stale: boolean): Report {
  const e = error instanceof Error ? error : null;
  return (
    parseReport({
      kind,
      path,
      name: e?.name ?? typeof error,
      message: e ? e.message : String(error),
      stack: e?.stack?.split("\n").slice(1) ?? [],
      stale,
    }) ?? { kind, path: "/", name: "Error", message: "", stack: [], stale }
  );
}

/** Sends a report once, without holding up the page (a beacon survives a reload that follows it). */
export function sendReport(report: Report) {
  try {
    const body = JSON.stringify(report);
    if (navigator.sendBeacon?.(REPORT_PATH, body)) return;
    void fetch(REPORT_PATH, { method: "POST", body, keepalive: true, headers: { "content-type": "text/plain" } }).catch(() => {});
  } catch {
    // Reporting must never be the second thing to break.
  }
}

/** Fixed windows: at most `per` reports a minute from one address, `all` from everyone. */
export function rateLimiter({ per = 10, all = 300, window = 60_000 } = {}) {
  let start = 0;
  let total = 0;
  const counts = new Map<string, number>();
  return (address: string, now = Date.now()): boolean => {
    if (now - start >= window) {
      start = now;
      total = 0;
      counts.clear();
    }
    const n = counts.get(address) ?? 0;
    if (n >= per || total >= all) return false;
    // A flood of made-up addresses can't grow the map past the global cap.
    counts.set(address, n + 1);
    total++;
    return true;
  };
}

const limit = rateLimiter();

/**
 * Whether an `Origin` is this site's own. The host decides, not the scheme: TLS ends in front of
 * this server, so what a browser sent from https://roll.sh arrives here as http://roll.sh.
 */
function ownOrigin(origin: string, request: Request): boolean {
  return URL.canParse(origin) && new URL(origin).host === new URL(request.url).host;
}

/** The body as text, or null past `max` bytes: a chunked body that never says its length stops there. */
async function readCapped(request: Request, max: number): Promise<string | null> {
  if (!request.body) return "";
  const reader = request.body.getReader();
  const parts: Uint8Array[] = [];
  let size = 0;
  for (;;) {
    const { done, value } = await reader.read();
    if (done) break;
    size += value.byteLength;
    if (size > max) {
      void reader.cancel();
      return null;
    }
    parts.push(value);
  }
  const all = new Uint8Array(size);
  let at = 0;
  for (const p of parts) {
    all.set(p, at);
    at += p.byteLength;
  }
  return new TextDecoder().decode(all);
}

/**
 * The server side: 204 once logged, 400 for what isn't a report, 403 from another origin, 413 too
 * big, 429 over the rate. `log` is where the line goes (stderr in the server).
 */
export async function receiveReport(request: Request, log: (line: string) => void = (l) => console.error(l), allow = limit, now = Date.now()): Promise<Response> {
  const origin = request.headers.get("origin");
  if (origin !== null && !ownOrigin(origin, request)) return new Response(null, { status: 403 });
  if (Number(request.headers.get("content-length") ?? 0) > MAX_BODY) return new Response(null, { status: 413 });
  const raw = await readCapped(request, MAX_BODY);
  if (raw === null) return new Response(null, { status: 413 });
  let report: Report | null = null;
  try {
    report = parseReport(JSON.parse(raw));
  } catch {
    // Not JSON: not a report.
  }
  if (!report) return new Response(null, { status: 400 });
  // Behind the fleet's proxies the first forwarded address is the browser's; a spoofed one only
  // moves the sender into another bucket, and the global cap still holds.
  const address = request.headers.get("cf-connecting-ip") ?? request.headers.get("x-forwarded-for")?.split(",")[0]?.trim() ?? "direct";
  if (!allow(address, now)) return new Response(null, { status: 429 });
  log(JSON.stringify({ event: report.kind === "drawing" ? "dashboard_drawing_stopped" : "dashboard_client_error", at: new Date(now).toISOString(), ...report }));
  return new Response(null, { status: 204 });
}
