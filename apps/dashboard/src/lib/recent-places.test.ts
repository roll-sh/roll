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
