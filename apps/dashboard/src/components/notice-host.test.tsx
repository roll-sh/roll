import { act, fireEvent, render, screen } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { setToken } from "@/lib/code-token";
import { noticeOver, showNotice } from "@/lib/notice";
import { NoticeHost } from "./notice-host";

it("keeps a notice nobody would hear of again until it's dismissed, also when another one comes, and never for the next person", () => {
  vi.useFakeTimers();
  render(<NoticeHost />);
  const say = (text: string, stays?: boolean) => act(() => showNotice({ text, stays }));
  say("A key was made", true);
  act(() => vi.advanceTimersByTime(60_000));
  act(noticeOver);
  expect(screen.getByText("A key was made")).toBeVisible();
  say("Saved");
  expect(screen.queryByText("A key was made")).toBeNull();
  act(() => vi.advanceTimersByTime(5_000));
  expect(screen.getByText("A key was made")).toBeVisible();
  fireEvent.click(screen.getByRole("button", { name: "Dismiss" }));
  expect(screen.queryByText("A key was made")).toBeNull();
  say("Another was made", true);
  act(() => setToken("somebody-else"));
  expect(screen.queryByText("Another was made")).toBeNull();
  say("Deleted it");
  act(() => setToken("the-third"));
  expect(screen.queryByText("Deleted it")).toBeNull();
  vi.useRealTimers();
});
