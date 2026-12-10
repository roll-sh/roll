import { expect, it } from "vitest";
import { rateLimiter, receiveReport, reportFor } from "./client-errors";

const URL_ = "https://roll.sh/dashboard/client-errors";
const post = (body: string, headers: Record<string, string> = {}) =>
  new Request(URL_, { method: "POST", body, headers: { origin: "https://roll.sh", "cf-connecting-ip": "203.0.113.7", ...headers } });

it("a broken page's report is logged as one bounded line; nothing else reaches the log", async () => {
  const lines: string[] = [];
  const log = (l: string) => lines.push(l);
  const allow = rateLimiter({ per: 2, all: 3 });

  // What the error page sends: its query (a token in a URL) never reaches the log.
  const error = new TypeError("Failed to fetch dynamically imported module: https://roll.sh/assets/code-x.js?token=rlt_secret");
  const report = reportFor("route", error, "/dashboard/code", true);
  expect(await receiveReport(post(JSON.stringify(report)), log, allow).then((r) => r.status)).toBe(204);
  expect(lines).toHaveLength(1);
  expect(lines[0]).not.toContain("rlt_secret");
  expect(JSON.parse(lines[0])).toMatchObject({ event: "dashboard_client_error", kind: "route", path: "/dashboard/code", stale: true, name: "TypeError" });

  // Another site, a body past 4 KiB, something that isn't a report, and a flood: refused, unlogged.
  expect((await receiveReport(post(JSON.stringify(report), { origin: "https://evil.example" }), log, allow)).status).toBe(403);
  expect((await receiveReport(post("x".repeat(5000)), log, allow)).status).toBe(413);
  expect((await receiveReport(post('{"kind":"route","path":"no-slash"}'), log, allow)).status).toBe(400);
  expect((await receiveReport(post(JSON.stringify(report)), log, allow)).status).toBe(204);
  expect((await receiveReport(post(JSON.stringify(report)), log, allow)).status).toBe(429);
  // Past the global cap, a new address is refused too.
  expect((await receiveReport(post(JSON.stringify(report), { "cf-connecting-ip": "198.51.100.1" }), log, allow)).status).toBe(204);
  expect((await receiveReport(post(JSON.stringify(report), { "cf-connecting-ip": "198.51.100.2" }), log, allow)).status).toBe(429);
  expect(lines).toHaveLength(3);
  for (const l of lines) expect(l).not.toContain("\n");
});
