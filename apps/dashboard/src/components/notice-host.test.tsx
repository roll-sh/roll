import { act, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import { noticeFailed, showNotice } from "@/lib/notice";
import { NoticeHost } from "./notice-host";

/** What a menu or a row couldn't do is said (a pin, a pause, a hide), as an alert, until dismissed
 *  or a few seconds pass; a newer notice replaces it, and its action runs once. */
it("says what failed, replaces it with the next, runs an action and goes away", async () => {
  render(<NoticeHost />);
  act(() => noticeFailed("Couldn't unpin shop-db", new Error("403 only the org's members")));
  expect(screen.getByRole("alert").textContent).toContain("Couldn't unpin shop-db: 403 only the org's members");
  await userEvent.click(screen.getByRole("button", { name: "Dismiss" }));
  expect(screen.queryByRole("alert")).toBeNull();

  const run = vi.fn();
  act(() => showNotice({ text: "Hidden", action: { label: "Undo", run } }));
  await userEvent.click(screen.getByRole("button", { name: "Undo" }));
  expect(run).toHaveBeenCalledTimes(1);
  expect(screen.queryByRole("status")).toBeNull();

  vi.useFakeTimers();
  act(() => showNotice({ text: "Pinned" }));
  expect(screen.getByRole("status").textContent).toContain("Pinned");
  act(() => vi.advanceTimersByTime(5000));
  expect(screen.queryByRole("status")).toBeNull();
  vi.useRealTimers();
});
