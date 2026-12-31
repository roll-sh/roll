import { act, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { MarkStateProvider } from "@/components/mark-state";
import { StorageDesk } from "./page";

// jsdom scrolls nothing: everything is on screen, and frames come from the clock the test moves.
beforeEach(() => {
  vi.stubGlobal(
    "IntersectionObserver",
    class {
      constructor(private readonly seen: (entries: unknown[]) => void) {}
      observe(target: Element) {
        this.seen([{ target, isIntersecting: true, intersectionRect: { height: 0 }, boundingClientRect: { height: 1 } }]);
      }
      unobserve() {}
      disconnect() {}
    },
  );
  vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "requestAnimationFrame", "cancelAnimationFrame", "performance"] });
});
afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});
const pass = (ms: number) => act(() => vi.advanceTimersByTimeAsync(ms));

test("a file thrown away says how long it's kept, and comes back to where it lay", async () => {
  render(<MarkStateProvider><StorageDesk start="/dashboard" /></MarkStateProvider>);
  await pass(100);
  const cat = screen.getByRole("button", { name: "Delete cat.jpg" });
  fireEvent.click(cat);
  await pass(50);
  expect(screen.getByText("Deleted cat.jpg. Kept for seven days.")).toBeVisible();
  expect(cat).toHaveAttribute("aria-disabled", "true");
  await pass(6000);
  expect(screen.getByText("cat.jpg is back, exactly where it lay.")).toBeVisible();
  expect(cat).not.toHaveAttribute("aria-disabled");

  fireEvent.click(screen.getByRole("button", { name: "Delete everything" }));
  await pass(2000);
  expect(screen.getAllByRole("button", { name: /^Delete \S+\.\w+$/ }).every((b) => b.getAttribute("aria-disabled") === "true")).toBe(true);
  await pass(12_000);
  expect(screen.getByText("Everything is back, exactly where it lay.")).toBeVisible();
  expect(cat).not.toHaveAttribute("aria-disabled");
});
