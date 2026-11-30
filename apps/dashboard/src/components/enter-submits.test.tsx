import { fireEvent, render, screen } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { enterSubmits } from "./ui";

function Fields({ ready, submit }: { ready: boolean; submit: () => void }) {
  return (
    <div onKeyDown={enterSubmits(ready, submit)}>
      <input aria-label="name" />
      <input aria-label="picker" onKeyDown={(e) => e.key === "Enter" && e.preventDefault()} />
      <input aria-label="on" type="checkbox" />
    </div>
  );
}

it("Enter in a field submits once ready, and only from a plain text field that didn't take it", () => {
  const submit = vi.fn();
  const { rerender } = render(<Fields ready={false} submit={submit} />);
  fireEvent.keyDown(screen.getByLabelText("name"), { key: "Enter" });
  expect(submit).not.toHaveBeenCalled();

  rerender(<Fields ready submit={submit} />);
  fireEvent.keyDown(screen.getByLabelText("picker"), { key: "Enter" });
  fireEvent.keyDown(screen.getByLabelText("on"), { key: "Enter" });
  fireEvent.keyDown(screen.getByLabelText("name"), { key: "a" });
  expect(submit).not.toHaveBeenCalled();

  fireEvent.keyDown(screen.getByLabelText("name"), { key: "Enter" });
  expect(submit).toHaveBeenCalledTimes(1);
});
