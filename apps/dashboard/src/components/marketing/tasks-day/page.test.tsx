import { fireEvent, render, screen, within } from "@testing-library/react";
import { expect, test, vi } from "vitest";
import { TasksDay } from "./page";

test("a job typed in words goes into the day and is written down as its command, until it's taken out", async () => {
  // jsdom lays nothing out and can't scroll, and the day is as long as the window is high.
  vi.spyOn(HTMLElement.prototype, "clientWidth", "get").mockReturnValue(1280);
  vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(800);
  window.scrollTo = vi.fn() as typeof window.scrollTo;
  render(<TasksDay />);
  const field = screen.getByRole("textbox", { name: "Put something of your own in the day" });
  const written = within(screen.getByRole("region", { name: /Tomorrow it does/ }));
  const add = async (text: string) => {
    fireEvent.change(field, { target: { value: text } });
    fireEvent.click(screen.getByRole("button", { name: "Add it" }));
  };
  // The page is there before its fonts are, and takes a job once it runs.
  await vi.waitFor(async () => {
    await add("every weekday at 7");
    expect(written.getByText("Yours: every weekday at seven.")).toBeVisible();
  });
  expect(written.getByText(/^roll tasks schedules create '0 7 \* \* MON-FRI'/).textContent).toMatch(/ --url https:\/\/example\.com\/hook --tz \S+$/);

  await add("whenever you like");
  expect(screen.getByText(/I can’t read that one/)).toBeVisible();

  fireEvent.keyDown(screen.getByLabelText(/^Yours, every weekday at seven/), { key: "Delete" });
  expect(written.queryByText(/^Yours:/)).toBeNull();
});
