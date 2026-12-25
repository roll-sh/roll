import { describe, expect, it } from "vitest";
import type { NotifyTarget, OpenAlert, Silence, UptimeCheckState } from "@/lib/apps-api";
import { daysOf, hears, isOn, mostFailed, nameFor, standsOf, wrongFor } from "./alerts-model";

const M = 60_000;
const H = 60 * M;
const alert = (opened_at: number, closed_at?: number) => ({ id: `alr_${opened_at}`, seq: opened_at, kind: "alert.errors", service: "svc_a", environment: "production", about: "a in production: errors", opened_at, closed_at, acked: null, escalated_at: null }) as OpenAlert;

describe("what went wrong", () => {
  const now = new Date(2026, 11, 24, 15).getTime();
  const at = (day: number, h: number) => new Date(2026, 11, day, h).getTime();

  it("counts two problems at the same time once, and one that goes on until now", () => {
    expect(wrongFor([alert(at(24, 9), at(24, 11)), alert(at(24, 10), at(24, 12))], at(24, 0), now, now)).toBe(3 * H);
    expect(wrongFor([alert(at(24, 14))], at(24, 0), now, now)).toBe(H);
  });
  it("has no day before it was made, and one over midnight in both", () => {
    const days = daysOf([alert(at(22, 23), at(23, 1))], at(22, 10), now);
    expect(days.map((d) => d.all.length)).toEqual([1, 1, 0]);
    expect(days[1].part).toBeCloseTo(1 / 24);
  });
});

describe("a check", () => {
  const state = (more: Partial<UptimeCheckState>) => ({ name: "health", up: true, failures: 0, last_at: 1, status: 200, ms: 84, error: null, down_since: null, slow: false, ...more }) as UptimeCheckState;
  it("isn't down until the server says so", () => {
    expect(standsOf(state({ failures: 1 }), 0)).toEqual({ tone: "starting", says: "Failed just now" });
    expect(standsOf(state({ up: false, failures: 2, down_since: 0 }), 5 * M).tone).toBe("failed");
    expect(standsOf(undefined, 0).tone).toBeUndefined();
  });
  it("gets a name nobody has to think of", () => {
    expect(nameFor("/api/health?deep=1", ["api-health"])).toBe("api-health-2");
    expect(nameFor("/", [])).toBe("home");
  });
});

it("is quiet inside its hours, in its own time zone and over the end of a week", () => {
  const s = { id: "sil_1", until: Infinity, alerts: [], reason: "", created_at: 0, every: { windows: [{ from: "sun 22:00", to: "mon 02:00" }], timezone: "Europe/Berlin" } } as Silence;
  expect(isOn(s, Date.UTC(2026, 11, 21, 0, 30))).toBe(true);
  expect(isOn(s, Date.UTC(2026, 11, 21, 1, 30))).toBe(false);
  expect(isOn({ ...s, until: 0 }, Date.UTC(2026, 11, 21, 0, 30))).toBe(false);
});

it("names only who hears of this app here", () => {
  const to = { id: "n_1", kind: "slack", events: ["check.down"], environments: [], services: [], previews: false } as unknown as NotifyTarget;
  const production = { name: "production", ephemeral: false };
  expect(hears(to, "svc_a", production)).toBe(true);
  expect(hears({ ...to, services: ["svc_b"] }, "svc_a", production)).toBe(false);
  expect(hears(to, "svc_a", { name: "pr-1", ephemeral: true })).toBe(false);
  expect(hears({ ...to, events: ["deploy.active"] as NotifyTarget["events"] }, "svc_a", production)).toBe(false);
});

it("leaves out a share of too few requests, which the server doesn't judge either", () => {
  expect(mostFailed([0.01, 0.5], [0.02, 10], 300)).toBe(5);
  expect(mostFailed([0.01], [0.02], 300)).toBeUndefined();
});
