import { render, screen } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { Pop } from "./pop";

it("lets a held Enter or Space answer nothing, and go on in a field", () => {
  vi.stubGlobal("ResizeObserver", class { observe() {} disconnect() {} });
  render(
    <Pop wide={440} label="People in shop" close={vi.fn()}>
      <button type="button">Send invite</button>
      <textarea aria-label="Why" />
    </Pop>,
  );
  const goesOn = (on: HTMLElement, repeat: boolean) => ["Enter", " "].map((key) => on.dispatchEvent(new KeyboardEvent("keydown", { key, repeat, bubbles: true, cancelable: true })));
  expect(goesOn(screen.getByRole("button"), true)).toEqual([false, false]);
  expect(goesOn(screen.getByRole("button"), false)).toEqual([true, true]);
  expect(goesOn(screen.getByRole("textbox"), true)).toEqual([true, true]);
});
