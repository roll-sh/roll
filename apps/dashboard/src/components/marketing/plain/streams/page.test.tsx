import { fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { everythingOnScreen } from "../on-screen";
import { Flow, JOBS } from "./flow";
import { Game } from "./game";
import { board, MOVES } from "./moves";

beforeEach(everythingOnScreen);
afterEach(() => vi.unstubAllGlobals());

test("a bot that stops keeps its place while the others read on, and catches up when it starts", () => {
  const flow = new Flow();
  const run = (seconds: number) => {
    for (let t = 0; t < seconds * 60; t++) flow.step(1 / 60);
  };
  run(30);
  expect(JOBS.map((_, i) => flow.behind(i))).toEqual([0, 0, 0]);

  const place = flow.at[1];
  flow.stopped[1] = true;
  run(20);
  expect(flow.at[1]).toBe(place);
  expect(flow.behind(1)).toBeGreaterThan(8);
  expect([flow.behind(0), flow.behind(2)]).toEqual([0, 0]);

  flow.stopped[1] = false;
  run(8);
  expect(flow.behind(1)).toBe(0);
});

test("the game can be read again from any move, and always ends the same", () => {
  const on = (read: number) => board(read).filter((p) => p.on);
  expect(on(0)).toHaveLength(32);
  // Mate: the rook on d8, and what's left of either side.
  expect(on(MOVES.length).find((p) => p.on === "d8")).toMatchObject({ kind: "r", white: true });
  expect(on(MOVES.length)).toHaveLength(20);

  render(<Game />);
  fireEvent.change(screen.getByRole("slider"), { target: { value: "12" } });
  expect(screen.getByText("Clam has read 12 of 33.")).toBeVisible();
  expect(screen.getByRole("img", { name: "The board after 12 of 33 moves" })).toBeVisible();
});
