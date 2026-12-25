import { expect, it } from "vitest";
import type { Cell } from "@/lib/secrets-api";
import { cutFrom, stopped } from "./stopped";

it("takes the server's reasons apart", () => {
  expect(stopped("cut off from production:/payments STRIPE_SECRET_KEY: a key leaked")).toEqual({ is: "cut", env: "production", path: "/payments", key: "STRIPE_SECRET_KEY", why: "a key leaked" });
  expect(stopped("cut off from staging:/: laptop stolen: maya's")).toEqual({ is: "cut", env: "staging", path: "/", key: undefined, why: "laptop stolen: maya's" });
  expect(stopped("its folder /payments was deleted: what it pushed stays at the target.")).toEqual({ is: "folder", path: "/payments" });
  expect(stopped("VERCEL_TOKEN, the vercel sync's credential, was changed by token:tok_1, who may not make this sync (admin on production:/), so it isn't pushed with: an admin resumes it to push with it")).toEqual({ is: "credential", key: "VERCEL_TOKEN", by: "token:tok_1" });
  expect(stopped("failing since 2026-12-20 08:30 UTC: vercel shop-web: 403 forbidden; an admin resumes it once it's fixed")).toEqual({ is: "failing", since: Date.UTC(2026, 11, 20, 8, 30), error: "vercel shop-web: 403 forbidden" });
  expect(stopped("restored from a backup: an admin resumes it, and acts as its maker from then on")).toEqual({ is: "restored", empty: false });
  expect(stopped("restored without its credential: set it again")).toEqual({ is: "restored", empty: true });
  expect(stopped("something new")).toEqual({ is: "other", why: "something new" });
});

it("knows which values are still the ones it could read", () => {
  const cell = (updated_at: number) => ({ updated_at }) as Cell;
  const of = {
    envs: [{ slug: "production", name: "Production" }] as never,
    secrets: [
      { id: "/payments/A", key: "A", path: "/payments", required: false, cells: { production: cell(5) } },
      { id: "/payments/B", key: "B", path: "/payments", required: false, cells: { production: cell(50) } },
      { id: "/C", key: "C", path: "/", required: false, cells: { production: cell(5) } },
    ],
  };
  const one = cutFrom({ is: "cut", env: "production", path: "/payments", key: "B", why: "" }, 10, of);
  expect([one.from, one.same.length]).toEqual(["B in Production", 0]);
  const folder = cutFrom({ is: "cut", env: "production", path: "/payments", why: "" }, 10, of);
  expect([folder.from, folder.same.map((s) => s.key)]).toEqual(["payments in Production", ["A"]]);
});
