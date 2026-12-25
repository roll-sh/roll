import { fireEvent, render } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { as, Chart, type Below } from "./chart";
import type { Series } from "./numbers";

const size: Below = { key: "cu", name: "Compute", steps: true, read: (v) => [v + " CU"], aside: (v) => (v ? "" : ", woke in 0.7 s") };
const line = (cu: (number | null)[], awake: number[] = cu.map((v) => (v === null ? 0 : 1))) => ({ range: "1h", step_s: 60, from: 0, to: 60 * cu.length, awake, series: { connections: cu.map((v) => v && 45), cu }, totals: {} }) as unknown as Series;

it("says what its line ends at beside it, and never another number the page heard", () => {
  const again = vi.fn(async () => {});
  const chart = (value: Series, now?: Below["now"], to?: number) => <Chart of={{ value, at: 1, again }} readings={[{ key: "connections", name: "Connections", ...as.count }]} below={{ ...size, now }} pick={() => {}} to={to} />;
  const { container, rerender } = render(chart(line([1, 1, 1]), 1));
  const says = () => [...container.querySelectorAll("[data-reading], [data-size]")].map((e) => e.textContent);
  expect(says()).toEqual(["45", "1 CU"]);
  expect(again).not.toHaveBeenCalled();
  // It grew: the line is asked again, and until it says so the two stay the same.
  rerender(chart(line([1, 1, 1]), 2));
  expect(says()).toEqual(["45", "1 CU"]);
  expect(again).toHaveBeenCalledOnce();
  rerender(chart(line([1, 1, 2]), 2));
  expect(says()).toEqual(["45", "2 CU"]);
  // It fell asleep a moment ago: its last step is still of the time before.
  rerender(chart(line([1, 1, 2], [1, 1, 0.4]), "asleep"));
  expect(says()).toEqual(["–", "Asleep, woke in 0.7 s"]);
  // The line has no last step: what's stored is still there.
  rerender(chart(line([2, null, null]), 2));
  expect(says()[1]).toBe("2 CU");
  // A window that's over has only what was then.
  rerender(chart(line([1, 1, 1]), "asleep", 180));
  expect(says()).toEqual(["45", "1 CU"]);
  // Only the word means that it sleeps: one that holds nothing says so.
  rerender(chart(line([1, 1, 0]), 0));
  expect(says()[1]).toBe("0 CU, woke in 0.7 s");
});

it("shows what was last measured of one that runs, and since when, never a row of dashes", () => {
  const chart = (value: Series, runs?: boolean) => <Chart of={{ value, at: 1, again: async () => {} }} readings={[{ key: "connections", name: "Connections", ...as.count, wrong: { key: "cu", counted: true, say: (n) => n + " failed" } }]} pick={() => {}} runs={runs} />;
  const old = { ...line([1, ...Array(10).fill(null)]), totals: { cu: 3 } } as Series;
  const { container, rerender } = render(chart(old, true));
  const tile = () => container.querySelector(".rc-tiles button")!.textContent;
  expect(tile()).toMatch(/^Connectionsat \d\d:0045$/);
  rerender(chart(old, false));
  expect(tile()).toBe("Connections3 failed");
  rerender(chart(line([null, null], [1, 1]), true));
  expect(tile()).toBe("Connections");
  expect(container).toHaveTextContent("No measurement yet");
});

it("ends its line with yesterday where a step is a day, and says today beside it", () => {
  const days = { ...line([1, 2, 3]), step_s: 86_400, to: 3 * 86_400, series: { usd: [4, 5, 2.1], stored: [7, 8, 9] } } as Series;
  const { container } = render(<Chart of={{ value: days, at: 1, again: async () => {} }} readings={[{ key: "usd", name: "Spend", whole: true, read: (v) => ["$" + v.toFixed(2)] }]} below={{ key: "stored", name: "Stored", ...as.count }} pick={() => {}} />);
  // How much is stored isn't "so far": its own line runs on.
  expect([...container.querySelectorAll<HTMLElement>(".rc-dot")].map((dot) => [dot.dataset.today !== undefined, dot.hidden])).toEqual([[false, true], [true, false], [false, false]]);
  const today = container.querySelector<HTMLElement>(".rc-today")!;
  expect([today.textContent, today.hidden, container.querySelector("[data-last]")!.textContent]).toEqual(["Today $2.10", false, "Today"]);
  fireEvent.keyDown(container.querySelector("[role=slider]")!, { key: "ArrowLeft" });
  expect(today.hidden).toBe(true);
});

it("goes with the moment in its address, back to now too, and keeps a step somebody points at", () => {
  const chart = (cu: number[], at?: number, from = 0) => <Chart of={{ value: { ...line(cu), from, to: from + 180 }, at: 1, again: async () => {} }} readings={[{ key: "cu", name: "Compute", ...as.count }]} pick={() => {}} at={at} />;
  const { container, rerender } = render(chart([1, 2, 3], 130));
  const says = () => [container.querySelector("[data-reading]")!.textContent, container.querySelector<HTMLElement>(".rc-marker")!.hidden];
  expect(says()).toEqual(["3", false]);
  // A minute later the same moment is a step further back.
  rerender(chart([2, 3, 4], 130, 60));
  expect(says()).toEqual(["3", false]);
  rerender(chart([5, 6, 7], undefined, 60));
  expect(says()).toEqual(["7", true]);
  fireEvent.keyDown(container.querySelector("[role=slider]")!, { key: "ArrowLeft" });
  rerender(chart([7, 8, 9], undefined, 60));
  expect(says()).toEqual(["8", false]);
});
