import { expect, it } from "vitest";
import type { PreviewSettings } from "@/lib/previews-api";
import { askedOnce, losesOf, sessionsGone } from "./preview-loses";

const now = 1_800_000_000_000;
const hour = 3_600_000;
const rules = { ttl_hours: 168, access: "link", sessions: { on: true, days: 14 } } as PreviewSettings;
const preview = (h: number, more = {}) => ({ state: "sleeping" as const, last_active_at: now - h * hour, ...more });
const previews = [preview(1), preview(50), preview(100), preview(100, { kept_until: now + hour }), preview(100, { baseline: true })];

it("asks only for what a save really deletes or ends", () => {
  const has = { previews, sessions: { count: 3, more: false } };
  expect(losesOf(rules, { ttl_hours: 48 }, has, now)[0]).toMatchObject({ danger: true, says: expect.stringMatching(/^2 previews nobody used for 2 days/) });
  expect(losesOf(rules, { ttl_hours: 120 }, has, now)).toEqual([]);
  expect(losesOf(rules, { ttl_hours: 200 }, has, now)).toEqual([]);
  expect(sessionsGone(rules, { sessions: { on: true, days: 3 } }, now)).toEqual({ until: now - 72 * hour });
  expect(losesOf(rules, { sessions: { on: true, days: 3 } }, has, now)[0].says).toBe("3 kept sessions older than 3 days are deleted, and can't be brought back.");
  expect(losesOf(rules, { sessions: { on: false, days: 14 } }, { previews: null, sessions: { count: 0, more: false } }, now)).toEqual([]);
  expect(losesOf({ ...rules, access: "team" }, { access: "link" }, has, now)).toEqual([]);
});

it("still asks when it couldn't be read, and asks once for all of it", () => {
  const all = losesOf(rules, { ttl_hours: 24, access: "team", sessions: { on: false, days: 14 } }, { previews: null, sessions: null }, now);
  expect(all).toHaveLength(3);
  expect(askedOnce(all)).toMatchObject({ title: "Save these rules?", danger: true });
});
