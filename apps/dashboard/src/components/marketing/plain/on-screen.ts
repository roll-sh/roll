import { vi } from "vitest";

/** For tests: jsdom scrolls nothing, so everything is on screen. */
export function everythingOnScreen() {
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
}
