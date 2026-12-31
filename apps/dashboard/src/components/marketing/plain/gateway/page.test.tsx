import { act, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { everythingOnScreen } from "../on-screen";
import { Pass } from "./pass";
import { Plans } from "./plans";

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

test("when a plan runs out the bots go on with the next, and a paused one is passed over", async () => {
  render(<Plans />);
  press("Pause ChatGPT");
  press("Give them a big job");
  await pass(4000);
  expect(screen.getByText("Resting until its limit resets")).toBeVisible();
  expect(screen.getByText("The bots work on Copilot.")).toBeInTheDocument();
  await pass(12000);
  expect(screen.getByText("Ready, 100% left")).toBeVisible();
});

test("a pass is used until it's taken back", async () => {
  render(<Pass />);
  press("Hand it over");
  await pass(1000);
  expect(screen.getByText("Old laptop is at work")).toBeVisible();
  press("Take it back");
  expect(screen.getByText("Old laptop’s next request gets a no")).toBeVisible();
});
