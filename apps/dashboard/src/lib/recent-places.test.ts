import { expect, it } from "vitest";
import type { Jump } from "./jump";
import { recentJumps } from "./recent-places";

const place = (href: string, label: string): Jump => ({ id: `x:${href}`, label, hint: "Page", href });
const targets = [place("/dashboard/redis", "Redis"), place("/dashboard/projects/prj_1", "shop"), place("/dashboard/streams?stream=st_1", "shop-events"), place("/dashboard/projects/prj_1/secrets", "shop secrets")];

it("⌘K's Recent: the newest pages that are still places, not the one open, a page with its own query by its path", () => {
  const visited = [
    "/dashboard/projects/prj_1", // open now
    "/dashboard/streams?stream=st_1",
    "/dashboard/storage/gone", // no longer a place
    "/dashboard/projects/prj_1/secrets?env=production&path=%2Fapi", // a query no place has: by its path
    "/dashboard/redis",
  ];
  expect(recentJumps(targets, visited, "/dashboard/projects/prj_1").map((j) => j.label)).toEqual(["shop-events", "shop secrets", "Redis"]);
  expect(recentJumps(targets, visited, "/dashboard", 2)).toHaveLength(2);
});

it("⌘K's Recent has a card once, by its own name, whatever was opened on its page", () => {
  const cache = "/dashboard/projects/prj_1?card=redis:db_1";
  const visited = [`${cache}&range=6h`, "/dashboard/projects/prj_1?card=secrets&env=production", `${cache}&place=keys`, "/dashboard/projects/prj_1"];
  const all = [...targets, place(cache, "shop-cache"), place(`${cache}&place=settings`, "shop-cache settings"), place("/dashboard/projects/prj_1?card=secrets", "shop secrets")];
  expect(recentJumps(all, visited, "/dashboard").map((j) => j.label)).toEqual(["shop-cache", "shop secrets", "shop"]);
  // Not the one that's open, on whichever of its places.
  expect(recentJumps(all, visited, `${cache}&place=settings`).map((j) => j.label)).toEqual(["shop secrets", "shop"]);
});
