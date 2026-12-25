import { act, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { ShownValue, useShown } from "./values";

afterEach(() => {
  vi.useRealTimers();
  vi.restoreAllMocks();
});

/** A part of a page that shows one value, as a secret's row or a branch's password. */
function Part({ name, value }: { name: string; value: string }) {
  const one = useShown();
  return (
    <>
      <button onClick={() => one.show(name, value)}>{name}</button>
      <ShownValue of={one} at={name} />
    </>
  );
}

it("covers a shown value again: after a while, when the window or the tab is left, and when another part shows one", () => {
  vi.useFakeTimers();
  render(
    <>
      <Part name="API_KEY" value="first" />
      <Part name="DB_URL" value="second" />
    </>,
  );
  const onScreen = () => ["first", "second"].filter((v) => screen.queryByText(v));
  const open = (name: string, value: string) => {
    fireEvent.click(screen.getByRole("button", { name }));
    expect(onScreen()).toEqual([value]);
  };

  open("API_KEY", "first");
  act(() => void vi.advanceTimersByTime(20_000));
  expect(onScreen()).toEqual([]);

  open("API_KEY", "first");
  act(() => void window.dispatchEvent(new Event("blur")));
  expect(onScreen()).toEqual([]);

  open("API_KEY", "first");
  const tab = vi.spyOn(document, "visibilityState", "get").mockReturnValue("hidden");
  act(() => void document.dispatchEvent(new Event("visibilitychange")));
  expect(onScreen()).toEqual([]);
  tab.mockRestore();

  open("API_KEY", "first");
  open("DB_URL", "second");
});
