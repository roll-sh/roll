import { act, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { everythingOnScreen } from "../on-screen";
import { Endless } from "./endless";
import { Keys } from "./keys";

beforeEach(() => {
  everythingOnScreen();
  vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "setInterval", "clearInterval", "requestAnimationFrame", "cancelAnimationFrame", "performance"] });
});
afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});
const pass = (ms: number) => act(() => vi.advanceTimersByTimeAsync(ms));
const press = (name: string) => fireEvent.click(screen.getByRole("button", { name }));

test("a row written, buried under a million others, is found again", async () => {
  render(<Endless />);
  fireEvent.input(screen.getByLabelText("Something to write in the table"), { target: { value: "Mine" } });
  press("Write it");
  press("Pour a million on top");
  await pass(6000);
  press("Find mine");
  expect(screen.getByText("Mine")).toBeVisible();
  expect(screen.getByText("row 12,480,307")).toBeVisible();
  expect(screen.getByText(/^1,000,00\d rows later, and still there at once\.$/)).toBeVisible();
});

test("asking by what the rows are kept by reads one drawer, and by anything else all of them", () => {
  render(<Keys />);
  press("What was said in the kitchen?");
  expect(screen.getByText(/^All six drawers/)).toBeVisible();
  press("The room");
  expect(screen.getByText(/^One drawer, \d+ rows/)).toBeVisible();
});
