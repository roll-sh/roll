import { expect, it } from "vitest";
import type { AppEvent, Backup, VolumeWork } from "@/lib/apps-api";
import { failedOf, failsNow, goesOf, goingSaid, whysOf } from "./backups-model";

const MINUTE = 60_000, HOUR = 60 * MINUTE;
const made = (at: number): Backup => ({ id: String(at), at, size: 1 });
const event = (kind: string, at: number, data: Record<string, unknown>, environment = "production") => ({ seq: at, at, kind, service: "svc_1", environment, deployment: null, data }) as AppEvent;

it("tells which backup somebody made and which one is what a restore replaced", () => {
  const whys = whysOf(
    [
      event("audit.volume.backed_up", 60, { backup: "60", actor: "usr_a" }),
      event("audit.volume.restored", 92, { backup: "30", before: "90", from: "staging", actor: "usr_b" }),
      // Another environment's, and a preview's, where nothing was kept.
      event("audit.volume.restored", 31, { backup: "1", before: "30", actor: "usr_c" }, "staging"),
      event("audit.volume.restored", 20, { backup: "1", before: null, from: null, actor: null }),
    ],
    "production",
  );
  expect([...whys]).toEqual([
    ["60", { by: "usr_a" }],
    ["90", { before: "30", from: "staging", by: "usr_b" }],
  ]);
});

it("says a backup failed until one works, and which one the next one takes the place of", () => {
  const events = [event("volume.backup_failed", 10 * HOUR, { error: "older" }), event("volume.backup_failed", 11 * HOUR, { error: "no room" }), event("volume.backup_failed", 12 * HOUR, { error: "elsewhere" }, "staging")];
  expect(failedOf(events, "production", 9 * HOUR)).toEqual({ at: 11 * HOUR, why: "no room" });
  expect(failedOf(events, "production", 11.5 * HOUR)).toBeUndefined();
  // One somebody asked for says it itself.
  const asked = { kind: "backup", finished_at: 11.7 * HOUR, error: "the disk is full" } as VolumeWork;
  expect(failedOf(events, "production", 11.5 * HOUR, asked)?.why).toBe("the disk is full");
  expect(failedOf(events, "production", 11.8 * HOUR, asked)).toBeUndefined();
  // Without the list: it's tried every hour, so past two without another failure one worked.
  expect(failsNow(events, "production", 12 * HOUR)?.why).toBe("no room");
  expect(failsNow(events, "production", 14 * HOUR)).toBeUndefined();
  const kept = [made(3), made(2), made(1)];
  expect(goesOf(kept, 3)).toBe(kept[2]);
  expect(goesOf(kept, 7)).toBeUndefined();
});

it("says what goes before fewer are kept, and asks nothing when nothing goes", () => {
  const now = new Date(2026, 11, 24, 12).getTime();
  const daily = (n: number) => Array.from({ length: n }, (_, i) => made(now - (i + 0.5) * 24 * HOUR));
  const there = [{ env: "production", backups: daily(7) }, { env: "staging", backups: daily(2) }];
  expect(goingSaid(there, { every_hours: 24, keep: 3 }, true, now)).toMatch(/newest 3 backups\?.*nobody can bring them back: 4 in Production, the oldest from Dec 18\.$/);
  expect(goingSaid(there, { every_hours: 24, keep: 7 }, true, now)).toBeNull();
  // As many as before and more often: they reach less far back.
  expect(goingSaid(there, { every_hours: 6, keep: 7 }, false, now)).toMatch(/reach back 42 hours\..*: 5 in Production/);
  expect(goingSaid([{ env: "production" }], { every_hours: 24, keep: 3 }, true, now)).toMatch(/What Production has couldn't be read\.$/);
});
