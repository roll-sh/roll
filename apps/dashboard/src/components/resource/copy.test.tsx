import { useState } from "react";
import { act, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import { CopyButton } from "./copy";

it("says why the value didn't come, where the browser only says it isn't allowed", async () => {
  const user = userEvent.setup();
  const refused = vi.fn();
  // As Safari does.
  vi.stubGlobal("ClipboardItem", class { constructor(public of: Record<string, Promise<Blob>>) {} });
  vi.spyOn(navigator.clipboard, "write").mockImplementation(([i]) => (i as unknown as { of: Record<string, Promise<Blob>> }).of["text/plain"].then(() => {}, () => Promise.reject(new DOMException("The request is not allowed", "NotAllowedError"))));
  render(<CopyButton secret={() => Promise.reject(new Error("only an admin may read it"))} refused={refused} />);
  await user.click(screen.getByRole("button"));
  expect(refused).toHaveBeenCalledExactlyOnceWith("Only an admin may read it.");
  vi.unstubAllGlobals();
});

it("copies nothing and says nothing once what stands above it was switched before the value was in", async () => {
  const user = userEvent.setup();
  const refused = vi.fn();
  const answers: Record<string, [(v: string) => void, (e: Error) => void]> = {};
  const asked = (of: string) => new Promise<string>((ok, no) => (answers[of] = [ok, no]));
  function Connect() {
    const [of, pick] = useState("main");
    return (
      <>
        <button onClick={() => pick(of === "main" ? "dev" : "main")}>{of}</button>
        <CopyButton of={of} secret={() => asked(of)} refused={refused} />
      </>
    );
  }
  render(<Connect />);
  const copy = screen.getByRole("button", { name: /Cop/ });

  await user.click(copy);
  await user.click(screen.getByText("main"));
  await act(async () => answers.main[0]("postgres://main"));
  expect(await navigator.clipboard.readText()).toBe("");
  expect(copy.querySelector("[data-done=true]")).toBeNull();

  // Nor why it couldn't: that isn't about what stands there now.
  await user.click(copy);
  await user.click(screen.getByText("dev"));
  await act(async () => answers.dev[1](new Error("no")));
  expect(refused).not.toHaveBeenCalled();

  await user.click(copy);
  await act(async () => answers.main[0]("postgres://main"));
  expect(await navigator.clipboard.readText()).toBe("postgres://main");
  expect(copy.querySelector("[data-done=true]")).not.toBeNull();
  // "Copied" goes with what it was said of.
  await user.click(screen.getByText("main"));
  expect(copy.querySelector("[data-done=true]")).toBeNull();
});
