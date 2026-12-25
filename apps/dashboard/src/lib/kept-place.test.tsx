import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { notifyTokenChanged } from "./code-token";
import { useInPlace, usePlace, type Is } from "./kept-place";

/** How high what's in it is, and how wide the page. */
let [high, wide] = [0, 900];
function Part({ is }: { is: Is }) {
  const place = usePlace("personal/days", is);
  return is === "none" ? null : <section ref={place} aria-label="days" />;
}
const px = (v: string) => (v ? Number.parseInt(v) : 0);
beforeEach(() => {
  localStorage.clear();
  vi.spyOn(HTMLElement.prototype, "offsetWidth", "get").mockImplementation(() => wide);
  vi.spyOn(HTMLElement.prototype, "offsetHeight", "get").mockImplementation(function (this: HTMLElement) {
    return this.style.display ? 0 : px(this.style.height) || Math.max(high, px(this.style.minHeight));
  });
});
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.useRealTimers();
});
/** What stands under it, after each of these. */
function visit(...steps: [Is, number][]) {
  let page: ReturnType<typeof render> | undefined;
  const at = steps.map(([is, h]) => {
    high = h;
    if (page) page.rerender(<Part is={is} />);
    else page = render(<Part is={is} />);
    return screen.queryByLabelText("days")?.offsetHeight ?? 0;
  });
  page?.unmount();
  return at;
}

test("nothing moves when a part's numbers come, and the next visit starts with the height it really had", () => {
  expect(visit(["grey", 315], ["here", 280])).toEqual([315, 315]);
  expect(visit(["grey", 315], ["here", 280])).toEqual([280, 280]);
  // Another window's.
  wide = 390;
  expect(visit(["grey", 361], ["here", 340])).toEqual([361, 361]);
  // Some of it is there: none of that is cut off.
  expect(visit(["partly", 200], ["here", 340])).toEqual([340, 340]);
  expect(visit(["partly", 400], ["here", 400])).toEqual([400, 400]);
});

test("what was higher on its way than it came to has that place the next time, until it comes to something else", () => {
  expect(visit(["partly", 360], ["here", 340])).toEqual([360, 360]);
  expect(visit(["grey", 315], ["partly", 200], ["here", 340])).toEqual([360, 360, 360]);
  expect(visit(["partly", 200], ["here", 300])).toEqual([360, 360]);
  expect(visit(["partly", 200], ["here", 300])).toEqual([300, 300]);
});

test("what had nothing to show gets no place the next time, and what couldn't be read says nothing of that", () => {
  expect(visit(["grey", 315], ["lost", 280])).toEqual([315, 315]);
  expect(visit(["grey", 315], ["none", 0])).toEqual([315, 0]);
  expect(visit(["grey", 315], ["here", 280])).toEqual([0, 280]);
  expect(visit(["grey", 315])).toEqual([280]);
  // Somebody else signed in, with other things.
  notifyTokenChanged();
  expect(visit(["grey", 315])).toEqual([315]);
});

test("a window made wider keeps the height its part has there, not the narrow one's", () => {
  let resized = () => {};
  vi.stubGlobal("ResizeObserver", class { constructor(lay: () => void) { resized = lay; } observe() {} disconnect() {} });
  [high, wide] = [900, 390];
  const page = render(<Part is="here" />);
  [high, wide] = [280, 900];
  resized();
  page.unmount();
  vi.unstubAllGlobals();
  expect(visit(["grey", 315])).toEqual([280]);
});

test("what somebody has seen for a second isn't pushed aside by what comes later", () => {
  vi.useFakeTimers();
  function List({ all }: { all: string }) {
    return useInPlace(all.split("").map((key) => ({ key }))).map((t) => <li key={t.key}>{t.key}</li>);
  }
  const { container, rerender } = render(<List all="bc" />);
  rerender(<List all="abc" />);
  expect(container.textContent).toBe("abc");
  vi.advanceTimersByTime(1_000);
  rerender(<List all="0abc" />);
  expect(container.textContent).toBe("abc0");
  rerender(<List all="0ac" />);
  expect(container.textContent).toBe("ac0");
});
