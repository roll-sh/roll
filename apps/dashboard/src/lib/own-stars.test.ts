import { afterEach, expect, it, vi } from "vitest";
import { starCounter } from "./own-stars-server";

afterEach(() => {
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

it("GitHub's star count is asked for once for everyone, and a failing GitHub never holds a page or loses the last count", async () => {
  vi.useFakeTimers();
  const github = vi.fn(async () => Response.json({ stargazers_count: 42 }));
  vi.stubGlobal("fetch", github);
  const stars = starCounter(() => "https://api.github.com/repos/acme/web", "stargazers_count");
  expect(await Promise.all([stars(), stars()])).toEqual([42, 42]);
  expect(await stars()).toBe(42);
  expect(github).toHaveBeenCalledTimes(1);

  // Old by now, and GitHub doesn't answer: the page has the last count without waiting.
  vi.advanceTimersByTime(60 * 60_000);
  github.mockImplementation(() => new Promise(() => {}));
  expect(await stars()).toBe(42);
  expect(github).toHaveBeenCalledTimes(2);

  // Rate limited from the start: no count, and not asked again on the next page.
  github.mockClear();
  github.mockImplementation(async () => new Response(null, { status: 403 }));
  const limited = starCounter(() => "https://api.github.com/repos/acme/web", "stargazers_count");
  expect(await limited()).toBeNull();
  expect(await limited()).toBeNull();
  expect(github).toHaveBeenCalledTimes(1);
});
