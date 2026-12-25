import { expect, test } from "vitest";
import type { LogDrain, LogLine } from "@/lib/apps-api";
import { asJson, asText, entriesOf, looksLikeAKey, stoppedCopies, whyStopped, type Kind } from "./log-model";

test("a password or a key somebody looks for stays out of the address", () => {
  for (const key of [
    "sk_live_example",
    "rlt_9fK2mQ8xWv3nB7cL",
    "AKIAIOSFODNN7EXAMPLE",
    "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.abc",
    "postgres://app:hunter22@db.internal/main",
    "password=hunter22",
    "Authorization: Bearer 8f2k1l0q9z",
    "aB3dE5fG7hJ9kL2m",
    "4f6c1d0e9b8a7f6c5d4e3b2a1f0e9d8c7b6a5f4e3d2c1b0a9f8e7d6c5b4a3f2e",
  ])
    expect(looksLikeAKey(key), key).toBe(true);
});

test("what people look for every day goes in it", () => {
  for (const words of [
    "timeout",
    "status:500 slower:300",
    "token expired",
    "/api/users/42?page=2",
    "9b2d41c07f5e8a6331d4c2b90e7fa8156cd3e240",
    "4bf92f3577b34da6a3ce929d0e0e4736",
    "0b9f5a9c-3c0e-4a53-9f0e-7b1d0a4d1c55",
    "k3j9x0a7m2q8z1b4",
    "svc_k3j9x0a7m2q8z1b4",
    "OrderServiceHandler2Factory",
    "192.168.10.24",
  ])
    expect(looksLikeAKey(words), words).toBe(false);
});

test("a file of the lines has all that's shown, the oldest first, as text or one object a line", () => {
  const line = (t: number, text: string, more: Partial<LogLine> = {}): LogLine => ({ t, stream: "stderr", instance: "ins_1", deployment: "dep_1", text, ...more });
  const ended = { key: "end", line: line(5, "It ended", { stream: "system" }), more: [], ended: true };
  const shown = [ended, ...entriesOf([line(1, "up"), line(2, "Error: no", { level: "error", trace: "start" }), line(3, "  at pay.ts:4", { trace: "more" }), line(4, "said\n\"so\"")])];
  expect(asText(shown)).toBe('1970-01-01T00:00:00.001Z ins_1 up\n1970-01-01T00:00:00.002Z ins_1 Error: no\n  at pay.ts:4\n1970-01-01T00:00:00.004Z ins_1 said\n"so"\n1970-01-01T00:00:00.005Z ins_1 It ended\n');
  const read = asJson(shown).trimEnd().split("\n").map((l) => JSON.parse(l) as LogLine);
  expect(read.map((l) => l.text)).toEqual(["up", "Error: no", "  at pay.ts:4", 'said\n"so"']);
  expect(read[1]).toEqual({ t: 2, stream: "stderr", instance: "ins_1", deployment: "dep_1", text: "Error: no", level: "error", trace: "start" });
});

test("somebody who counts on a copy of these lines hears why it stopped", () => {
  const drain = (more: Partial<LogDrain>) => ({ sources: ["runtime"], environments: [], services: [], previews: false, format: "search", cluster: "srch_1", stopped: "elsewhere", ...more }) as unknown as LogDrain;
  const of = (d: LogDrain, kind: Kind = "output", env = "production") => stoppedCopies([d], kind, "svc_web", env).length;
  expect(of(drain({ services: ["svc_web"], environments: ["production"] }))).toBe(1);
  // One that still goes, and those that never took these lines.
  for (const other of [{ stopped: undefined }, { services: ["svc_api"] }, { environments: ["staging"] }, { sources: ["http"] }] as Partial<LogDrain>[]) expect(of(drain(other))).toBe(0);
  expect(of(drain({ sources: ["http"] }), "requests")).toBe(1);
  expect(of(drain({}), "output", "pv-12")).toBe(0);
  expect(whyStopped([drain({})], () => "shop-logs")).toBe("These lines aren't copied any more. The search shop-logs belongs to another project now.");
  // Whoever doesn't see the other project isn't told there is one, nor is a reason that's newer than this page made up.
  for (const stopped of ["not_ours", "asleep"] as LogDrain["stopped"][]) expect(whyStopped([drain({ stopped })], () => "shop-logs")).toBe("These lines aren't copied any more. The search shop-logs isn't this project's any more.");
  // Its id is nothing somebody knows.
  expect(whyStopped([drain({ stopped: "gone" })], () => undefined)).toBe("These lines aren't copied any more. The search they went to isn't there any more.");
});
