import { expect, it, vi } from "vitest";
import { act, fireEvent, render, screen } from "@testing-library/react";
import { local, MomentField, momentIn } from "./moment";
import { momentAt } from "./trace";

const at = (s: string) => Date.parse(s) / 1000;

it("reads the second out of what somebody pastes, in the zone it says", () => {
  expect(momentIn("1766562192")).toBe(1766562192);
  expect(momentIn(" 1766562192345 ")).toBe(1766562192);
  expect(momentIn("2025-12-24T07:43:12.999Z")).toBe(at("2025-12-24T07:43:12Z"));
  expect(momentIn('2025-12-24 07:43:12.345 UTC [412] LOG:  statement: delete from orders')).toBe(at("2025-12-24T07:43:12Z"));
  expect(momentIn("2025-12-24 07:43:12.345678+00")).toBe(at("2025-12-24T07:43:12Z"));
  expect(momentIn("2025-12-24T07:43:12+0530")).toBe(at("2025-12-24T07:43:12+05:30"));
  // It says no zone: it's the time of whoever looks, as everything else on the page.
  expect(momentIn("2025-12-24 07:43:12")).toBe(at("2025-12-24T07:43:12"));
  expect(momentIn("2025-12-24 07:43")).toBe(at("2025-12-24T07:43:00"));
  expect(momentIn("yesterday")).toBeNull();
  expect(momentIn("2025-13-41 07:43:12")).toBeNull();
});

it("takes a moment to the second as it's typed, and says why it doesn't take one", () => {
  vi.useFakeTimers();
  const span = { start: at("2025-12-17T08:12:33"), end: at("2025-12-24T09:14:40") };
  const said: (number | null)[] = [];
  const done = vi.fn();
  const field = (value: number) => <MomentField span={span} value={value} onChange={(t) => said.push(t)} label="When" done={done} />;
  const before = at("2025-12-24T08:00:00");
  const { rerender } = render(field(before));
  const input = screen.getByLabelText<HTMLInputElement>("When");
  const type = (value: string) => fireEvent.input(input, { target: { value } });

  type("2025-12-24T07:43:12");
  // Its page is drawn again meanwhile, as every few seconds: what's typed stays.
  rerender(field(before - 60));
  expect(at(input.value)).toBe(at("2025-12-24T07:43:12"));
  act(() => vi.advanceTimersByTime(1000));
  expect(said).toEqual([at("2025-12-24T07:43:12")]);

  // The year is half typed, and then it's left so.
  rerender(field(said[0]!));
  type("2025-12-10T07:43:12");
  fireEvent.keyDown(input, { key: "Enter" });
  expect(said.at(-1)).toBeNull();
  expect(done).not.toHaveBeenCalled();
  expect(screen.getByRole("alert").textContent).toBe(`The first moment it has is ${momentAt(span.start)}`);
  expect(momentAt(span.start)).toBe("Dec 17, 08:12:33");
  fireEvent.click(screen.getByRole("button"));
  expect(said.at(-1)).toBe(span.start);
  expect(input.value).toBe(local(span.start));
  expect(screen.queryByRole("alert")).toBeNull();
  vi.useRealTimers();
});
