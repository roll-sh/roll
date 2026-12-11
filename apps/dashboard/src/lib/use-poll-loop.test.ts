// @vitest-environment jsdom
import { act, renderHook } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { usePollLoop } from "./use-poll-loop";

const visibility = (v: "visible" | "hidden") => {
  Object.defineProperty(document, "visibilityState", { value: v, configurable: true });
  document.dispatchEvent(new Event("visibilitychange"));
};

/** The data pages poll every 2.5 s: never in a hidden tab, and at once when it's back. */
it("polls only while the tab is visible, and refreshes when it comes back", async () => {
  vi.useFakeTimers();
  const refresh = vi.fn(async () => {});
  visibility("visible");
  const { unmount } = renderHook(() => usePollLoop(refresh, 2500));
  await act(() => vi.advanceTimersByTimeAsync(5000));
  expect(refresh).toHaveBeenCalledTimes(3);
  visibility("hidden");
  await act(() => vi.advanceTimersByTimeAsync(60_000));
  expect(refresh).toHaveBeenCalledTimes(3);
  visibility("visible");
  expect(refresh).toHaveBeenCalledTimes(4);
  unmount();
  vi.useRealTimers();
});
