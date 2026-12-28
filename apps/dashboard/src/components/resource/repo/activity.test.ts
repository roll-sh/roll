import { expect, it } from "vitest";
import { activityOf } from "./activity";
import type { Pull } from "./data";
import type { Landing } from "./landings";

const end = new Date("2026-12-27T15:20:00").getTime() / 1000;
const hour = 3600;
const landing = (n: number, ago: number, more: Partial<Landing> = {}): Landing => ({ id: "cs_" + n, title: "t" + n, who: "maya", at: end - ago, exact: true, pull: { id: "chg_" + n, number: n }, commits: [], ...more });
const pull = (n: number, created_at: number) => ({ id: "chg_" + n, created_at }) as Pull;

it("counts every landing of the window in one bar, and none from before it", () => {
  const landings = [landing(1, 10), landing(2, 2 * hour), landing(3, 24 * hour - 5, { who: "jonas" }), landing(4, 24 * hour + 5)];
  for (const span of ["24h", "7d", "30d"] as const) {
    const { bars, whole } = activityOf({ landings, pulls: [], lanes: [], span, end });
    expect(bars.flatMap((b) => b.landed.map((l) => l.id)).sort()).toEqual(whole.landed.map((l) => l.id).sort());
    expect(whole.landed).toHaveLength(span === "24h" ? 3 : 4);
    expect(bars[0].from).toBe(whole.from);
    expect(bars.at(-1)!.to).toBe(end);
  }
});

it("says how long a pull request took from its opening, and nothing for a push, whose time nobody knows", () => {
  const landings = [landing(1, 0), landing(2, 0), landing(3, 0), landing(4, 0, { exact: false, pull: undefined })];
  const pulls = [pull(1, end - hour), pull(2, end - 2 * hour), pull(3, end - 90 * hour)];
  expect(activityOf({ landings, pulls, lanes: [], span: "24h", end }).whole.took).toBe(2 * hour);
  expect(activityOf({ landings: [landings[3]], pulls, lanes: [], span: "24h", end }).whole.took).toBeNull();
});
