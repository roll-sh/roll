import { act, cleanup, render, screen } from "@testing-library/react";
import { useSyncExternalStore } from "react";
import { renderToString } from "react-dom/server";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { notifyTokenChanged } from "./code-token";
import { placeScript, useInPlace, useLinesPlace, usePlace, type Is } from "./kept-place";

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

test("a view that's switched to has its lines' place from the last time, though some of them come late", () => {
  vi.useFakeTimers();
  function Lines({ view, lines }: { view: string; lines: number }) {
    return <ul ref={useLinesPlace<HTMLUListElement>(`${view}/wants`, "a line\n".repeat(lines), true)} aria-label="wants" />;
  }
  high = 40;
  const page = render(<Lines view="personal" lines={1} />);
  const at = (view: string, lines: number, wait = 0) => {
    high = lines * 40;
    page.rerender(<Lines view={view} lines={lines} />);
    act(() => void vi.advanceTimersByTime(wait));
    return screen.getByLabelText("wants").offsetHeight;
  };
  expect([at("personal", 1, 3_000), at("acme", 1), at("acme", 2, 3_000)]).toEqual([40, 40, 80]);
  expect([at("personal", 1, 3_000), at("acme", 0), at("acme", 1), at("acme", 2, 3_000)]).toEqual([40, 80, 80, 80]);
  // Left before its lines came: that says nothing of them.
  expect([at("personal", 1, 3_000), at("acme", 0, 500), at("personal", 1, 3_000), at("acme", 0)]).toEqual([40, 80, 40, 80]);
  // One that took longer still, and fitted in its place, counts the next time too.
  expect([at("acme", 1, 3_000), at("acme", 2), at("personal", 1, 3_000), at("acme", 0)]).toEqual([80, 80, 40, 80]);
  // There and back at once, before its lines are read again.
  expect([at("personal", 1, 3_000), at("acme", 0, 500), at("personal", 0, 500), at("personal", 1, 3_000)]).toEqual([40, 80, 40, 40]);
  // One that went away while it was open leaves no room behind.
  expect([at("acme", 2, 3_000), at("acme", 1), at("personal", 1, 3_000)]).toEqual([80, 80, 40]);
  expect([at("acme", 1, 3_000), at("personal", 1, 3_000), at("acme", 1)]).toEqual([40, 40, 40]);
});

test("lines that were never here have the room of one until they come; without any it stays for that visit, and the next has none", () => {
  vi.useFakeTimers();
  function Lines({ view, lines, all }: { view: string; lines: number; all: boolean }) {
    return <ul ref={useLinesPlace<HTMLUListElement>(`${view}/wants`, "a line\n".repeat(lines), all, 64)} aria-label="wants" />;
  }
  /** What stands under them when somebody comes, once the lines came and once everything has. */
  const come = (view: string, lines: number, known = false) => {
    high = known ? lines * 40 : 0;
    const page = render(<Lines view={view} lines={known ? lines : 0} all={known} />);
    const at = [screen.getByLabelText("wants").offsetHeight];
    for (const wait of [0, 3_000]) {
      high = lines * 40;
      page.rerender(<Lines view={view} lines={lines} all />);
      act(() => void vi.advanceTimersByTime(wait));
      at.push(screen.getByLabelText("wants").offsetHeight);
    }
    page.unmount();
    return at;
  };
  expect(come("personal", 1)).toEqual([64, 64, 64]);
  expect(come("acme", 0)).toEqual([64, 64, 64]);
  expect(come("acme", 0)).toEqual([0, 0, 0]);
  // Everything is known as they come: there's nothing to keep a place for.
  expect(come("northwind", 0, true)).toEqual([0, 0, 0]);

  // The same in the server's HTML, before the page's code is here.
  const early = (view: string | null) => {
    if (view) localStorage.setItem("roll.app.scope", view);
    const page = render(<div><ul aria-label="wants" /><b /></div>);
    vi.spyOn(document, "currentScript", "get").mockReturnValue(page.container.querySelector("b") as unknown as HTMLScriptElement);
    new Function(placeScript("wants", 64))();
    const { height } = screen.getByLabelText("wants").style;
    page.unmount();
    return height;
  };
  localStorage.setItem("roll.home.places", JSON.stringify({ "personal/wants": { of: "", w: 900, h: 104 }, "org_a/wants": { of: "", w: 0, h: 0 }, "org_b/wants": { of: "", w: 390, h: 200 } }));
  wide = 900;
  expect([early(null), early("org_a"), early("org_b"), early("org_c")]).toEqual(["104px", "", "64px", "64px"]);

  // Its code takes that over, which starts as the server did: whose Home it is, is known right after.
  function Home() {
    return <Lines view={useSyncExternalStore(() => () => {}, () => "org_a", () => "personal")} lines={0} all={false} />;
  }
  const container = document.body.appendChild(document.createElement("div"));
  container.innerHTML = renderToString(<Home />);
  const changed = new MutationObserver(() => {});
  changed.observe(container, { subtree: true, attributes: true, attributeOldValue: true });
  render(<Home />, { container, hydrate: true });
  expect(changed.takeRecords().filter((r) => r.oldValue?.includes("px"))).toEqual([]);
  expect(screen.getByLabelText("wants").offsetHeight).toBe(0);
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
    return useInPlace("wants", all.split("").map((key) => ({ key }))).map((t) => <li key={t.key}>{t.key}</li>);
  }
  const { container, rerender } = render(<List all="bc" />);
  rerender(<List all="abc" />);
  expect(container.textContent).toBe("abc");
  vi.advanceTimersByTime(1_000);
  rerender(<List all="0abc" />);
  expect(container.textContent).toBe("abc0");
  rerender(<List all="0ac" />);
  expect(container.textContent).toBe("ac0");
  // The same after a visit elsewhere.
  vi.advanceTimersByTime(1_000);
  cleanup();
  expect(render(<List all="0ac" />).container.textContent).toBe("ac0");
});
