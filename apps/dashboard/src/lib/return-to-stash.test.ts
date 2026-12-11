// @vitest-environment jsdom
import { expect, it, vi } from "vitest";
import { peekReturn, stashReturn, takeReturn } from "./return-to";

/** `roll login` or an MCP client's Connect, signed out: the page's address comes back after sign-in
 *  even when a provider's return couldn't carry it, once, and only one of roll's own OAuth pages. */
it("brings a signed-out OAuth page back after sign-in, once", () => {
  const long = `/oauth/authorize?client_id=c&redirect_uri=${"x".repeat(600)}`;
  stashReturn(long);
  expect(peekReturn()).toBe(long);
  expect(takeReturn()).toBe(long);
  expect(takeReturn()).toBeNull();
  // Nothing but roll's own OAuth pages, and nothing stale.
  stashReturn("https://evil.example/oauth/x");
  expect(takeReturn()).toBeNull();
  vi.useFakeTimers();
  stashReturn("/oauth/device?code=ABCD");
  vi.advanceTimersByTime(16 * 60_000);
  expect(takeReturn()).toBeNull();
  vi.useRealTimers();
});
