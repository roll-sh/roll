import { fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { everythingOnScreen } from "../on-screen";
import { Shift } from "./shift";
import { Work } from "./work";

beforeEach(everythingOnScreen);
afterEach(() => vi.unstubAllGlobals());

test("what a bot was carrying when it went home is done by another", () => {
  const shift = new Shift();
  const bit = shift.workers[1];
  const parcel = bit.parcel!;
  shift.send(1, true);
  expect(shift.waiting[0]).toBe(parcel);

  const finished: unknown[] = [];
  for (let t = 0; t < 900; t++) {
    shift.step(1 / 60);
    finished.push(...shift.finished);
    expect(bit.parcel).toBeNull();
    expect(shift.workers.filter((w) => w.parcel === parcel).length).toBeLessThan(2);
  }
  expect(finished.filter((p) => p === parcel)).toHaveLength(1);
  expect(parcel.tries).toBe(2);
});

test("a bot's button sends it home and calls it back", () => {
  render(<Work />);
  const crew = within(screen.getByRole("list", { name: "Bots working on the queue" }));
  fireEvent.click(crew.getByRole("button", { name: "Send Bit home" }));
  expect(crew.getByText("is home")).toBeVisible();
  fireEvent.click(crew.getByRole("button", { name: "Call Bit back" }));
  expect(crew.queryByText("is home")).toBeNull();
});
