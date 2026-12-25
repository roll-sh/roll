import { expect, it } from "vitest";
import { sayReads, type Read } from "./reads";

const now = Date.parse("2026-12-24T12:00:00Z"), H = 3_600_000, DAY = 24 * H;
const r = (more: Partial<Read> = {}): Read => ({ env: "production", times: 0, last: null, by: null, since: now - 90 * DAY, ...more });
const say = (all: Read[], added?: number) => sayReads(all, { who: (id) => id.replace("app:", ""), nameOf: (e) => e[0].toUpperCase() + e.slice(1), added, now });

it("says whether anything still reads a secret", () => {
  expect(say([r({ times: 210, last: now - 2 * H, by: "app:api" }), r({ env: "staging", times: 4, last: now - 9 * H, by: "app:web" })])).toBe("Read 214 times in 30 days, last by api in Production, 2h ago");
  expect(say([r({ times: 1, last: now - 2 * H, by: "app:api" })])).toBe("Read once in 30 days, by api, 2h ago");
  // Nothing in 30 days isn't nothing: it was read before that, or through another folder.
  expect(say([r({ last: now - 40 * DAY, by: "app:api" })])).toBe("Last read by api, Nov 14");
  expect(say([r()])).toBe("Nobody read it in 90 days");
  expect(say([r({ since: now - 14 * DAY })])).toBe("Nobody read it in 14 days");
  expect(say([r()], now - DAY)).toBe("Nobody has read it yet");
});
