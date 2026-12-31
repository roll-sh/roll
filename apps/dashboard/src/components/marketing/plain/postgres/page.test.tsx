import { act, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { everythingOnScreen } from "../on-screen";
import { Loose } from "./loose";
import { Week } from "./week";

beforeEach(() => {
  everythingOnScreen();
  vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "setInterval", "clearInterval", "requestAnimationFrame", "cancelAnimationFrame", "performance"] });
});
afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});
const pass = (ms: number) => act(() => vi.advanceTimersByTimeAsync(ms));

test("a bot let loose empties its own copy and gets a new one, and the real orders keep coming", async () => {
  render(<Loose />);
  const copy = screen.getByText("Pip’s copy").closest("li")!;
  fireEvent.click(within(copy).getByRole("button", { name: "Let Pip loose" }));
  await pass(3000);
  expect(within(copy).getByText("0 orders")).toBeVisible();
  expect(within(copy).getByText("DELETE 4821")).toBeVisible();
  expect(screen.getByText("Your real database").parentElement).toHaveTextContent("4,822 orders");
  fireEvent.click(within(copy).getByRole("button", { name: "Give Pip a new copy" }));
  expect(within(copy).getByText("4,821 orders")).toBeVisible();
});

test("the week goes back to before the orders were deleted, and what a restore replaced is kept", () => {
  render(<Week />);
  const databases = screen.getByRole("list", { name: "Your databases" });
  expect(databases).toHaveTextContent("main62 orders");
  const moment = screen.getByRole("slider");
  fireEvent.change(moment, { target: { value: "8491" } });
  expect(moment).toHaveAttribute("aria-valuetext", "Wed 14:31, 4,821 orders");
  fireEvent.click(screen.getByRole("button", { name: "Put it back" }));
  const [main, old] = within(databases).getAllByRole("listitem");
  expect(main).toHaveTextContent("main4,821 orders");
  expect(old).toHaveTextContent(/^main_old_\d{10}62 orders/);
});
