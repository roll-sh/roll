import { fireEvent, render, screen } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import type { Desk } from "./desk";
import { RunsHere } from "./jobs";

it("asks before a run in Production, and starts on Cancel", () => {
  const press = vi.fn();
  const desk = {
    app: { id: "svc_1", name: "production", acting: null, service: { value: { run: { schedule: "0 3 * * *" } } }, env: { value: { name: "production" } }, runs: { value: [] } },
    asked: {},
    go: () => {},
    press,
    rights: { deploy: true },
  } as unknown as Desk;
  render(<RunsHere desk={desk} />);
  const now = () => screen.getAllByRole("button", { name: "Run now" });
  fireEvent.click(now()[0]);
  const no = screen.getByRole("button", { name: "Cancel" });
  expect(no).toHaveFocus();
  // Enter still held from opening it: it stays open.
  expect(fireEvent.keyDown(no, { key: "Enter", repeat: true })).toBe(false);
  expect(press).not.toHaveBeenCalled();
  fireEvent.click(now()[1]);
  expect(press).toHaveBeenCalledTimes(1);
});
