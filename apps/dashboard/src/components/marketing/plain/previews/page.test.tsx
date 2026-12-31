import { fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { everythingOnScreen } from "../on-screen";
import { Curtain } from "./curtain";
import { PointAtIt } from "./notes";
import { count, real } from "./seats";
import { Tickets } from "./tickets";

beforeEach(everythingOnScreen);
afterEach(() => {
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

test("seats taken in the preview never show in the real hall, and copying it again gives them back", () => {
  render(<Tickets />);
  const seats = within(screen.getByRole("group", { name: "Seats in the preview" }));
  const taken = () => seats.getAllByRole("button", { pressed: true }).length;
  const before = count(real(), "people");
  fireEvent.click(seats.getByRole("button", { name: "Row 1, seat 1" }));
  expect(taken()).toBe(before + 1);
  expect(screen.getByRole("img", { name: new RegExp(`^The real hall: ${before} of`) })).toBeVisible();
  fireEvent.click(screen.getByRole("button", { name: "Copy it again" }));
  expect(taken()).toBe(before);
});

test("a note left on the preview is on the pull request, and a bot asked to fixes it", async () => {
  vi.useFakeTimers({ shouldAdvanceTime: true });
  render(<PointAtIt />);
  fireEvent.click(screen.getByRole("button", { name: "Something about the price" }));
  fireEvent.change(screen.getByRole("textbox"), { target: { value: "Far too much" } });
  fireEvent.click(screen.getByRole("button", { name: "Leave note" }));
  expect(within(screen.getByRole("list")).getByText("Far too much")).toBeVisible();
  expect(screen.getByText("€1200")).toBeVisible();
  fireEvent.click(screen.getByRole("button", { name: "Ask Rex to fix it" }));
  await vi.advanceTimersByTimeAsync(3000);
  expect(screen.getByText("€12.00")).toBeVisible();
});

test("the curtain opens only once everybody has signed off, and a change asks them again", async () => {
  vi.useFakeTimers({ shouldAdvanceTime: true });
  render(<Curtain />);
  fireEvent.click(screen.getByRole("button", { name: /Ines/ }));
  await vi.advanceTimersByTimeAsync(3000);
  expect(screen.queryByRole("status")).toBeNull();
  fireEvent.click(screen.getByRole("button", { name: /Noor/ }));
  await vi.advanceTimersByTimeAsync(3000);
  expect(screen.getByRole("status")).toHaveTextContent("Both said yes.");
  fireEvent.click(screen.getByRole("button", { name: "Change one more thing" }));
  expect(screen.getAllByText("Has to look")).toHaveLength(2);
});
