import { act, fireEvent, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, it, vi } from "vitest";
import { setSlim } from "@/lib/sheet-state";
import { Side } from "./side";

const bar = () => document.querySelector("aside")!;
const slim = () => bar().hasAttribute("data-slim");
const open = () => bar().hasAttribute("data-open");

beforeEach(() => act(() => setSlim(true)));

// It once could be kept open and never folded back: the button that did it was gone.
it("the sidebar beside a public page is kept open and folded again by one button and ⌘B, and it's remembered", async () => {
  render(
    <Side>
      <a href="/dashboard">Home</a>
    </Side>,
  );
  expect(slim()).toBe(true);
  await userEvent.click(screen.getByRole("button", { name: "Keep the sidebar open" }));
  expect(slim()).toBe(false);
  expect(localStorage.getItem("roll.public.sidebar.whole")).toBe("1");
  await userEvent.click(screen.getByRole("button", { name: "Fold the sidebar" }));
  expect(slim()).toBe(true);
  await vi.waitFor(() => expect(open()).toBe(false));
  fireEvent.keyDown(window, { key: "b", metaKey: true });
  expect(slim()).toBe(false);
  fireEvent.keyDown(window, { key: "b", metaKey: true });
  expect(slim()).toBe(true);
});
