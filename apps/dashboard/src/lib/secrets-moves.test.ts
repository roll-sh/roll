import { expect, it } from "vitest";
import { stopsSaid } from "./secrets-moves";

const key = (path: string, key: string) => ({ environment: "production", path, key, mode: "managed" as const });

it("says before a move who loses their login by it, and how many can't be named", () => {
  const service = (id: string) => (id === "svc_1" ? "api" : undefined);
  const say = (stops: ReturnType<typeof key>[], more = 0) => stopsSaid({ stops, more }, "cache", "shop", service);
  expect(say([])).toBe("");
  expect(say([key("/services/svc_1", "REDIS_USER"), key("/services/svc_1", "REDIS_PASSWORD")])).toBe("api in shop loses its login to cache.");
  expect(say([key("/services/svc_1", "REDIS_USER"), key("/", "CACHE_URL")], 2)).toBe("api, CACHE_URL and 2 more in shop lose their login to cache.");
  expect(say([], 1)).toBe("Something in shop that you can't see loses its login to cache.");
});
